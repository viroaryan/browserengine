//! Functions compiled code calls for the operations it does not inline. On x86-64 they
//! use the `sysv64` ABI so the same x86-64 machine code works identically on Linux and
//! Windows; on ARM64 they use the platform C ABI.

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn rem(a: f64, b: f64) -> f64 {
    crate::vm::js_rem(a, b)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn rem(a: f64, b: f64) -> f64 {
    crate::vm::js_rem(a, b)
}

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn pow(a: f64, b: f64) -> f64 {
    crate::vm::js_pow(a, b)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn pow(a: f64, b: f64) -> f64 {
    crate::vm::js_pow(a, b)
}

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn to_int32(x: f64) -> i32 {
    crate::numconv::to_int32(x)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn to_int32(x: f64) -> i32 {
    crate::numconv::to_int32(x)
}

pub fn rem_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { rem as extern "sysv64" fn(f64, f64) -> f64 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { rem as extern "C" fn(f64, f64) -> f64 as usize }
}

pub fn pow_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { pow as extern "sysv64" fn(f64, f64) -> f64 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { pow as extern "C" fn(f64, f64) -> f64 as usize }
}

pub fn to_int32_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { to_int32 as extern "sysv64" fn(f64) -> i32 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { to_int32 as extern "C" fn(f64) -> i32 as usize }
}
