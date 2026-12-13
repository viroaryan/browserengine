//! Executable memory for JIT code: the only place in priti12 that uses `unsafe`.
//!
//! Code is written into a private anonymous mapping while it is read-write, then the
//! mapping is switched to read-execute (never both at once), and the instruction cache
//! is made coherent on ARM64. Running the code is sound only because the code
//! generator emits code that touches nothing but the frame slice it is handed (whose
//! length is checked here against the length the code was compiled for) and calls
//! only the `extern "C"` helpers in [`super::helpers`].
#![allow(unsafe_code)]

use std::ffi::c_void;

/// Whether this target can run JIT code: Linux, Android (x86-64/ARM64), and Windows (x86-64).
pub const SUPPORTED: bool = cfg!(any(
    all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "windows", target_arch = "x86_64"),
));

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod win {
    use std::ffi::c_void;
    pub const MEM_COMMIT: u32 = 0x1000;
    pub const MEM_RESERVE: u32 = 0x2000;
    pub const MEM_RELEASE: u32 = 0x8000;
    pub const PAGE_READWRITE: u32 = 0x04;
    pub const PAGE_EXECUTE_READ: u32 = 0x20;
    unsafe extern "system" {
        pub fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
        pub fn VirtualProtect(addr: *mut c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> i32;
        pub fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
    }
}

#[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")))]
mod sys {
    use std::ffi::c_void;
    pub const PROT_READ: i32 = 1;
    pub const PROT_WRITE: i32 = 2;
    pub const PROT_EXEC: i32 = 4;
    pub const MAP_PRIVATE: i32 = 2;
    pub const MAP_ANONYMOUS: i32 = 0x20;
    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;
    unsafe extern "C" {
        pub fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
        pub fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
        pub fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
}

/// Signature of every compiled function: `(frame, resume point) -> status`.
/// On x86-64 we always emit System V ABI code and let Rust bridge Win64↔SysV at the call.
#[cfg(target_arch = "x86_64")]
type EntryFn = extern "sysv64" fn(*mut f64, u32) -> u32;
#[cfg(not(target_arch = "x86_64"))]
type EntryFn = extern "C" fn(*mut f64, u32) -> u32;

/// A block of machine code mapped read-execute.
pub struct ExecMem {
    ptr: *mut c_void,
    len: usize,
    /// Number of `f64` slots the code may read and write.
    frame_len: usize,
}

impl ExecMem {
    /// Maps `code` as executable. None if the target is unsupported or the system
    /// refuses the mapping (the caller then keeps interpreting).
    pub fn new(code: &[u8], frame_len: usize) -> Option<ExecMem> {
        #[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            if code.is_empty() {
                return None;
            }
            let len = code.len().div_ceil(4096) * 4096;
            // SAFETY: a fresh private anonymous mapping; no existing memory is touched.
            let ptr = unsafe {
                sys::mmap(std::ptr::null_mut(), len, sys::PROT_READ | sys::PROT_WRITE, sys::MAP_PRIVATE | sys::MAP_ANONYMOUS, -1, 0)
            };
            if ptr == sys::MAP_FAILED || ptr.is_null() {
                return None;
            }
            // SAFETY: `ptr` is a writable mapping of `len >= code.len()` bytes that
            // nothing else references.
            unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.cast::<u8>(), code.len()) };
            // SAFETY: changes the protection of the mapping made above.
            if unsafe { sys::mprotect(ptr, len, sys::PROT_READ | sys::PROT_EXEC) } != 0 {
                // SAFETY: unmaps the mapping made above, which nothing else uses.
                unsafe { sys::munmap(ptr, len) };
                return None;
            }
            flush_icache(ptr.cast::<u8>(), code.len());
            Some(ExecMem { ptr, len, frame_len })
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            if code.is_empty() {
                return None;
            }
            let len = code.len().div_ceil(4096) * 4096;
            // SAFETY: allocates fresh private RW pages for JIT code.
            let ptr = unsafe {
                win::VirtualAlloc(std::ptr::null_mut(), len, win::MEM_COMMIT | win::MEM_RESERVE, win::PAGE_READWRITE)
            };
            if ptr.is_null() {
                return None;
            }
            // SAFETY: `ptr` is a freshly allocated writable region of `len >= code.len()` bytes.
            unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), ptr.cast::<u8>(), code.len()) };
            let mut old_protect = 0u32;
            // SAFETY: transitions the freshly written pages from RW to RX (W^X).
            if unsafe { win::VirtualProtect(ptr, len, win::PAGE_EXECUTE_READ, &mut old_protect) } == 0 {
                // SAFETY: releases the pages allocated above on failure.
                unsafe { win::VirtualFree(ptr, 0, win::MEM_RELEASE) };
                return None;
            }
            Some(ExecMem { ptr, len, frame_len })
        }
        #[cfg(not(any(
            all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")),
            all(target_os = "windows", target_arch = "x86_64"),
        )))]
        {
            let _ = (code, frame_len);
            None
        }
    }

    /// Runs the code on `frame` from resume point `resume`, returning its status.
    pub fn call(&self, frame: &mut [f64], resume: u32) -> u32 {
        assert!(frame.len() >= self.frame_len, "JIT frame too small");
        // SAFETY: `ptr` holds code from the JIT's code generator, mapped executable
        // above, whose entry follows the `EntryFn` ABI; it accesses only the first
        // `frame_len` slots of the frame (checked above) and calls only helpers.
        let f: EntryFn = unsafe { std::mem::transmute::<*mut c_void, EntryFn>(self.ptr) };
        f(frame.as_mut_ptr(), resume)
    }

    /// Size of the mapping in bytes.
    pub fn mapped_len(&self) -> usize {
        self.len
    }
}

impl Drop for ExecMem {
    fn drop(&mut self) {
        #[cfg(all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86_64", target_arch = "aarch64")))]
        // SAFETY: unmaps the mapping this value owns; no code from it can be running,
        // since `call` borrows `self` for the whole run.
        unsafe {
            sys::munmap(self.ptr, self.len);
        }
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        // SAFETY: releases the VirtualAlloc mapping owned by this ExecMem.
        unsafe {
            win::VirtualFree(self.ptr, 0, win::MEM_RELEASE);
        }
        let _: *mut c_void = self.ptr;
    }
}

/// Makes freshly written code visible to instruction fetch. x86-64 keeps the caches
/// coherent; ARM64 needs the data cache cleaned and the instruction cache invalidated.
#[allow(unused_variables, dead_code)]
fn flush_icache(start: *mut u8, len: usize) {
    #[cfg(target_arch = "aarch64")]
    {
        // Cache line sizes from CTR_EL0 (readable at EL0 on Linux and Android).
        let ctr: u64;
        // SAFETY: reads a system register that user space may read; no memory access.
        unsafe { std::arch::asm!("mrs {0}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
        let dline = 4usize << ((ctr >> 16) & 0xf);
        let iline = 4usize << (ctr & 0xf);
        let begin = start as usize;
        let end = begin + len;
        let mut a = begin & !(dline - 1);
        while a < end {
            // SAFETY: cleans a cache line of the mapping written above.
            unsafe { std::arch::asm!("dc cvau, {0}", in(reg) a, options(nostack)) };
            a += dline;
        }
        // SAFETY: barrier, no memory operands.
        unsafe { std::arch::asm!("dsb ish", options(nostack)) };
        let mut a = begin & !(iline - 1);
        while a < end {
            // SAFETY: invalidates an instruction cache line of the mapping.
            unsafe { std::arch::asm!("ic ivau, {0}", in(reg) a, options(nostack)) };
            a += iline;
        }
        // SAFETY: barriers, no memory operands.
        unsafe { std::arch::asm!("dsb ish", "isb", options(nostack)) };
    }
}
