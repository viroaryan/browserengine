//! Sovereign ES2017–ES2025 `SharedArrayBuffer` & `Atomics` Synchronization Engine.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`).
//!
//! Provides:
//! - [`SharedMemoryHub`] & [`SharedBufferId`]: thread-safe cross-agent shared memory registry
//!   supporting fixed-length and ES2024 growable `SharedArrayBuffer`s with per-origin and
//!   global byte quotas.
//! - Lock-free coherent multi-width atomic storage backed by `Arc<Vec<AtomicU64>>` plus
//!   typed `AtomicI32`, `AtomicI64`, and `AtomicU8` cell/snapshot helpers so overlapping
//!   `Int8Array`, `Uint8Array`, `Int16Array`, `Uint16Array`, `Int32Array`, `Uint32Array`,
//!   `BigInt64Array`, and `BigUint64Array` views observe exact little-endian sequential
//!   consistency across OS threads without a single `unsafe` block.
//! - Full ES2017+ `Atomics` API: `load`, `store`, `add`, `sub`, `and`, `or`, `xor`,
//!   `exchange`, `compare_exchange`, `is_lock_free`, `pause`, `wait` (`Condvar` + timeout),
//!   `notify(count)` (strict FIFO wake order per ECMA-262 §25.4.14), and `wait_async`.
//! - High-level lock-free / futex synchronization primitives built directly on `Atomics`:
//!   [`SharedMutex`], [`SharedBarrier`], and [`SharedRingBuffer`].
#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::clone::CloneTypedArrayKind;

/// Default maximum size of a single `SharedArrayBuffer` (64 MiB).
pub const DEFAULT_MAX_SHARED_BUFFER_BYTES: usize = 64 * 1024 * 1024;
/// Default total `SharedArrayBuffer` memory budget across all origins (256 MiB).
pub const DEFAULT_MAX_TOTAL_SHARED_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum number of live `SharedArrayBuffer` instances in a hub.
pub const DEFAULT_MAX_SHARED_BUFFERS: usize = 4_096;

/// Opaque cross-thread identifier for a `SharedArrayBuffer` registered in a [`SharedMemoryHub`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct SharedBufferId(pub u64);

impl fmt::Display for SharedBufferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedBuffer#{}", self.0)
    }
}

/// Errors raised by `SharedArrayBuffer` and `Atomics` operations, aligned with ECMA-262 §25.4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AtomicsError {
    /// Out-of-bounds index, unaligned byte offset, negative/invalid length, or invalid grow size.
    RangeError(String),
    /// Non-integer TypedArray, non-waitable view (`wait`/`notify`/`waitAsync`), or kind mismatch.
    TypeError(String),
    /// Blocking `Atomics.wait` attempted on an agent where `[[CanBlock]]` is `false` (main thread).
    NotAllowedError(String),
    /// Referenced `SharedBufferId` does not exist or has been released.
    BufferNotFound(SharedBufferId),
    /// Hub memory or buffer count quota exceeded.
    ResourceExhausted(String),
}

impl AtomicsError {
    /// Returns the ECMAScript error constructor name.
    pub fn js_name(&self) -> &'static str {
        match self {
            Self::RangeError(_) => "RangeError",
            Self::TypeError(_) => "TypeError",
            Self::NotAllowedError(_) => "TypeError",
            Self::BufferNotFound(_) => "ReferenceError",
            Self::ResourceExhausted(_) => "RangeError",
        }
    }
}

impl fmt::Display for AtomicsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RangeError(m) => write!(f, "RangeError: {m}"),
            Self::TypeError(m) => write!(f, "TypeError: {m}"),
            Self::NotAllowedError(m) => write!(f, "NotAllowedError: {m}"),
            Self::BufferNotFound(id) => write!(f, "BufferNotFound: {id}"),
            Self::ResourceExhausted(m) => write!(f, "ResourceExhausted: {m}"),
        }
    }
}

impl std::error::Error for AtomicsError {}

/// Integer TypedArray element kinds eligible for `Atomics` operations (ECMA-262 §25.4.2).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[repr(u8)]
pub enum AtomicElementKind {
    Int8 = 1,
    Uint8 = 2,
    Int16 = 3,
    Uint16 = 4,
    Int32 = 5,
    Uint32 = 6,
    BigInt64 = 7,
    BigUint64 = 8,
}

impl AtomicElementKind {
    /// Size of one element in bytes (1, 2, 4, or 8).
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 => 1,
            Self::Int16 | Self::Uint16 => 2,
            Self::Int32 | Self::Uint32 => 4,
            Self::BigInt64 | Self::BigUint64 => 8,
        }
    }

    /// Required alignment in bytes (equal to element byte size).
    pub const fn alignment(self) -> usize {
        self.byte_size()
    }

    /// Returns `true` for signed integer element types.
    pub const fn is_signed(self) -> bool {
        matches!(self, Self::Int8 | Self::Int16 | Self::Int32 | Self::BigInt64)
    }

    /// Returns `true` for 64-bit `BigInt` element types (`BigInt64Array`, `BigUint64Array`).
    pub const fn is_bigint(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }

    /// Returns `true` if this element kind supports `Atomics.wait`, `Atomics.waitAsync`,
    /// and `Atomics.notify` (`Int32Array` and `BigInt64Array` per ECMA-262 §25.4.1).
    pub const fn is_waitable(self) -> bool {
        matches!(self, Self::Int32 | Self::BigInt64)
    }

    /// Returns the JavaScript TypedArray constructor name.
    pub const fn ctor_name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
        }
    }

    /// Converts a [`CloneTypedArrayKind`] into an [`AtomicElementKind`], rejecting
    /// non-atomic kinds (`Uint8ClampedArray`, `Float32Array`, `Float64Array`).
    pub fn from_clone_kind(kind: CloneTypedArrayKind) -> Result<Self, AtomicsError> {
        match kind {
            CloneTypedArrayKind::Int8 => Ok(Self::Int8),
            CloneTypedArrayKind::Uint8 => Ok(Self::Uint8),
            CloneTypedArrayKind::Int16 => Ok(Self::Int16),
            CloneTypedArrayKind::Uint16 => Ok(Self::Uint16),
            CloneTypedArrayKind::Int32 => Ok(Self::Int32),
            CloneTypedArrayKind::Uint32 => Ok(Self::Uint32),
            CloneTypedArrayKind::BigInt64 => Ok(Self::BigInt64),
            CloneTypedArrayKind::BigUint64 => Ok(Self::BigUint64),
            CloneTypedArrayKind::Uint8Clamped
            | CloneTypedArrayKind::Float32
            | CloneTypedArrayKind::Float64 => Err(AtomicsError::TypeError(format!(
                "{} is not a valid integer TypedArray for Atomics operations",
                kind.ctor_name()
            ))),
        }
    }

    /// Converts back to [`CloneTypedArrayKind`].
    pub const fn to_clone_kind(self) -> CloneTypedArrayKind {
        match self {
            Self::Int8 => CloneTypedArrayKind::Int8,
            Self::Uint8 => CloneTypedArrayKind::Uint8,
            Self::Int16 => CloneTypedArrayKind::Int16,
            Self::Uint16 => CloneTypedArrayKind::Uint16,
            Self::Int32 => CloneTypedArrayKind::Int32,
            Self::Uint32 => CloneTypedArrayKind::Uint32,
            Self::BigInt64 => CloneTypedArrayKind::BigInt64,
            Self::BigUint64 => CloneTypedArrayKind::BigUint64,
        }
    }
}

/// Typed value passed to and returned from generic `Atomics` operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AtomicValue {
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
}

impl AtomicValue {
    /// Returns the element kind of this value.
    pub const fn kind(self) -> AtomicElementKind {
        match self {
            Self::I8(_) => AtomicElementKind::Int8,
            Self::U8(_) => AtomicElementKind::Uint8,
            Self::I16(_) => AtomicElementKind::Int16,
            Self::U16(_) => AtomicElementKind::Uint16,
            Self::I32(_) => AtomicElementKind::Int32,
            Self::U32(_) => AtomicElementKind::Uint32,
            Self::I64(_) => AtomicElementKind::BigInt64,
            Self::U64(_) => AtomicElementKind::BigUint64,
        }
    }

    /// Encodes the value into its zero-extended little-endian bit representation in `u64`.
    pub const fn to_raw_bits(self) -> u64 {
        match self {
            Self::I8(v) => (v as u8) as u64,
            Self::U8(v) => v as u64,
            Self::I16(v) => (v as u16) as u64,
            Self::U16(v) => v as u64,
            Self::I32(v) => (v as u32) as u64,
            Self::U32(v) => v as u64,
            Self::I64(v) => v as u64,
            Self::U64(v) => v,
        }
    }

    /// Decodes raw zero-extended little-endian bits into a typed [`AtomicValue`].
    pub const fn from_raw_bits(kind: AtomicElementKind, raw: u64) -> Self {
        match kind {
            AtomicElementKind::Int8 => Self::I8(raw as u8 as i8),
            AtomicElementKind::Uint8 => Self::U8(raw as u8),
            AtomicElementKind::Int16 => Self::I16(raw as u16 as i16),
            AtomicElementKind::Uint16 => Self::U16(raw as u16),
            AtomicElementKind::Int32 => Self::I32(raw as u32 as i32),
            AtomicElementKind::Uint32 => Self::U32(raw as u32),
            AtomicElementKind::BigInt64 => Self::I64(raw as i64),
            AtomicElementKind::BigUint64 => Self::U64(raw),
        }
    }

    /// Coerces an `i128` using ECMA-262 modulo wrapping semantics for `kind`.
    pub const fn from_i128_wrapping(kind: AtomicElementKind, v: i128) -> Self {
        match kind {
            AtomicElementKind::Int8 => Self::I8(v as i8),
            AtomicElementKind::Uint8 => Self::U8(v as u8),
            AtomicElementKind::Int16 => Self::I16(v as i16),
            AtomicElementKind::Uint16 => Self::U16(v as u16),
            AtomicElementKind::Int32 => Self::I32(v as i32),
            AtomicElementKind::Uint32 => Self::U32(v as u32),
            AtomicElementKind::BigInt64 => Self::I64(v as i64),
            AtomicElementKind::BigUint64 => Self::U64(v as u64),
        }
    }

    /// Extracts as `i64` (sign-extending signed types, zero-extending unsigned types up to u32;
    /// `U64` wraps via `as i64`).
    pub const fn as_i64(self) -> i64 {
        match self {
            Self::I8(v) => v as i64,
            Self::U8(v) => v as i64,
            Self::I16(v) => v as i64,
            Self::U16(v) => v as i64,
            Self::I32(v) => v as i64,
            Self::U32(v) => v as i64,
            Self::I64(v) => v,
            Self::U64(v) => v as i64,
        }
    }

    /// Extracts as `i32` if `Self::I32`, otherwise returns `None`.
    pub const fn as_i32(self) -> Option<i32> {
        match self {
            Self::I32(v) => Some(v),
            _ => None,
        }
    }
}

impl fmt::Display for AtomicValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I8(v) => write!(f, "{v}"),
            Self::U8(v) => write!(f, "{v}"),
            Self::I16(v) => write!(f, "{v}"),
            Self::U16(v) => write!(f, "{v}"),
            Self::I32(v) => write!(f, "{v}"),
            Self::U32(v) => write!(f, "{v}"),
            Self::I64(v) => write!(f, "{v}n"),
            Self::U64(v) => write!(f, "{v}n"),
        }
    }
}

/// Result of `Atomics.wait` (ECMA-262 §25.4.13).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WaitResult {
    /// Woken by `Atomics.notify`.
    Ok,
    /// The value at the address did not match `expected` before waiting.
    NotEqual,
    /// The wait timed out before being notified.
    TimedOut,
}

impl WaitResult {
    /// Returns the ECMAScript string representation (`"ok"`, `"not-equal"`, `"timed-out"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotEqual => "not-equal",
            Self::TimedOut => "timed-out",
        }
    }
}

impl fmt::Display for WaitResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of `Atomics.waitAsync` (ECMA-262 §25.4.14).
#[derive(Debug)]
pub enum WaitAsyncResult {
    /// Resolved synchronously (`{ async: false, value: "not-equal" | "timed-out" }`).
    Immediate(WaitResult),
    /// Pending asynchronously (`{ async: true, value: Promise<"ok" | "timed-out"> }`).
    Pending(AsyncWaitHandle),
}

impl WaitAsyncResult {
    /// Returns `true` if the wait is pending asynchronously.
    pub fn is_async(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    /// Returns the immediate result if resolved synchronously.
    pub fn immediate(&self) -> Option<WaitResult> {
        match self {
            Self::Immediate(r) => Some(*r),
            Self::Pending(_) => None,
        }
    }
}

/// Internal read-modify-write operation kind.
#[derive(Clone, Copy, Debug)]
enum RmwOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Exchange,
}

impl RmwOp {
    /// Applies the RMW operation on exact-width masked bits `old` and `arg`.
    #[inline]
    fn apply(self, old: u64, arg: u64, size: usize) -> u64 {
        match size {
            1 => {
                let a = old as u8;
                let b = arg as u8;
                let r = match self {
                    Self::Add => a.wrapping_add(b),
                    Self::Sub => a.wrapping_sub(b),
                    Self::And => a & b,
                    Self::Or => a | b,
                    Self::Xor => a ^ b,
                    Self::Exchange => b,
                };
                r as u64
            }
            2 => {
                let a = old as u16;
                let b = arg as u16;
                let r = match self {
                    Self::Add => a.wrapping_add(b),
                    Self::Sub => a.wrapping_sub(b),
                    Self::And => a & b,
                    Self::Or => a | b,
                    Self::Xor => a ^ b,
                    Self::Exchange => b,
                };
                r as u64
            }
            4 => {
                let a = old as u32;
                let b = arg as u32;
                let r = match self {
                    Self::Add => a.wrapping_add(b),
                    Self::Sub => a.wrapping_sub(b),
                    Self::And => a & b,
                    Self::Or => a | b,
                    Self::Xor => a ^ b,
                    Self::Exchange => b,
                };
                r as u64
            }
            _ => match self {
                Self::Add => old.wrapping_add(arg),
                Self::Sub => old.wrapping_sub(arg),
                Self::And => old & arg,
                Self::Or => old | arg,
                Self::Xor => old ^ arg,
                Self::Exchange => arg,
            },
        }
    }
}

/// Lock-free, 100% safe shared memory backing block for a single `SharedArrayBuffer`.
///
/// Internally stores 64-bit little-endian atomic words (`Arc<Vec<AtomicU64>>`) padded up to
/// `max_byte_length`. Because every aligned 1-, 2-, 4-, or 8-byte access satisfies
/// `(byte_offset % 8) + byte_size <= 8`, every atomic operation executes completely within
/// a single `AtomicU64` word, guaranteeing hardware-level sequential consistency across
/// overlapping views of arbitrary integer widths without any `unsafe` code.
pub struct SharedMemoryBlock {
    id: SharedBufferId,
    origin: String,
    words: Arc<Vec<AtomicU64>>,
    byte_length: AtomicUsize,
    max_byte_length: usize,
    growable: bool,
    ref_count: AtomicUsize,
}

impl fmt::Debug for SharedMemoryBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedMemoryBlock")
            .field("id", &self.id)
            .field("origin", &self.origin)
            .field("byte_length", &self.byte_length())
            .field("max_byte_length", &self.max_byte_length)
            .field("growable", &self.growable)
            .finish()
    }
}

impl SharedMemoryBlock {
    /// Allocates a zero-initialized shared memory block.
    fn new(
        id: SharedBufferId,
        origin: String,
        byte_length: usize,
        max_byte_length: usize,
        growable: bool,
    ) -> Self {
        let word_count = max_byte_length.div_ceil(8);
        let mut words = Vec::with_capacity(word_count);
        for _ in 0..word_count {
            words.push(AtomicU64::new(0));
        }
        Self {
            id,
            origin,
            words: Arc::new(words),
            byte_length: AtomicUsize::new(byte_length),
            max_byte_length,
            growable,
            ref_count: AtomicUsize::new(1),
        }
    }

    /// Returns the buffer's unique identifier.
    pub fn id(&self) -> SharedBufferId {
        self.id
    }

    /// Returns the owning origin string.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Returns the current byte length (`SeqCst` load for ES2024 growable buffers).
    pub fn byte_length(&self) -> usize {
        self.byte_length.load(Ordering::SeqCst)
    }

    /// Returns the maximum byte length (equals `byte_length` for non-growable buffers).
    pub fn max_byte_length(&self) -> usize {
        self.max_byte_length
    }

    /// Returns `true` if this buffer was created with `maxByteLength` (ES2024 growable).
    pub fn is_growable(&self) -> bool {
        self.growable
    }

    /// Grows a growable `SharedArrayBuffer` atomically to `new_byte_length` (ES2024 §25.2.4.2).
    pub fn grow(&self, new_byte_length: usize) -> Result<usize, AtomicsError> {
        if !self.growable {
            return Err(AtomicsError::TypeError(
                "SharedArrayBuffer.prototype.grow called on a non-growable SharedArrayBuffer"
                    .into(),
            ));
        }
        if new_byte_length > self.max_byte_length {
            return Err(AtomicsError::RangeError(format!(
                "newByteLength ({new_byte_length}) exceeds maxByteLength ({})",
                self.max_byte_length
            )));
        }
        let mut current = self.byte_length.load(Ordering::SeqCst);
        loop {
            if new_byte_length < current {
                return Err(AtomicsError::RangeError(format!(
                    "newByteLength ({new_byte_length}) cannot shrink SharedArrayBuffer (current {current})"
                )));
            }
            if new_byte_length == current {
                return Ok(current);
            }
            match self.byte_length.compare_exchange_weak(
                current,
                new_byte_length,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(prev) => return Ok(prev),
                Err(observed) => current = observed,
            }
        }
    }

    /// Validates that `[byte_offset, byte_offset + size)` is aligned and within `byte_length()`.
    #[inline]
    fn check_bounds(&self, byte_offset: usize, size: usize) -> Result<(), AtomicsError> {
        if !size.is_power_of_two() || size > 8 {
            return Err(AtomicsError::RangeError(format!("invalid atomic element size {size}")));
        }
        if !byte_offset.is_multiple_of(size) {
            return Err(AtomicsError::RangeError(format!(
                "byte offset {byte_offset} is not aligned to {size}-byte boundary"
            )));
        }
        let end = byte_offset
            .checked_add(size)
            .ok_or_else(|| AtomicsError::RangeError("byte offset overflow".into()))?;
        let len = self.byte_length.load(Ordering::SeqCst);
        if end > len {
            return Err(AtomicsError::RangeError(format!(
                "access [{byte_offset}..{end}) out of bounds for SharedArrayBuffer of length {len}"
            )));
        }
        Ok(())
    }

    #[inline]
    const fn word_mask(size: usize) -> u64 {
        match size {
            1 => 0xFF,
            2 => 0xFFFF,
            4 => 0xFFFF_FFFF,
            _ => u64::MAX,
        }
    }

    /// Sequentially consistent atomic load of `size` bytes at aligned `byte_offset`.
    pub fn atomic_load_raw(&self, byte_offset: usize, size: usize) -> Result<u64, AtomicsError> {
        self.check_bounds(byte_offset, size)?;
        let word_idx = byte_offset / 8;
        let shift = (byte_offset % 8) * 8;
        let mask = Self::word_mask(size);
        let word = self.words[word_idx].load(Ordering::SeqCst);
        Ok((word >> shift) & mask)
    }

    /// Sequentially consistent atomic store of `size` bytes at aligned `byte_offset`.
    pub fn atomic_store_raw(
        &self,
        byte_offset: usize,
        size: usize,
        raw_val: u64,
    ) -> Result<(), AtomicsError> {
        self.check_bounds(byte_offset, size)?;
        let word_idx = byte_offset / 8;
        if size == 8 {
            self.words[word_idx].store(raw_val, Ordering::SeqCst);
            return Ok(());
        }
        let shift = (byte_offset % 8) * 8;
        let mask = Self::word_mask(size);
        let shifted_mask = mask << shift;
        let shifted_val = (raw_val & mask) << shift;
        let _ = self.words[word_idx].try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
            Some((cur & !shifted_mask) | shifted_val)
        });
        Ok(())
    }

    /// Sequentially consistent read-modify-write (`add`/`sub`/`and`/`or`/`xor`/`exchange`).
    fn atomic_rmw_raw(
        &self,
        byte_offset: usize,
        size: usize,
        arg: u64,
        op: RmwOp,
    ) -> Result<u64, AtomicsError> {
        self.check_bounds(byte_offset, size)?;
        let word_idx = byte_offset / 8;
        if size == 8 {
            let prev = match op {
                RmwOp::Add => self.words[word_idx].fetch_add(arg, Ordering::SeqCst),
                RmwOp::Sub => self.words[word_idx].fetch_sub(arg, Ordering::SeqCst),
                RmwOp::And => self.words[word_idx].fetch_and(arg, Ordering::SeqCst),
                RmwOp::Or => self.words[word_idx].fetch_or(arg, Ordering::SeqCst),
                RmwOp::Xor => self.words[word_idx].fetch_xor(arg, Ordering::SeqCst),
                RmwOp::Exchange => self.words[word_idx].swap(arg, Ordering::SeqCst),
            };
            return Ok(prev);
        }
        let shift = (byte_offset % 8) * 8;
        let mask = Self::word_mask(size);
        let shifted_mask = mask << shift;
        let mut old_sub = 0u64;
        let _ = self.words[word_idx].try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
            let sub = (cur >> shift) & mask;
            old_sub = sub;
            let next_sub = op.apply(sub, arg, size) & mask;
            Some((cur & !shifted_mask) | (next_sub << shift))
        });
        Ok(old_sub)
    }

    /// Sequentially consistent compare-and-exchange returning the previous value at `byte_offset`.
    pub fn atomic_compare_exchange_raw(
        &self,
        byte_offset: usize,
        size: usize,
        expected: u64,
        replacement: u64,
    ) -> Result<u64, AtomicsError> {
        self.check_bounds(byte_offset, size)?;
        let word_idx = byte_offset / 8;
        if size == 8 {
            return match self.words[word_idx].compare_exchange(
                expected,
                replacement,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(prev) | Err(prev) => Ok(prev),
            };
        }
        let shift = (byte_offset % 8) * 8;
        let mask = Self::word_mask(size);
        let shifted_mask = mask << shift;
        let exp_masked = expected & mask;
        let rep_shifted = (replacement & mask) << shift;
        match self.words[word_idx].try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
            let sub = (cur >> shift) & mask;
            if sub == exp_masked {
                Some((cur & !shifted_mask) | rep_shifted)
            } else {
                None
            }
        }) {
            Ok(prev_word) => Ok((prev_word >> shift) & mask),
            Err(observed_word) => Ok((observed_word >> shift) & mask),
        }
    }

    /// Reads an arbitrary byte slice snapshot (e.g. for `SharedArrayBuffer.prototype.slice` or `DataView`).
    pub fn read_bytes(&self, byte_offset: usize, len: usize) -> Result<Vec<u8>, AtomicsError> {
        let end = byte_offset
            .checked_add(len)
            .ok_or_else(|| AtomicsError::RangeError("byte range overflow".into()))?;
        let cur_len = self.byte_length.load(Ordering::SeqCst);
        if end > cur_len {
            return Err(AtomicsError::RangeError(format!(
                "read_bytes [{byte_offset}..{end}) out of bounds (len {cur_len})"
            )));
        }
        let mut out = vec![0u8; len];
        let mut i = 0;
        while i < len {
            let abs = byte_offset + i;
            let word = self.words[abs / 8].load(Ordering::Acquire);
            let bytes = word.to_le_bytes();
            let start_in_word = abs % 8;
            let copy_n = (8 - start_in_word).min(len - i);
            out[i..i + copy_n].copy_from_slice(&bytes[start_in_word..start_in_word + copy_n]);
            i += copy_n;
        }
        Ok(out)
    }

    /// Writes a byte slice into the shared buffer using atomic word updates.
    pub fn write_bytes(&self, byte_offset: usize, data: &[u8]) -> Result<(), AtomicsError> {
        let end = byte_offset
            .checked_add(data.len())
            .ok_or_else(|| AtomicsError::RangeError("byte range overflow".into()))?;
        let cur_len = self.byte_length.load(Ordering::SeqCst);
        if end > cur_len {
            return Err(AtomicsError::RangeError(format!(
                "write_bytes [{byte_offset}..{end}) out of bounds (len {cur_len})"
            )));
        }
        let mut i = 0;
        while i < data.len() {
            let abs = byte_offset + i;
            let word_idx = abs / 8;
            let start_in_word = abs % 8;
            let copy_n = (8 - start_in_word).min(data.len() - i);
            if start_in_word == 0 && copy_n == 8 {
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&data[i..i + 8]);
                self.words[word_idx].store(u64::from_le_bytes(arr), Ordering::Release);
            } else {
                let slice = &data[i..i + copy_n];
                let _ = self.words[word_idx].try_update(
                    Ordering::AcqRel,
                    Ordering::Acquire,
                    |cur| {
                        let mut arr = cur.to_le_bytes();
                        arr[start_in_word..start_in_word + copy_n].copy_from_slice(slice);
                        Some(u64::from_le_bytes(arr))
                    },
                );
            }
            i += copy_n;
        }
        Ok(())
    }

    /// Copies the buffer contents into an `Arc<Vec<AtomicU8>>` byte-granular snapshot
    /// for byte-addressed interop.
    pub fn to_atomic_byte_vec(&self) -> Arc<Vec<AtomicU8>> {
        let len = self.byte_length();
        let bytes = self.read_bytes(0, len).unwrap_or_default();
        let atomic_bytes: Vec<AtomicU8> = bytes.into_iter().map(AtomicU8::new).collect();
        Arc::new(atomic_bytes)
    }
}

/// Standalone 100% safe byte-granular shared array backed directly by `Arc<Vec<AtomicU8>>`.
///
/// Useful for byte-stream / SIMD-free lock-free byte rings and direct `Uint8Array` views.
#[derive(Clone, Debug)]
pub struct AtomicByteBuffer {
    bytes: Arc<Vec<AtomicU8>>,
}

impl AtomicByteBuffer {
    /// Creates a zero-initialized `AtomicByteBuffer` of `len` bytes.
    pub fn new(len: usize) -> Self {
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push(AtomicU8::new(0));
        }
        Self { bytes: Arc::new(bytes) }
    }

    /// Returns the length in bytes.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns `true` if the buffer has zero length.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Loads one byte with `SeqCst` ordering.
    pub fn load(&self, index: usize) -> Result<u8, AtomicsError> {
        self.bytes
            .get(index)
            .map(|a| a.load(Ordering::SeqCst))
            .ok_or_else(|| AtomicsError::RangeError(format!("byte index {index} out of bounds")))
    }

    /// Stores one byte with `SeqCst` ordering.
    pub fn store(&self, index: usize, value: u8) -> Result<(), AtomicsError> {
        let slot = self
            .bytes
            .get(index)
            .ok_or_else(|| AtomicsError::RangeError(format!("byte index {index} out of bounds")))?;
        slot.store(value, Ordering::SeqCst);
        Ok(())
    }

    /// Atomic fetch-add on a single byte with `SeqCst` ordering.
    pub fn fetch_add(&self, index: usize, value: u8) -> Result<u8, AtomicsError> {
        let slot = self
            .bytes
            .get(index)
            .ok_or_else(|| AtomicsError::RangeError(format!("byte index {index} out of bounds")))?;
        Ok(slot.fetch_add(value, Ordering::SeqCst))
    }

    /// Atomic compare-exchange on a single byte with `SeqCst` ordering.
    pub fn compare_exchange(
        &self,
        index: usize,
        expected: u8,
        replacement: u8,
    ) -> Result<u8, AtomicsError> {
        let slot = self
            .bytes
            .get(index)
            .ok_or_else(|| AtomicsError::RangeError(format!("byte index {index} out of bounds")))?;
        match slot.compare_exchange(expected, replacement, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(prev) | Err(prev) => Ok(prev),
        }
    }

    /// Returns a clone of the underlying `Arc<Vec<AtomicU8>>`.
    pub fn as_arc(&self) -> Arc<Vec<AtomicU8>> {
        Arc::clone(&self.bytes)
    }
}

/// Standalone 100% safe waitable 32-bit atomic cell (`AtomicI32` + `Condvar` futex).
#[derive(Debug)]
pub struct WaitableI32Cell {
    value: AtomicI32,
    lock: Mutex<()>,
    cvar: Condvar,
}

impl WaitableI32Cell {
    /// Creates a new waitable `AtomicI32` cell initialized to `initial`.
    pub fn new(initial: i32) -> Self {
        Self { value: AtomicI32::new(initial), lock: Mutex::new(()), cvar: Condvar::new() }
    }

    /// Loads the current value (`SeqCst`).
    pub fn load(&self) -> i32 {
        self.value.load(Ordering::SeqCst)
    }

    /// Stores a new value (`SeqCst`).
    pub fn store(&self, v: i32) {
        self.value.store(v, Ordering::SeqCst);
    }

    /// Atomic `fetch_add` (`SeqCst`).
    pub fn fetch_add(&self, v: i32) -> i32 {
        self.value.fetch_add(v, Ordering::SeqCst)
    }

    /// Atomic `compare_exchange` (`SeqCst`).
    pub fn compare_exchange(&self, expected: i32, replacement: i32) -> Result<i32, i32> {
        self.value.compare_exchange(expected, replacement, Ordering::SeqCst, Ordering::SeqCst)
    }

    /// Blocks while `self.load() == expected`, up to `timeout`.
    pub fn wait(&self, expected: i32, timeout: Option<Duration>) -> WaitResult {
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.value.load(Ordering::SeqCst) != expected {
            return WaitResult::NotEqual;
        }
        match timeout {
            None => {
                let _guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                WaitResult::Ok
            }
            Some(dur) if dur.is_zero() => WaitResult::TimedOut,
            Some(dur) => {
                let (_g, res) = self.cvar.wait_timeout(guard, dur).unwrap_or_else(|e| e.into_inner());
                guard = _g;
                drop(guard);
                if res.timed_out() { WaitResult::TimedOut } else { WaitResult::Ok }
            }
        }
    }

    /// Wakes one waiter blocked in [`Self::wait`].
    pub fn notify_one(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cvar.notify_one();
    }

    /// Wakes all waiters blocked in [`Self::wait`].
    pub fn notify_all(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cvar.notify_all();
    }
}

/// Standalone 100% safe waitable 64-bit atomic cell (`AtomicI64` + `Condvar` futex).
#[derive(Debug)]
pub struct WaitableI64Cell {
    value: AtomicI64,
    lock: Mutex<()>,
    cvar: Condvar,
}

impl WaitableI64Cell {
    /// Creates a new waitable `AtomicI64` cell initialized to `initial`.
    pub fn new(initial: i64) -> Self {
        Self { value: AtomicI64::new(initial), lock: Mutex::new(()), cvar: Condvar::new() }
    }

    /// Loads the current value (`SeqCst`).
    pub fn load(&self) -> i64 {
        self.value.load(Ordering::SeqCst)
    }

    /// Stores a new value (`SeqCst`).
    pub fn store(&self, v: i64) {
        self.value.store(v, Ordering::SeqCst);
    }

    /// Atomic `fetch_add` (`SeqCst`).
    pub fn fetch_add(&self, v: i64) -> i64 {
        self.value.fetch_add(v, Ordering::SeqCst)
    }

    /// Atomic `compare_exchange` (`SeqCst`).
    pub fn compare_exchange(&self, expected: i64, replacement: i64) -> Result<i64, i64> {
        self.value.compare_exchange(expected, replacement, Ordering::SeqCst, Ordering::SeqCst)
    }

    /// Blocks while `self.load() == expected`, up to `timeout`.
    pub fn wait(&self, expected: i64, timeout: Option<Duration>) -> WaitResult {
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.value.load(Ordering::SeqCst) != expected {
            return WaitResult::NotEqual;
        }
        match timeout {
            None => {
                let _guard = self.cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                WaitResult::Ok
            }
            Some(dur) if dur.is_zero() => WaitResult::TimedOut,
            Some(dur) => {
                let (_g, res) = self.cvar.wait_timeout(guard, dur).unwrap_or_else(|e| e.into_inner());
                if res.timed_out() { WaitResult::TimedOut } else { WaitResult::Ok }
            }
        }
    }

    /// Wakes one waiter blocked in [`Self::wait`].
    pub fn notify_one(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cvar.notify_one();
    }

    /// Wakes all waiters blocked in [`Self::wait`].
    pub fn notify_all(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.cvar.notify_all();
    }
}

/// Key identifying a specific waitable address `(SharedBufferId, byte_offset)` in the waiter list.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct WaitLocation {
    buffer_id: SharedBufferId,
    byte_offset: usize,
}

/// Resolution state of a single synchronous or asynchronous waiter entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WaiterState {
    Waiting,
    Notified,
    TimedOut,
    Cancelled,
}

/// Shared state for a single waiter (either sync `Atomics.wait` or async `Atomics.waitAsync`).
struct WaiterEntry {
    id: u64,
    is_async: bool,
    deadline: Option<Instant>,
    state: Mutex<WaiterState>,
    cvar: Condvar,
    /// Optional completion notification flag for lock-free fast polling.
    settled: AtomicBool,
}

impl WaiterEntry {
    fn new(id: u64, is_async: bool, deadline: Option<Instant>) -> Self {
        Self {
            id,
            is_async,
            deadline,
            state: Mutex::new(WaiterState::Waiting),
            cvar: Condvar::new(),
            settled: AtomicBool::new(false),
        }
    }

    /// Attempts to transition from `Waiting` -> `Notified`. Returns `true` if this waiter
    /// was actively waiting and has now been woken.
    fn try_notify(&self) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *st != WaiterState::Waiting {
            return false;
        }
        if let Some(dl) = self.deadline
            && Instant::now() >= dl
        {
            *st = WaiterState::TimedOut;
            self.settled.store(true, Ordering::Release);
            self.cvar.notify_all();
            return false;
        }
        *st = WaiterState::Notified;
        self.settled.store(true, Ordering::Release);
        self.cvar.notify_all();
        true
    }

    /// Checks whether an async waiter's deadline has expired and settles it to `TimedOut` if so.
    fn check_timeout(&self) -> WaiterState {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *st == WaiterState::Waiting
            && let Some(dl) = self.deadline
            && Instant::now() >= dl
        {
            *st = WaiterState::TimedOut;
            self.settled.store(true, Ordering::Release);
            self.cvar.notify_all();
        }
        *st
    }
}

/// Handle representing a pending `Atomics.waitAsync` Promise.
pub struct AsyncWaitHandle {
    location: WaitLocation,
    entry: Arc<WaiterEntry>,
    hub_inner: Arc<SharedMemoryHubInner>,
}

impl fmt::Debug for AsyncWaitHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncWaitHandle")
            .field("buffer_id", &self.location.buffer_id)
            .field("byte_offset", &self.location.byte_offset)
            .field("waiter_id", &self.entry.id)
            .field("settled", &self.entry.settled.load(Ordering::Acquire))
            .finish()
    }
}

impl AsyncWaitHandle {
    /// Non-blocking poll of the pending `waitAsync` promise.
    ///
    /// Returns `Some(WaitResult::Ok)` if notified, `Some(WaitResult::TimedOut)` if its timeout
    /// elapsed, or `None` if still pending.
    pub fn try_poll(&self) -> Option<WaitResult> {
        match self.entry.check_timeout() {
            WaiterState::Waiting => None,
            WaiterState::Notified => Some(WaitResult::Ok),
            WaiterState::TimedOut | WaiterState::Cancelled => {
                self.remove_from_waiter_table();
                Some(WaitResult::TimedOut)
            }
        }
    }

    /// Blocks the calling thread until this async wait settles (either via `notify` or its
    /// configured timeout, or an optional external `max_wait` cap).
    pub fn wait_blocking(&self, max_wait: Option<Duration>) -> Option<WaitResult> {
        let mut st = self.entry.state.lock().unwrap_or_else(|e| e.into_inner());
        let cap_deadline = max_wait.map(|d| Instant::now() + d);
        loop {
            match *st {
                WaiterState::Notified => return Some(WaitResult::Ok),
                WaiterState::TimedOut | WaiterState::Cancelled => {
                    drop(st);
                    self.remove_from_waiter_table();
                    return Some(WaitResult::TimedOut);
                }
                WaiterState::Waiting => {
                    let now = Instant::now();
                    if let Some(dl) = self.entry.deadline
                        && now >= dl
                    {
                        *st = WaiterState::TimedOut;
                        self.entry.settled.store(true, Ordering::Release);
                        drop(st);
                        self.remove_from_waiter_table();
                        return Some(WaitResult::TimedOut);
                    }
                    if let Some(cap) = cap_deadline
                        && now >= cap
                    {
                        return None;
                    }
                    let next_dl = match (self.entry.deadline, cap_deadline) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    match next_dl {
                        None => {
                            st = self.entry.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                        }
                        Some(dl) => {
                            let rem = dl.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                continue;
                            }
                            let (next_st, _) = self
                                .entry
                                .cvar
                                .wait_timeout(st, rem)
                                .unwrap_or_else(|e| e.into_inner());
                            st = next_st;
                        }
                    }
                }
            }
        }
    }

    /// Cancels a pending async wait and removes it from the waiter table.
    pub fn cancel(&self) {
        {
            let mut st = self.entry.state.lock().unwrap_or_else(|e| e.into_inner());
            if *st == WaiterState::Waiting {
                *st = WaiterState::Cancelled;
                self.entry.settled.store(true, Ordering::Release);
                self.entry.cvar.notify_all();
            }
        }
        self.remove_from_waiter_table();
    }

    /// Returns `true` if the async wait has already settled.
    pub fn is_settled(&self) -> bool {
        self.try_poll().is_some()
    }

    fn remove_from_waiter_table(&self) {
        let mut table = self.hub_inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(queue) = table.get_mut(&self.location) {
            queue.retain(|w| w.id != self.entry.id);
            if queue.is_empty() {
                table.remove(&self.location);
            }
        }
    }
}

/// Configuration quotas for a [`SharedMemoryHub`].
#[derive(Clone, Copy, Debug)]
pub struct SharedMemoryConfig {
    pub max_buffer_bytes: usize,
    pub max_total_bytes: usize,
    pub max_buffers: usize,
}

impl Default for SharedMemoryConfig {
    fn default() -> Self {
        Self {
            max_buffer_bytes: DEFAULT_MAX_SHARED_BUFFER_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_SHARED_BYTES,
            max_buffers: DEFAULT_MAX_SHARED_BUFFERS,
        }
    }
}

/// Snapshot of runtime telemetry for a [`SharedMemoryHub`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedMemoryStats {
    pub active_buffers: usize,
    pub allocated_bytes: usize,
    pub peak_allocated_bytes: usize,
    pub total_buffers_created: u64,
    pub total_atomic_ops: u64,
    pub total_waits: u64,
    pub total_async_waits: u64,
    pub total_notifies: u64,
    pub total_woken: u64,
    pub total_timeouts: u64,
}

struct SharedMemoryHubInner {
    config: SharedMemoryConfig,
    next_buffer_id: AtomicU64,
    next_waiter_id: AtomicU64,
    buffers: RwLock<HashMap<SharedBufferId, Arc<SharedMemoryBlock>>>,
    /// Critical section protecting the per-address FIFO waiter queues (`ECMA-262 §25.4.1.1`).
    waiters: Mutex<HashMap<WaitLocation, VecDeque<Arc<WaiterEntry>>>>,
    allocated_bytes: AtomicUsize,
    peak_allocated_bytes: AtomicUsize,
    total_buffers_created: AtomicU64,
    total_atomic_ops: AtomicU64,
    total_waits: AtomicU64,
    total_async_waits: AtomicU64,
    total_notifies: AtomicU64,
    total_woken: AtomicU64,
    total_timeouts: AtomicU64,
}

/// Thread-safe cross-agent hub managing all `SharedArrayBuffer`s and `Atomics` waiter queues.
///
/// Cheaply `Clone`able across OS threads (main thread, dedicated workers, shared workers,
/// worklets) while sharing the exact same backing memory and futex waiter table.
#[derive(Clone)]
pub struct SharedMemoryHub {
    inner: Arc<SharedMemoryHubInner>,
}

impl Default for SharedMemoryHub {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for SharedMemoryHub {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedMemoryHub").field("stats", &self.stats()).finish()
    }
}

impl SharedMemoryHub {
    /// Creates a new `SharedMemoryHub` with default quotas.
    pub fn new() -> Self {
        Self::with_config(SharedMemoryConfig::default())
    }

    /// Creates a new `SharedMemoryHub` with custom quota configuration.
    pub fn with_config(config: SharedMemoryConfig) -> Self {
        Self {
            inner: Arc::new(SharedMemoryHubInner {
                config,
                next_buffer_id: AtomicU64::new(1),
                next_waiter_id: AtomicU64::new(1),
                buffers: RwLock::new(HashMap::new()),
                waiters: Mutex::new(HashMap::new()),
                allocated_bytes: AtomicUsize::new(0),
                peak_allocated_bytes: AtomicUsize::new(0),
                total_buffers_created: AtomicU64::new(0),
                total_atomic_ops: AtomicU64::new(0),
                total_waits: AtomicU64::new(0),
                total_async_waits: AtomicU64::new(0),
                total_notifies: AtomicU64::new(0),
                total_woken: AtomicU64::new(0),
                total_timeouts: AtomicU64::new(0),
            }),
        }
    }

    /// Allocates a fixed-length `SharedArrayBuffer` of `byte_length` bytes.
    pub fn create_buffer(
        &self,
        origin: impl Into<String>,
        byte_length: usize,
    ) -> Result<SharedBufferId, AtomicsError> {
        self.allocate_internal(origin.into(), byte_length, byte_length, false)
    }

    /// Allocates an ES2024 growable `SharedArrayBuffer` with initial `byte_length` and
    /// ceiling `max_byte_length`.
    pub fn create_growable_buffer(
        &self,
        origin: impl Into<String>,
        byte_length: usize,
        max_byte_length: usize,
    ) -> Result<SharedBufferId, AtomicsError> {
        if byte_length > max_byte_length {
            return Err(AtomicsError::RangeError(format!(
                "byteLength ({byte_length}) must not exceed maxByteLength ({max_byte_length})"
            )));
        }
        self.allocate_internal(origin.into(), byte_length, max_byte_length, true)
    }

    fn allocate_internal(
        &self,
        origin: String,
        byte_length: usize,
        max_byte_length: usize,
        growable: bool,
    ) -> Result<SharedBufferId, AtomicsError> {
        if max_byte_length > self.inner.config.max_buffer_bytes {
            return Err(AtomicsError::ResourceExhausted(format!(
                "requested SharedArrayBuffer ({max_byte_length} B) exceeds per-buffer limit ({} B)",
                self.inner.config.max_buffer_bytes
            )));
        }

        let mut map = self.inner.buffers.write().unwrap_or_else(|e| e.into_inner());
        if map.len() >= self.inner.config.max_buffers {
            return Err(AtomicsError::ResourceExhausted(format!(
                "maximum live SharedArrayBuffers ({}) reached",
                self.inner.config.max_buffers
            )));
        }

        let cur_total = self.inner.allocated_bytes.load(Ordering::Acquire);
        let new_total = cur_total
            .checked_add(max_byte_length)
            .ok_or_else(|| AtomicsError::ResourceExhausted("total byte budget overflow".into()))?;
        if new_total > self.inner.config.max_total_bytes {
            return Err(AtomicsError::ResourceExhausted(format!(
                "allocating {max_byte_length} B would exceed hub budget ({} B)",
                self.inner.config.max_total_bytes
            )));
        }

        let id = SharedBufferId(self.inner.next_buffer_id.fetch_add(1, Ordering::Relaxed));
        let block = Arc::new(SharedMemoryBlock::new(
            id,
            origin,
            byte_length,
            max_byte_length,
            growable,
        ));
        map.insert(id, block);
        let after = self.inner.allocated_bytes.fetch_add(max_byte_length, Ordering::AcqRel)
            + max_byte_length;
        self.inner.peak_allocated_bytes.fetch_max(after, Ordering::AcqRel);
        self.inner.total_buffers_created.fetch_add(1, Ordering::Relaxed);
        Ok(id)
    }

    /// Looks up a live [`SharedMemoryBlock`] by ID.
    pub fn get_block(&self, id: SharedBufferId) -> Result<Arc<SharedMemoryBlock>, AtomicsError> {
        let map = self.inner.buffers.read().unwrap_or_else(|e| e.into_inner());
        map.get(&id).cloned().ok_or(AtomicsError::BufferNotFound(id))
    }

    /// Increments the logical reference count when a `SharedArrayBuffer` handle is cloned
    /// across a `postMessage` boundary.
    pub fn retain(&self, id: SharedBufferId) -> Result<usize, AtomicsError> {
        let block = self.get_block(id)?;
        Ok(block.ref_count.fetch_add(1, Ordering::AcqRel) + 1)
    }

    /// Decrements the logical reference count; removes the buffer from the hub when it hits 0.
    pub fn release(&self, id: SharedBufferId) -> Result<bool, AtomicsError> {
        let mut map = self.inner.buffers.write().unwrap_or_else(|e| e.into_inner());
        let Some(block) = map.get(&id) else {
            return Err(AtomicsError::BufferNotFound(id));
        };
        let prev = block.ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            let removed = map.remove(&id).unwrap();
            self.inner.allocated_bytes.fetch_sub(removed.max_byte_length, Ordering::AcqRel);
            drop(map);
            self.cancel_waiters_for_buffer(id);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Immediately removes a buffer regardless of refcount and cancels any waiters on it.
    pub fn drop_buffer(&self, id: SharedBufferId) -> bool {
        let mut map = self.inner.buffers.write().unwrap_or_else(|e| e.into_inner());
        if let Some(removed) = map.remove(&id) {
            self.inner.allocated_bytes.fetch_sub(removed.max_byte_length, Ordering::AcqRel);
            drop(map);
            self.cancel_waiters_for_buffer(id);
            true
        } else {
            false
        }
    }

    /// Drops all `SharedArrayBuffer`s belonging to `origin`.
    pub fn clear_origin(&self, origin: &str) -> usize {
        let removed_ids: Vec<SharedBufferId> = {
            let mut map = self.inner.buffers.write().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<SharedBufferId> =
                map.iter().filter(|(_, b)| b.origin == origin).map(|(id, _)| *id).collect();
            for &id in &ids {
                if let Some(b) = map.remove(&id) {
                    self.inner.allocated_bytes.fetch_sub(b.max_byte_length, Ordering::AcqRel);
                }
            }
            ids
        };
        for &id in &removed_ids {
            self.cancel_waiters_for_buffer(id);
        }
        removed_ids.len()
    }

    fn cancel_waiters_for_buffer(&self, id: SharedBufferId) {
        let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<WaitLocation> =
            table.keys().copied().filter(|k| k.buffer_id == id).collect();
        for key in keys {
            if let Some(queue) = table.remove(&key) {
                for entry in queue {
                    let mut st = entry.state.lock().unwrap_or_else(|e| e.into_inner());
                    if *st == WaiterState::Waiting {
                        *st = WaiterState::Cancelled;
                        entry.settled.store(true, Ordering::Release);
                        entry.cvar.notify_all();
                    }
                }
            }
        }
    }

    /// Grows an ES2024 growable `SharedArrayBuffer`.
    pub fn grow(&self, id: SharedBufferId, new_byte_length: usize) -> Result<usize, AtomicsError> {
        let block = self.get_block(id)?;
        block.grow(new_byte_length)
    }

    /// Creates a validated [`SharedTypedView`] over `id`.
    pub fn view(
        &self,
        id: SharedBufferId,
        kind: AtomicElementKind,
        byte_offset: usize,
        length: Option<usize>,
    ) -> Result<SharedTypedView, AtomicsError> {
        let block = self.get_block(id)?;
        let elem_size = kind.byte_size();
        if !byte_offset.is_multiple_of(elem_size) {
            return Err(AtomicsError::RangeError(format!(
                "start offset of {} should be a multiple of {elem_size} (got {byte_offset})",
                kind.ctor_name()
            )));
        }
        let buf_len = block.byte_length();
        if byte_offset > buf_len {
            return Err(AtomicsError::RangeError(format!(
                "byteOffset ({byte_offset}) exceeds SharedArrayBuffer byteLength ({buf_len})"
            )));
        }
        match length {
            None => {
                if !block.is_growable() && !(buf_len - byte_offset).is_multiple_of(elem_size) {
                    return Err(AtomicsError::RangeError(format!(
                        "byte length of {} should be a multiple of {elem_size}",
                        kind.ctor_name()
                    )));
                }
                Ok(SharedTypedView {
                    hub: self.clone(),
                    buffer_id: id,
                    kind,
                    byte_offset,
                    fixed_length: if block.is_growable() {
                        None
                    } else {
                        Some((buf_len - byte_offset) / elem_size)
                    },
                })
            }
            Some(len) => {
                let byte_span = len
                    .checked_mul(elem_size)
                    .and_then(|s| byte_offset.checked_add(s))
                    .ok_or_else(|| AtomicsError::RangeError("TypedArray byte span overflow".into()))?;
                if byte_span > buf_len {
                    return Err(AtomicsError::RangeError(format!(
                        "TypedArray view [{byte_offset}..{byte_span}) exceeds SharedArrayBuffer length ({buf_len})"
                    )));
                }
                Ok(SharedTypedView {
                    hub: self.clone(),
                    buffer_id: id,
                    kind,
                    byte_offset,
                    fixed_length: Some(len),
                })
            }
        }
    }

    // -------------------------------------------------------------------------
    // Core ECMA-262 §25.4 Atomics operations
    // -------------------------------------------------------------------------

    /// `Atomics.isLockFree(size)` (ECMA-262 §25.4.12).
    ///
    /// Returns `true` for 1, 2, 4, and 8 bytes (all backed by lock-free hardware `AtomicU64`
    /// operations in this engine), and `false` for all other sizes.
    pub const fn is_lock_free(byte_size: usize) -> bool {
        matches!(byte_size, 1 | 2 | 4 | 8)
    }

    /// `Atomics.pause([iterationNumber])` (ES2025).
    ///
    /// Emits a bounded number of CPU spin-loop pause hints (`std::hint::spin_loop`).
    pub fn pause(iteration_hint: Option<u64>) {
        let iters = iteration_hint.unwrap_or(1).min(1024);
        for _ in 0..iters {
            std::hint::spin_loop();
        }
    }

    /// `Atomics.load(typedArray, index)` (ECMA-262 §25.4.8).
    pub fn load(
        &self,
        view: &SharedTypedView,
        index: usize,
    ) -> Result<AtomicValue, AtomicsError> {
        let (block, abs_offset) = view.resolve_element(index)?;
        let raw = block.atomic_load_raw(abs_offset, view.kind.byte_size())?;
        self.inner.total_atomic_ops.fetch_add(1, Ordering::Relaxed);
        Ok(AtomicValue::from_raw_bits(view.kind, raw))
    }

    /// `Atomics.store(typedArray, index, value)` (ECMA-262 §25.4.11).
    ///
    /// Returns the stored value (after wrapping coercion to the view's element type).
    pub fn store(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        let coerced = coerce_value_for_view(view.kind, value)?;
        let (block, abs_offset) = view.resolve_element(index)?;
        block.atomic_store_raw(abs_offset, view.kind.byte_size(), coerced.to_raw_bits())?;
        self.inner.total_atomic_ops.fetch_add(1, Ordering::Relaxed);
        Ok(coerced)
    }

    /// `Atomics.add(typedArray, index, value)` (ECMA-262 §25.4.3).
    pub fn add(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::Add)
    }

    /// `Atomics.sub(typedArray, index, value)` (ECMA-262 §25.4.12).
    pub fn sub(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::Sub)
    }

    /// `Atomics.and(typedArray, index, value)` (ECMA-262 §25.4.4).
    pub fn and(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::And)
    }

    /// `Atomics.or(typedArray, index, value)` (ECMA-262 §25.4.9).
    pub fn or(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::Or)
    }

    /// `Atomics.xor(typedArray, index, value)` (ECMA-262 §25.4.15).
    pub fn xor(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::Xor)
    }

    /// `Atomics.exchange(typedArray, index, value)` (ECMA-262 §25.4.6).
    pub fn exchange(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.rmw(view, index, value, RmwOp::Exchange)
    }

    /// `Atomics.compareExchange(typedArray, index, expectedValue, replacementValue)` (ECMA-262 §25.4.5).
    pub fn compare_exchange(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: AtomicValue,
        replacement: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        let exp = coerce_value_for_view(view.kind, expected)?;
        let rep = coerce_value_for_view(view.kind, replacement)?;
        let (block, abs_offset) = view.resolve_element(index)?;
        let prev = block.atomic_compare_exchange_raw(
            abs_offset,
            view.kind.byte_size(),
            exp.to_raw_bits(),
            rep.to_raw_bits(),
        )?;
        self.inner.total_atomic_ops.fetch_add(1, Ordering::Relaxed);
        Ok(AtomicValue::from_raw_bits(view.kind, prev))
    }

    fn rmw(
        &self,
        view: &SharedTypedView,
        index: usize,
        value: AtomicValue,
        op: RmwOp,
    ) -> Result<AtomicValue, AtomicsError> {
        let coerced = coerce_value_for_view(view.kind, value)?;
        let (block, abs_offset) = view.resolve_element(index)?;
        let prev = block.atomic_rmw_raw(
            abs_offset,
            view.kind.byte_size(),
            coerced.to_raw_bits(),
            op,
        )?;
        self.inner.total_atomic_ops.fetch_add(1, Ordering::Relaxed);
        Ok(AtomicValue::from_raw_bits(view.kind, prev))
    }

    /// `Atomics.wait(typedArray, index, value[, timeout])` for `Int32Array` (ECMA-262 §25.4.13).
    pub fn wait_i32(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: i32,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        if view.kind != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.wait_i32 requires Int32Array (got {})",
                view.kind.ctor_name()
            )));
        }
        self.wait_internal(view, index, (expected as u32) as u64, timeout, can_block)
    }

    /// `Atomics.wait(typedArray, index, value[, timeout])` for `BigInt64Array` (ECMA-262 §25.4.13).
    pub fn wait_i64(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: i64,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        if view.kind != AtomicElementKind::BigInt64 {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.wait_i64 requires BigInt64Array (got {})",
                view.kind.ctor_name()
            )));
        }
        self.wait_internal(view, index, expected as u64, timeout, can_block)
    }

    /// Generic `Atomics.wait` accepting `AtomicValue::I32` or `AtomicValue::I64`.
    pub fn wait(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: AtomicValue,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        if !view.kind.is_waitable() {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.wait requires Int32Array or BigInt64Array (got {})",
                view.kind.ctor_name()
            )));
        }
        let coerced = coerce_value_for_view(view.kind, expected)?;
        self.wait_internal(view, index, coerced.to_raw_bits(), timeout, can_block)
    }

    fn wait_internal(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected_bits: u64,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        if !can_block {
            return Err(AtomicsError::NotAllowedError(
                "Atomics.wait cannot be called in an agent that cannot block (e.g. Window main thread)"
                    .into(),
            ));
        }
        let (block, abs_offset) = view.resolve_element(index)?;
        let size = view.kind.byte_size();
        let location = WaitLocation { buffer_id: view.buffer_id, byte_offset: abs_offset };
        self.inner.total_waits.fetch_add(1, Ordering::Relaxed);

        let entry = {
            // Enter critical section for this waiter location (ECMA-262 §25.4.13 steps 12-18).
            let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
            let observed = block.atomic_load_raw(abs_offset, size)?;
            if observed != expected_bits {
                return Ok(WaitResult::NotEqual);
            }
            if let Some(dur) = timeout
                && dur.is_zero()
            {
                self.inner.total_timeouts.fetch_add(1, Ordering::Relaxed);
                return Ok(WaitResult::TimedOut);
            }
            let waiter_id = self.inner.next_waiter_id.fetch_add(1, Ordering::Relaxed);
            let deadline = timeout.map(|d| Instant::now() + d);
            let entry = Arc::new(WaiterEntry::new(waiter_id, false, deadline));
            table.entry(location).or_default().push_back(Arc::clone(&entry));
            entry
        };

        // Block on this waiter's Condvar until notified, cancelled, or timed out.
        let mut st = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = loop {
            match *st {
                WaiterState::Notified => break WaitResult::Ok,
                WaiterState::TimedOut | WaiterState::Cancelled => break WaitResult::TimedOut,
                WaiterState::Waiting => match entry.deadline {
                    None => {
                        st = entry.cvar.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            *st = WaiterState::TimedOut;
                            entry.settled.store(true, Ordering::Release);
                            break WaitResult::TimedOut;
                        }
                        let (next_st, wait_res) = entry
                            .cvar
                            .wait_timeout(st, rem)
                            .unwrap_or_else(|e| e.into_inner());
                        st = next_st;
                        if wait_res.timed_out() && *st == WaiterState::Waiting {
                            *st = WaiterState::TimedOut;
                            entry.settled.store(true, Ordering::Release);
                            break WaitResult::TimedOut;
                        }
                    }
                },
            }
        };
        drop(st);

        if outcome == WaitResult::TimedOut {
            self.inner.total_timeouts.fetch_add(1, Ordering::Relaxed);
            let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(queue) = table.get_mut(&location) {
                queue.retain(|w| w.id != entry.id);
                if queue.is_empty() {
                    table.remove(&location);
                }
            }
        }

        Ok(outcome)
    }

    /// `Atomics.waitAsync(typedArray, index, value[, timeout])` for `Int32Array` (ECMA-262 §25.4.14).
    pub fn wait_async_i32(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: i32,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        if view.kind != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.wait_async_i32 requires Int32Array (got {})",
                view.kind.ctor_name()
            )));
        }
        self.wait_async_internal(view, index, (expected as u32) as u64, timeout)
    }

    /// `Atomics.waitAsync(typedArray, index, value[, timeout])` for `BigInt64Array` (ECMA-262 §25.4.14).
    pub fn wait_async_i64(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: i64,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        if view.kind != AtomicElementKind::BigInt64 {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.wait_async_i64 requires BigInt64Array (got {})",
                view.kind.ctor_name()
            )));
        }
        self.wait_async_internal(view, index, expected as u64, timeout)
    }

    /// Generic `Atomics.waitAsync` accepting `AtomicValue::I32` or `AtomicValue::I64`.
    pub fn wait_async(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected: AtomicValue,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        if !view.kind.is_waitable() {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.waitAsync requires Int32Array or BigInt64Array (got {})",
                view.kind.ctor_name()
            )));
        }
        let coerced = coerce_value_for_view(view.kind, expected)?;
        self.wait_async_internal(view, index, coerced.to_raw_bits(), timeout)
    }

    fn wait_async_internal(
        &self,
        view: &SharedTypedView,
        index: usize,
        expected_bits: u64,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        let (block, abs_offset) = view.resolve_element(index)?;
        let size = view.kind.byte_size();
        let location = WaitLocation { buffer_id: view.buffer_id, byte_offset: abs_offset };
        self.inner.total_async_waits.fetch_add(1, Ordering::Relaxed);

        let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        let observed = block.atomic_load_raw(abs_offset, size)?;
        if observed != expected_bits {
            return Ok(WaitAsyncResult::Immediate(WaitResult::NotEqual));
        }
        if let Some(dur) = timeout
            && dur.is_zero()
        {
            self.inner.total_timeouts.fetch_add(1, Ordering::Relaxed);
            return Ok(WaitAsyncResult::Immediate(WaitResult::TimedOut));
        }
        let waiter_id = self.inner.next_waiter_id.fetch_add(1, Ordering::Relaxed);
        let deadline = timeout.map(|d| Instant::now() + d);
        let entry = Arc::new(WaiterEntry::new(waiter_id, true, deadline));
        table.entry(location).or_default().push_back(Arc::clone(&entry));
        drop(table);

        Ok(WaitAsyncResult::Pending(AsyncWaitHandle {
            location,
            entry,
            hub_inner: Arc::clone(&self.inner),
        }))
    }

    /// `Atomics.notify(typedArray, index[, count])` (ECMA-262 §25.4.9).
    ///
    /// Wakes up to `count` (or all waiters when `count` is `None`) waiting on `(buffer, byte_offset)`
    /// in strict FIFO order. Returns the number of agents actually woken.
    pub fn notify(
        &self,
        view: &SharedTypedView,
        index: usize,
        count: Option<u32>,
    ) -> Result<u32, AtomicsError> {
        if !view.kind.is_waitable() {
            return Err(AtomicsError::TypeError(format!(
                "Atomics.notify requires Int32Array or BigInt64Array (got {})",
                view.kind.ctor_name()
            )));
        }
        let (_block, abs_offset) = view.resolve_element(index)?;
        let location = WaitLocation { buffer_id: view.buffer_id, byte_offset: abs_offset };
        self.inner.total_notifies.fetch_add(1, Ordering::Relaxed);

        let max_to_wake = count.unwrap_or(u32::MAX);
        if max_to_wake == 0 {
            return Ok(0);
        }

        let mut woken = 0u32;
        let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(queue) = table.get_mut(&location) {
            while woken < max_to_wake {
                let Some(entry) = queue.pop_front() else {
                    break;
                };
                if entry.try_notify() {
                    woken += 1;
                }
            }
            if queue.is_empty() {
                table.remove(&location);
            }
        }
        self.inner.total_woken.fetch_add(u64::from(woken), Ordering::Relaxed);
        Ok(woken)
    }

    /// Scans the waiter table and settles/removes any expired `waitAsync` entries.
    ///
    /// Returns the number of expired async waiters reaped.
    pub fn reap_expired_async_waiters(&self) -> usize {
        let mut reaped = 0usize;
        let mut table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        table.retain(|_, queue| {
            queue.retain(|entry| {
                if entry.is_async && entry.check_timeout() != WaiterState::Waiting {
                    reaped += 1;
                    false
                } else {
                    true
                }
            });
            !queue.is_empty()
        });
        if reaped > 0 {
            self.inner.total_timeouts.fetch_add(reaped as u64, Ordering::Relaxed);
        }
        reaped
    }

    /// Returns the number of currently queued waiters at `(view, index)`.
    pub fn waiter_count(&self, view: &SharedTypedView, index: usize) -> Result<usize, AtomicsError> {
        let (_block, abs_offset) = view.resolve_element(index)?;
        let location = WaitLocation { buffer_id: view.buffer_id, byte_offset: abs_offset };
        let table = self.inner.waiters.lock().unwrap_or_else(|e| e.into_inner());
        Ok(table.get(&location).map_or(0, VecDeque::len))
    }

    /// Returns a point-in-time telemetry snapshot.
    pub fn stats(&self) -> SharedMemoryStats {
        let active_buffers = self.inner.buffers.read().unwrap_or_else(|e| e.into_inner()).len();
        SharedMemoryStats {
            active_buffers,
            allocated_bytes: self.inner.allocated_bytes.load(Ordering::Acquire),
            peak_allocated_bytes: self.inner.peak_allocated_bytes.load(Ordering::Acquire),
            total_buffers_created: self.inner.total_buffers_created.load(Ordering::Relaxed),
            total_atomic_ops: self.inner.total_atomic_ops.load(Ordering::Relaxed),
            total_waits: self.inner.total_waits.load(Ordering::Relaxed),
            total_async_waits: self.inner.total_async_waits.load(Ordering::Relaxed),
            total_notifies: self.inner.total_notifies.load(Ordering::Relaxed),
            total_woken: self.inner.total_woken.load(Ordering::Relaxed),
            total_timeouts: self.inner.total_timeouts.load(Ordering::Relaxed),
        }
    }
}

/// Validates and coerces an [`AtomicValue`] to match `target_kind`.
///
/// BigInt views (`BigInt64`, `BigUint64`) require BigInt values (`I64`, `U64`), and
/// Number views require non-BigInt values, matching ECMA-262 `ValidateIntegerTypedArray`
/// and `ToBigInt64` / `ToInt32` rules.
fn coerce_value_for_view(
    target_kind: AtomicElementKind,
    val: AtomicValue,
) -> Result<AtomicValue, AtomicsError> {
    if target_kind.is_bigint() != val.kind().is_bigint() {
        return Err(AtomicsError::TypeError(format!(
            "cannot mix BigInt and Number values for {} (got {:?})",
            target_kind.ctor_name(),
            val.kind()
        )));
    }
    if target_kind == val.kind() {
        return Ok(val);
    }
    let wide: i128 = match val {
        AtomicValue::I8(v) => i128::from(v),
        AtomicValue::U8(v) => i128::from(v),
        AtomicValue::I16(v) => i128::from(v),
        AtomicValue::U16(v) => i128::from(v),
        AtomicValue::I32(v) => i128::from(v),
        AtomicValue::U32(v) => i128::from(v),
        AtomicValue::I64(v) => i128::from(v),
        AtomicValue::U64(v) => i128::from(v),
    };
    Ok(AtomicValue::from_i128_wrapping(target_kind, wide))
}

/// TypedArray view over a `SharedArrayBuffer` in a [`SharedMemoryHub`].
///
/// Supports both fixed-length views and ES2024 length-tracking views over growable
/// `SharedArrayBuffer`s (`fixed_length == None`).
#[derive(Clone)]
pub struct SharedTypedView {
    hub: SharedMemoryHub,
    buffer_id: SharedBufferId,
    kind: AtomicElementKind,
    byte_offset: usize,
    fixed_length: Option<usize>,
}

impl fmt::Debug for SharedTypedView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedTypedView")
            .field("buffer_id", &self.buffer_id)
            .field("kind", &self.kind)
            .field("byte_offset", &self.byte_offset)
            .field("fixed_length", &self.fixed_length)
            .finish()
    }
}

impl SharedTypedView {
    /// Returns the underlying [`SharedBufferId`].
    pub fn buffer_id(&self) -> SharedBufferId {
        self.buffer_id
    }

    /// Returns the TypedArray element kind.
    pub fn kind(&self) -> AtomicElementKind {
        self.kind
    }

    /// Returns the byte offset into the backing `SharedArrayBuffer`.
    pub fn byte_offset(&self) -> usize {
        self.byte_offset
    }

    /// Returns `true` if this is a length-tracking view over a growable `SharedArrayBuffer`.
    pub fn is_length_tracking(&self) -> bool {
        self.fixed_length.is_none()
    }

    /// Returns the current element count of this view.
    pub fn len(&self) -> Result<usize, AtomicsError> {
        match self.fixed_length {
            Some(n) => Ok(n),
            None => {
                let block = self.hub.get_block(self.buffer_id)?;
                let buf_len = block.byte_length();
                if buf_len < self.byte_offset {
                    Ok(0)
                } else {
                    Ok((buf_len - self.byte_offset) / self.kind.byte_size())
                }
            }
        }
    }

    /// Returns `true` if the view currently has zero elements.
    pub fn is_empty(&self) -> Result<bool, AtomicsError> {
        Ok(self.len()? == 0)
    }

    /// Returns the current byte length of this view.
    pub fn byte_length(&self) -> Result<usize, AtomicsError> {
        Ok(self.len()? * self.kind.byte_size())
    }

    /// Resolves `index` to `(Arc<SharedMemoryBlock>, absolute_byte_offset)` with full bounds checks.
    fn resolve_element(&self, index: usize) -> Result<(Arc<SharedMemoryBlock>, usize), AtomicsError> {
        let block = self.hub.get_block(self.buffer_id)?;
        let elem_size = self.kind.byte_size();
        let current_len = match self.fixed_length {
            Some(n) => n,
            None => {
                let bl = block.byte_length();
                if bl < self.byte_offset { 0 } else { (bl - self.byte_offset) / elem_size }
            }
        };
        if index >= current_len {
            return Err(AtomicsError::RangeError(format!(
                "index {index} out of bounds for {} of length {current_len}",
                self.kind.ctor_name()
            )));
        }
        let abs_offset = self
            .byte_offset
            .checked_add(index * elem_size)
            .ok_or_else(|| AtomicsError::RangeError("element byte offset overflow".into()))?;
        Ok((block, abs_offset))
    }

    /// `Atomics.load(self, index)`.
    pub fn load(&self, index: usize) -> Result<AtomicValue, AtomicsError> {
        self.hub.load(self, index)
    }

    /// `Atomics.store(self, index, value)`.
    pub fn store(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.store(self, index, value)
    }

    /// `Atomics.add(self, index, value)`.
    pub fn add(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.add(self, index, value)
    }

    /// `Atomics.sub(self, index, value)`.
    pub fn sub(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.sub(self, index, value)
    }

    /// `Atomics.and(self, index, value)`.
    pub fn and(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.and(self, index, value)
    }

    /// `Atomics.or(self, index, value)`.
    pub fn or(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.or(self, index, value)
    }

    /// `Atomics.xor(self, index, value)`.
    pub fn xor(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.xor(self, index, value)
    }

    /// `Atomics.exchange(self, index, value)`.
    pub fn exchange(&self, index: usize, value: AtomicValue) -> Result<AtomicValue, AtomicsError> {
        self.hub.exchange(self, index, value)
    }

    /// `Atomics.compareExchange(self, index, expected, replacement)`.
    pub fn compare_exchange(
        &self,
        index: usize,
        expected: AtomicValue,
        replacement: AtomicValue,
    ) -> Result<AtomicValue, AtomicsError> {
        self.hub.compare_exchange(self, index, expected, replacement)
    }

    /// `Atomics.wait` on `Int32Array`.
    pub fn wait_i32(
        &self,
        index: usize,
        expected: i32,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        self.hub.wait_i32(self, index, expected, timeout, can_block)
    }

    /// `Atomics.wait` on `BigInt64Array`.
    pub fn wait_i64(
        &self,
        index: usize,
        expected: i64,
        timeout: Option<Duration>,
        can_block: bool,
    ) -> Result<WaitResult, AtomicsError> {
        self.hub.wait_i64(self, index, expected, timeout, can_block)
    }

    /// `Atomics.waitAsync` on `Int32Array`.
    pub fn wait_async_i32(
        &self,
        index: usize,
        expected: i32,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        self.hub.wait_async_i32(self, index, expected, timeout)
    }

    /// `Atomics.waitAsync` on `BigInt64Array`.
    pub fn wait_async_i64(
        &self,
        index: usize,
        expected: i64,
        timeout: Option<Duration>,
    ) -> Result<WaitAsyncResult, AtomicsError> {
        self.hub.wait_async_i64(self, index, expected, timeout)
    }

    /// `Atomics.notify(self, index, count)`.
    pub fn notify(&self, index: usize, count: Option<u32>) -> Result<u32, AtomicsError> {
        self.hub.notify(self, index, count)
    }

    /// Typed convenience load for `Int32Array`.
    pub fn load_i32(&self, index: usize) -> Result<i32, AtomicsError> {
        match self.load(index)? {
            AtomicValue::I32(v) => Ok(v),
            other => Err(AtomicsError::TypeError(format!(
                "expected Int32Array value, got {:?}",
                other.kind()
            ))),
        }
    }

    /// Typed convenience store for `Int32Array`.
    pub fn store_i32(&self, index: usize, v: i32) -> Result<i32, AtomicsError> {
        match self.store(index, AtomicValue::I32(v))? {
            AtomicValue::I32(res) => Ok(res),
            other => Err(AtomicsError::TypeError(format!(
                "expected Int32Array value, got {:?}",
                other.kind()
            ))),
        }
    }

    /// Typed convenience load for `BigInt64Array`.
    pub fn load_i64(&self, index: usize) -> Result<i64, AtomicsError> {
        match self.load(index)? {
            AtomicValue::I64(v) => Ok(v),
            other => Err(AtomicsError::TypeError(format!(
                "expected BigInt64Array value, got {:?}",
                other.kind()
            ))),
        }
    }

    /// Typed convenience store for `BigInt64Array`.
    pub fn store_i64(&self, index: usize, v: i64) -> Result<i64, AtomicsError> {
        match self.store(index, AtomicValue::I64(v))? {
            AtomicValue::I64(res) => Ok(res),
            other => Err(AtomicsError::TypeError(format!(
                "expected BigInt64Array value, got {:?}",
                other.kind()
            ))),
        }
    }
}

// =============================================================================
// High-Level Futex Synchronization Primitives Built on SharedArrayBuffer + Atomics
// =============================================================================

/// 3-state futex mutex (`0 = unlocked`, `1 = locked uncontended`, `2 = locked contended`)
/// backed by a single `Int32` slot in a `SharedArrayBuffer` (Ulrich Drepper's futex mutex).
#[derive(Clone, Debug)]
pub struct SharedMutex {
    view: SharedTypedView,
    index: usize,
}

impl SharedMutex {
    const UNLOCKED: i32 = 0;
    const LOCKED_UNCONTENDED: i32 = 1;
    const LOCKED_CONTENDED: i32 = 2;

    /// Wraps `view[index]` (must be an `Int32Array` view) as a [`SharedMutex`].
    pub fn new(view: SharedTypedView, index: usize) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedMutex requires an Int32Array view".into()));
        }
        let _ = view.load_i32(index)?;
        Ok(Self { view, index })
    }

    /// Attempts to acquire the mutex without blocking. Returns `true` if acquired.
    pub fn try_lock(&self) -> Result<bool, AtomicsError> {
        let prev = self.view.compare_exchange(
            self.index,
            AtomicValue::I32(Self::UNLOCKED),
            AtomicValue::I32(Self::LOCKED_UNCONTENDED),
        )?;
        Ok(prev == AtomicValue::I32(Self::UNLOCKED))
    }

    /// Acquires the mutex, blocking via `Atomics.wait` if contended.
    pub fn lock(&self) -> Result<(), AtomicsError> {
        let mut c = self.view.compare_exchange(
            self.index,
            AtomicValue::I32(Self::UNLOCKED),
            AtomicValue::I32(Self::LOCKED_UNCONTENDED),
        )?;
        if c == AtomicValue::I32(Self::UNLOCKED) {
            return Ok(());
        }
        loop {
            if c == AtomicValue::I32(Self::LOCKED_CONTENDED)
                || self.view.compare_exchange(
                    self.index,
                    AtomicValue::I32(Self::LOCKED_UNCONTENDED),
                    AtomicValue::I32(Self::LOCKED_CONTENDED),
                )? != AtomicValue::I32(Self::UNLOCKED)
            {
                let _ = self.view.wait_i32(self.index, Self::LOCKED_CONTENDED, None, true)?;
            }
            c = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(Self::UNLOCKED),
                AtomicValue::I32(Self::LOCKED_CONTENDED),
            )?;
            if c == AtomicValue::I32(Self::UNLOCKED) {
                return Ok(());
            }
        }
    }

    /// Acquires the mutex with a maximum timeout. Returns `Ok(true)` if acquired, `Ok(false)` on timeout.
    pub fn lock_timeout(&self, timeout: Duration) -> Result<bool, AtomicsError> {
        if self.try_lock()? {
            return Ok(true);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Ok(false);
            }
            let _ = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(Self::LOCKED_UNCONTENDED),
                AtomicValue::I32(Self::LOCKED_CONTENDED),
            )?;
            let _ = self.view.wait_i32(self.index, Self::LOCKED_CONTENDED, Some(rem), true)?;
            let prev = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(Self::UNLOCKED),
                AtomicValue::I32(Self::LOCKED_CONTENDED),
            )?;
            if prev == AtomicValue::I32(Self::UNLOCKED) {
                return Ok(true);
            }
        }
    }

    /// Releases the mutex, waking one waiter via `Atomics.notify` if contended.
    pub fn unlock(&self) -> Result<(), AtomicsError> {
        let prev = self.view.sub(self.index, AtomicValue::I32(1))?;
        if prev != AtomicValue::I32(Self::LOCKED_UNCONTENDED) {
            self.view.store_i32(self.index, Self::UNLOCKED)?;
            let _ = self.view.notify(self.index, Some(1))?;
        }
        Ok(())
    }
}

/// Reusable N-thread generation barrier backed by two consecutive `Int32` slots
/// (`[arrived_count, generation]`) in a `SharedArrayBuffer`.
#[derive(Clone, Debug)]
pub struct SharedBarrier {
    view: SharedTypedView,
    base_index: usize,
    participants: i32,
}

impl SharedBarrier {
    /// Creates a reusable barrier for `participants` threads at `view[base_index..base_index + 2]`.
    pub fn new(
        view: SharedTypedView,
        base_index: usize,
        participants: u32,
    ) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedBarrier requires an Int32Array view".into()));
        }
        if participants == 0 || participants > i32::MAX as u32 {
            return Err(AtomicsError::RangeError(
                "SharedBarrier participants must be in 1..=i32::MAX".into(),
            ));
        }
        let _ = view.load_i32(base_index)?;
        let _ = view.load_i32(base_index + 1)?;
        Ok(Self { view, base_index, participants: participants as i32 })
    }

    /// Blocks until all `participants` threads reach the barrier.
    ///
    /// Returns `Ok(true)` for the single leader thread that tripped the barrier on this round,
    /// and `Ok(false)` for all other threads.
    pub fn wait(&self) -> Result<bool, AtomicsError> {
        let gen_idx = self.base_index + 1;
        let my_gen = self.view.load_i32(gen_idx)?;
        let prev = match self.view.add(self.base_index, AtomicValue::I32(1))? {
            AtomicValue::I32(v) => v,
            _ => unreachable!(),
        };
        if prev + 1 == self.participants {
            self.view.store_i32(self.base_index, 0)?;
            let _ = self.view.add(gen_idx, AtomicValue::I32(1))?;
            let _ = self.view.notify(gen_idx, None)?;
            Ok(true)
        } else {
            loop {
                let cur_gen = self.view.load_i32(gen_idx)?;
                if cur_gen != my_gen {
                    return Ok(false);
                }
                let _ = self.view.wait_i32(gen_idx, my_gen, None, true)?;
            }
        }
    }
}

/// Bounded cross-thread message/byte ring buffer backed by a single `SharedArrayBuffer`.
///
/// Layout inside the `SharedArrayBuffer`:
/// - `i32[0]` (`byte 0..4`): `head` (consumer read cursor, monotonically increasing `u32` mod capacity)
/// - `i32[1]` (`byte 4..8`): `tail` (producer write cursor, monotonically increasing `u32` mod capacity)
/// - `i32[2]` (`byte 8..12`): `closed` flag (`0` = open, `1` = closed)
/// - `i32[3]` (`byte 12..16`): `capacity` (payload capacity in bytes)
/// - `u8[16..16 + capacity]`: ring payload bytes
#[derive(Clone, Debug)]
pub struct SharedRingBuffer {
    hub: SharedMemoryHub,
    buffer_id: SharedBufferId,
    ctrl: SharedTypedView,
    capacity: usize,
}

impl SharedRingBuffer {
    const HEADER_BYTES: usize = 16;
    const IDX_HEAD: usize = 0;
    const IDX_TAIL: usize = 1;
    const IDX_CLOSED: usize = 2;
    const IDX_CAPACITY: usize = 3;

    /// Allocates a new `SharedRingBuffer` with `capacity` payload bytes.
    pub fn create(
        hub: &SharedMemoryHub,
        origin: impl Into<String>,
        capacity: usize,
    ) -> Result<Self, AtomicsError> {
        if capacity == 0 || capacity > (i32::MAX as usize) / 2 {
            return Err(AtomicsError::RangeError(format!(
                "SharedRingBuffer capacity must be in 1..={}",
                (i32::MAX as usize) / 2
            )));
        }
        let total = Self::HEADER_BYTES
            .checked_add(capacity)
            .ok_or_else(|| AtomicsError::RangeError("ring buffer size overflow".into()))?;
        let buffer_id = hub.create_buffer(origin, total)?;
        let ctrl = hub.view(buffer_id, AtomicElementKind::Int32, 0, Some(4))?;
        ctrl.store_i32(Self::IDX_HEAD, 0)?;
        ctrl.store_i32(Self::IDX_TAIL, 0)?;
        ctrl.store_i32(Self::IDX_CLOSED, 0)?;
        ctrl.store_i32(Self::IDX_CAPACITY, capacity as i32)?;
        Ok(Self { hub: hub.clone(), buffer_id, ctrl, capacity })
    }

    /// Attaches a worker/consumer thread to an existing `SharedRingBuffer` by its [`SharedBufferId`].
    pub fn attach(hub: &SharedMemoryHub, buffer_id: SharedBufferId) -> Result<Self, AtomicsError> {
        let ctrl = hub.view(buffer_id, AtomicElementKind::Int32, 0, Some(4))?;
        let cap = ctrl.load_i32(Self::IDX_CAPACITY)?;
        if cap <= 0 {
            return Err(AtomicsError::RangeError("invalid SharedRingBuffer capacity header".into()));
        }
        Ok(Self { hub: hub.clone(), buffer_id, ctrl, capacity: cap as usize })
    }

    /// Returns the backing [`SharedBufferId`].
    pub fn buffer_id(&self) -> SharedBufferId {
        self.buffer_id
    }

    /// Returns the payload capacity in bytes.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Closes the ring buffer and wakes all blocked producers and consumers.
    pub fn close(&self) -> Result<(), AtomicsError> {
        self.ctrl.store_i32(Self::IDX_CLOSED, 1)?;
        let _ = self.ctrl.notify(Self::IDX_HEAD, None)?;
        let _ = self.ctrl.notify(Self::IDX_TAIL, None)?;
        Ok(())
    }

    /// Returns `true` if the ring buffer has been closed.
    pub fn is_closed(&self) -> Result<bool, AtomicsError> {
        Ok(self.ctrl.load_i32(Self::IDX_CLOSED)? != 0)
    }

    /// Returns the number of readable bytes currently buffered.
    pub fn available_read(&self) -> Result<usize, AtomicsError> {
        let head = self.ctrl.load_i32(Self::IDX_HEAD)? as u32;
        let tail = self.ctrl.load_i32(Self::IDX_TAIL)? as u32;
        Ok(tail.wrapping_sub(head) as usize)
    }

    /// Writes `data` into the ring buffer, blocking via `Atomics.wait` if full.
    ///
    /// Returns the number of bytes written (may be less than `data.len()` if closed while waiting).
    pub fn write_blocking(
        &self,
        data: &[u8],
        timeout: Option<Duration>,
    ) -> Result<usize, AtomicsError> {
        let block = self.hub.get_block(self.buffer_id)?;
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut written = 0usize;

        while written < data.len() {
            if self.is_closed()? {
                break;
            }
            let head_raw = self.ctrl.load_i32(Self::IDX_HEAD)?;
            let tail_raw = self.ctrl.load_i32(Self::IDX_TAIL)?;
            let used = (tail_raw as u32).wrapping_sub(head_raw as u32) as usize;
            let free = self.capacity.saturating_sub(used);
            if free == 0 {
                let wait_dur = match deadline {
                    None => None,
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        Some(rem)
                    }
                };
                let _ = self.ctrl.wait_i32(Self::IDX_HEAD, head_raw, wait_dur, true)?;
                continue;
            }
            let chunk = free.min(data.len() - written);
            let start = (tail_raw as u32 as usize) % self.capacity;
            let first = chunk.min(self.capacity - start);
            block.write_bytes(Self::HEADER_BYTES + start, &data[written..written + first])?;
            if first < chunk {
                block.write_bytes(Self::HEADER_BYTES, &data[written + first..written + chunk])?;
            }
            let new_tail = (tail_raw as u32).wrapping_add(chunk as u32) as i32;
            self.ctrl.store_i32(Self::IDX_TAIL, new_tail)?;
            let _ = self.ctrl.notify(Self::IDX_TAIL, Some(1))?;
            written += chunk;
        }
        Ok(written)
    }

    /// Reads up to `out.len()` bytes from the ring buffer, blocking via `Atomics.wait` until
    /// at least 1 byte is available, the ring is closed, or `timeout` elapses.
    pub fn read_blocking(
        &self,
        out: &mut [u8],
        timeout: Option<Duration>,
    ) -> Result<usize, AtomicsError> {
        if out.is_empty() {
            return Ok(0);
        }
        let block = self.hub.get_block(self.buffer_id)?;
        let deadline = timeout.map(|d| Instant::now() + d);

        loop {
            let head_raw = self.ctrl.load_i32(Self::IDX_HEAD)?;
            let tail_raw = self.ctrl.load_i32(Self::IDX_TAIL)?;
            let avail = (tail_raw as u32).wrapping_sub(head_raw as u32) as usize;
            if avail == 0 {
                if self.is_closed()? {
                    return Ok(0);
                }
                let wait_dur = match deadline {
                    None => None,
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return Ok(0);
                        }
                        Some(rem)
                    }
                };
                let _ = self.ctrl.wait_i32(Self::IDX_TAIL, tail_raw, wait_dur, true)?;
                continue;
            }
            let take = avail.min(out.len());
            let start = (head_raw as u32 as usize) % self.capacity;
            let first = take.min(self.capacity - start);
            let p1 = block.read_bytes(Self::HEADER_BYTES + start, first)?;
            out[..first].copy_from_slice(&p1);
            if first < take {
                let p2 = block.read_bytes(Self::HEADER_BYTES, take - first)?;
                out[first..take].copy_from_slice(&p2);
            }
            let new_head = (head_raw as u32).wrapping_add(take as u32) as i32;
            self.ctrl.store_i32(Self::IDX_HEAD, new_head)?;
            let _ = self.ctrl.notify(Self::IDX_HEAD, Some(1))?;
            return Ok(take);
        }
    }
}

/// Multi-producer / multi-consumer bounded `i32` channel built purely on `SharedArrayBuffer`
/// + `Atomics` (`SharedMutex` + `Atomics.wait`/`Atomics.notify`).
#[derive(Clone, Debug)]
pub struct SharedI32Queue {
    view: SharedTypedView,
    mutex: SharedMutex,
    capacity: usize,
}

impl SharedI32Queue {
    // Header slots in Int32Array:
    // [0] = mutex futex word
    // [1] = head index
    // [2] = count (number of elements currently in queue)
    // [3] = not_empty signal counter (incremented on push)
    // [4] = not_full signal counter (incremented on pop)
    // [5] = closed flag
    // [6] = capacity
    // [7..7+capacity] = ring slots
    const HEADER_SLOTS: usize = 7;
    const IDX_MUTEX: usize = 0;
    const IDX_HEAD: usize = 1;
    const IDX_COUNT: usize = 2;
    const IDX_NOT_EMPTY_SEQ: usize = 3;
    const IDX_NOT_FULL_SEQ: usize = 4;
    const IDX_CLOSED: usize = 5;
    const IDX_CAPACITY: usize = 6;

    /// Creates a new bounded `i32` queue in `hub` with capacity `capacity` elements.
    pub fn create(
        hub: &SharedMemoryHub,
        origin: impl Into<String>,
        capacity: usize,
    ) -> Result<Self, AtomicsError> {
        if capacity == 0 || capacity > 1_000_000 {
            return Err(AtomicsError::RangeError(
                "SharedI32Queue capacity must be in 1..=1_000_000".into(),
            ));
        }
        let total_bytes = (Self::HEADER_SLOTS + capacity) * 4;
        let id = hub.create_buffer(origin, total_bytes)?;
        let view = hub.view(id, AtomicElementKind::Int32, 0, Some(Self::HEADER_SLOTS + capacity))?;
        view.store_i32(Self::IDX_CAPACITY, capacity as i32)?;
        let mutex = SharedMutex::new(view.clone(), Self::IDX_MUTEX)?;
        Ok(Self { view, mutex, capacity })
    }

    /// Attaches to an existing `SharedI32Queue` by its backing [`SharedBufferId`].
    pub fn attach(hub: &SharedMemoryHub, id: SharedBufferId) -> Result<Self, AtomicsError> {
        let hdr = hub.view(id, AtomicElementKind::Int32, 0, Some(Self::HEADER_SLOTS))?;
        let cap = hdr.load_i32(Self::IDX_CAPACITY)?;
        if cap <= 0 {
            return Err(AtomicsError::RangeError("invalid SharedI32Queue capacity".into()));
        }
        let view =
            hub.view(id, AtomicElementKind::Int32, 0, Some(Self::HEADER_SLOTS + cap as usize))?;
        let mutex = SharedMutex::new(view.clone(), Self::IDX_MUTEX)?;
        Ok(Self { view, mutex, capacity: cap as usize })
    }

    /// Returns the backing [`SharedBufferId`].
    pub fn buffer_id(&self) -> SharedBufferId {
        self.view.buffer_id()
    }

    /// Pushes `item` into the queue, blocking if full. Returns `Ok(false)` if closed.
    pub fn push(&self, item: i32) -> Result<bool, AtomicsError> {
        loop {
            self.mutex.lock()?;
            if self.view.load_i32(Self::IDX_CLOSED)? != 0 {
                self.mutex.unlock()?;
                return Ok(false);
            }
            let count = self.view.load_i32(Self::IDX_COUNT)? as usize;
            if count < self.capacity {
                let head = self.view.load_i32(Self::IDX_HEAD)? as usize;
                let tail = (head + count) % self.capacity;
                self.view.store_i32(Self::HEADER_SLOTS + tail, item)?;
                self.view.store_i32(Self::IDX_COUNT, (count + 1) as i32)?;
                let _ = self.view.add(Self::IDX_NOT_EMPTY_SEQ, AtomicValue::I32(1))?;
                self.mutex.unlock()?;
                let _ = self.view.notify(Self::IDX_NOT_EMPTY_SEQ, Some(1))?;
                return Ok(true);
            }
            let seq = self.view.load_i32(Self::IDX_NOT_FULL_SEQ)?;
            self.mutex.unlock()?;
            let _ = self.view.wait_i32(Self::IDX_NOT_FULL_SEQ, seq, None, true)?;
        }
    }

    /// Pops an item from the queue, blocking if empty. Returns `Ok(None)` when closed & empty.
    pub fn pop(&self) -> Result<Option<i32>, AtomicsError> {
        loop {
            self.mutex.lock()?;
            let count = self.view.load_i32(Self::IDX_COUNT)? as usize;
            if count > 0 {
                let head = self.view.load_i32(Self::IDX_HEAD)? as usize;
                let item = self.view.load_i32(Self::HEADER_SLOTS + head)?;
                let next_head = (head + 1) % self.capacity;
                self.view.store_i32(Self::IDX_HEAD, next_head as i32)?;
                self.view.store_i32(Self::IDX_COUNT, (count - 1) as i32)?;
                let _ = self.view.add(Self::IDX_NOT_FULL_SEQ, AtomicValue::I32(1))?;
                self.mutex.unlock()?;
                let _ = self.view.notify(Self::IDX_NOT_FULL_SEQ, Some(1))?;
                return Ok(Some(item));
            }
            if self.view.load_i32(Self::IDX_CLOSED)? != 0 {
                self.mutex.unlock()?;
                return Ok(None);
            }
            let seq = self.view.load_i32(Self::IDX_NOT_EMPTY_SEQ)?;
            self.mutex.unlock()?;
            let _ = self.view.wait_i32(Self::IDX_NOT_EMPTY_SEQ, seq, None, true)?;
        }
    }

    /// Closes the queue and wakes all waiting producers and consumers.
    pub fn close(&self) -> Result<(), AtomicsError> {
        self.mutex.lock()?;
        self.view.store_i32(Self::IDX_CLOSED, 1)?;
        let _ = self.view.add(Self::IDX_NOT_EMPTY_SEQ, AtomicValue::I32(1))?;
        let _ = self.view.add(Self::IDX_NOT_FULL_SEQ, AtomicValue::I32(1))?;
        self.mutex.unlock()?;
        let _ = self.view.notify(Self::IDX_NOT_EMPTY_SEQ, None)?;
        let _ = self.view.notify(Self::IDX_NOT_FULL_SEQ, None)?;
        Ok(())
    }
}

/// A cross-thread `SharedReadWriteLock` (readers-writer lock) built directly on `SharedArrayBuffer`
/// and `Atomics.wait`/`Atomics.notify` using a single `Int32` state word:
/// - `0`: unlocked
/// - `> 0`: active reader count
/// - `-1`: exclusively write-locked
#[derive(Clone, Debug)]
pub struct SharedRwLock {
    view: SharedTypedView,
    state_idx: usize,
    writers_waiting_idx: usize,
}

impl SharedRwLock {
    /// Wraps two consecutive `Int32` slots `[state_idx, state_idx + 1]` as a [`SharedRwLock`].
    pub fn new(view: SharedTypedView, state_idx: usize) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedRwLock requires an Int32Array view".into()));
        }
        let _ = view.load_i32(state_idx)?;
        let _ = view.load_i32(state_idx + 1)?;
        Ok(Self { view, state_idx, writers_waiting_idx: state_idx + 1 })
    }

    /// Acquires a shared read lock (defers if a writer is active or waiting).
    pub fn read_lock(&self) -> Result<(), AtomicsError> {
        loop {
            let state = self.view.load_i32(self.state_idx)?;
            let writers_waiting = self.view.load_i32(self.writers_waiting_idx)?;
            if state >= 0 && writers_waiting == 0 {
                let prev = self.view.compare_exchange(
                    self.state_idx,
                    AtomicValue::I32(state),
                    AtomicValue::I32(state + 1),
                )?;
                if prev == AtomicValue::I32(state) {
                    return Ok(());
                }
            } else {
                let _ = self.view.wait_i32(self.state_idx, state, Some(Duration::from_millis(2)), true)?;
            }
        }
    }

    /// Releases a shared read lock, waking waiting writers when the last reader exits.
    pub fn read_unlock(&self) -> Result<(), AtomicsError> {
        let prev = match self.view.sub(self.state_idx, AtomicValue::I32(1))? {
            AtomicValue::I32(v) => v,
            _ => unreachable!(),
        };
        if prev == 1 {
            let _ = self.view.notify(self.state_idx, None)?;
        }
        Ok(())
    }

    /// Acquires an exclusive write lock.
    pub fn write_lock(&self) -> Result<(), AtomicsError> {
        let _ = self.view.add(self.writers_waiting_idx, AtomicValue::I32(1))?;
        loop {
            let prev = self.view.compare_exchange(
                self.state_idx,
                AtomicValue::I32(0),
                AtomicValue::I32(-1),
            )?;
            if prev == AtomicValue::I32(0) {
                let _ = self.view.sub(self.writers_waiting_idx, AtomicValue::I32(1))?;
                return Ok(());
            }
            if let AtomicValue::I32(cur) = prev {
                let _ = self.view.wait_i32(self.state_idx, cur, Some(Duration::from_millis(2)), true)?;
            }
        }
    }

    /// Releases an exclusive write lock, waking all waiting readers/writers.
    pub fn write_unlock(&self) -> Result<(), AtomicsError> {
        self.view.store_i32(self.state_idx, 0)?;
        let _ = self.view.notify(self.state_idx, None)?;
        Ok(())
    }
}

/// A cross-thread `SharedLatch` (single-use countdown latch) backed by one `Int32` slot.
#[derive(Clone, Debug)]
pub struct SharedLatch {
    view: SharedTypedView,
    index: usize,
}

impl SharedLatch {
    /// Initializes `view[index]` to `count`.
    pub fn new(view: SharedTypedView, index: usize, count: i32) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedLatch requires an Int32Array view".into()));
        }
        if count < 0 {
            return Err(AtomicsError::RangeError("SharedLatch count must be >= 0".into()));
        }
        view.store_i32(index, count)?;
        Ok(Self { view, index })
    }

    /// Decrements the latch counter; wakes all waiters when it reaches `0`.
    pub fn count_down(&self) -> Result<i32, AtomicsError> {
        loop {
            let cur = self.view.load_i32(self.index)?;
            if cur <= 0 {
                return Ok(0);
            }
            let prev = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(cur),
                AtomicValue::I32(cur - 1),
            )?;
            if prev == AtomicValue::I32(cur) {
                let next = cur - 1;
                if next == 0 {
                    let _ = self.view.notify(self.index, None)?;
                }
                return Ok(next);
            }
        }
    }

    /// Blocks until the latch counter reaches `0` or `timeout` elapses.
    pub fn wait(&self, timeout: Option<Duration>) -> Result<bool, AtomicsError> {
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            let cur = self.view.load_i32(self.index)?;
            if cur <= 0 {
                return Ok(true);
            }
            let rem = match deadline {
                None => None,
                Some(dl) => {
                    let r = dl.saturating_duration_since(Instant::now());
                    if r.is_zero() {
                        return Ok(false);
                    }
                    Some(r)
                }
            };
            let _ = self.view.wait_i32(self.index, cur, rem, true)?;
        }
    }
}

/// A cross-thread `SharedOnce` one-time initialization guard backed by one `Int32` slot
/// (`0 = uninitialized`, `1 = running`, `2 = complete`).
#[derive(Clone, Debug)]
pub struct SharedOnce {
    view: SharedTypedView,
    index: usize,
}

impl SharedOnce {
    const UNINIT: i32 = 0;
    const RUNNING: i32 = 1;
    const DONE: i32 = 2;

    /// Wraps `view[index]` (must be zero-initialized `Int32Array`) as a [`SharedOnce`].
    pub fn new(view: SharedTypedView, index: usize) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedOnce requires an Int32Array view".into()));
        }
        let _ = view.load_i32(index)?;
        Ok(Self { view, index })
    }

    /// Runs `init` exactly once across all threads; concurrent callers block until `init` completes.
    pub fn call_once<F: FnOnce()>(&self, init: F) -> Result<bool, AtomicsError> {
        if self.view.load_i32(self.index)? == Self::DONE {
            return Ok(false);
        }
        let prev = self.view.compare_exchange(
            self.index,
            AtomicValue::I32(Self::UNINIT),
            AtomicValue::I32(Self::RUNNING),
        )?;
        if prev == AtomicValue::I32(Self::UNINIT) {
            init();
            self.view.store_i32(self.index, Self::DONE)?;
            let _ = self.view.notify(self.index, None)?;
            return Ok(true);
        }
        while self.view.load_i32(self.index)? != Self::DONE {
            let _ = self.view.wait_i32(self.index, Self::RUNNING, None, true)?;
        }
        Ok(false)
    }

    /// Returns `true` if initialization has completed.
    pub fn is_completed(&self) -> Result<bool, AtomicsError> {
        Ok(self.view.load_i32(self.index)? == Self::DONE)
    }
}

/// Counting semaphore backed by one `Int32` slot in a `SharedArrayBuffer`.
#[derive(Clone, Debug)]
pub struct SharedSemaphore {
    view: SharedTypedView,
    index: usize,
    max_permits: i32,
}

impl SharedSemaphore {
    /// Initializes `view[index]` with `initial_permits` (bounded by `max_permits`).
    pub fn new(
        view: SharedTypedView,
        index: usize,
        initial_permits: i32,
        max_permits: i32,
    ) -> Result<Self, AtomicsError> {
        if view.kind() != AtomicElementKind::Int32 {
            return Err(AtomicsError::TypeError("SharedSemaphore requires an Int32Array view".into()));
        }
        if initial_permits < 0 || max_permits <= 0 || initial_permits > max_permits {
            return Err(AtomicsError::RangeError(format!(
                "invalid semaphore permits: initial={initial_permits}, max={max_permits}"
            )));
        }
        view.store_i32(index, initial_permits)?;
        Ok(Self { view, index, max_permits })
    }

    /// Attempts to acquire one permit without blocking.
    pub fn try_acquire(&self) -> Result<bool, AtomicsError> {
        loop {
            let cur = self.view.load_i32(self.index)?;
            if cur <= 0 {
                return Ok(false);
            }
            let prev = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(cur),
                AtomicValue::I32(cur - 1),
            )?;
            if prev == AtomicValue::I32(cur) {
                return Ok(true);
            }
        }
    }

    /// Acquires one permit, blocking via `Atomics.wait` until available or `timeout` elapses.
    pub fn acquire(&self, timeout: Option<Duration>) -> Result<bool, AtomicsError> {
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            let cur = self.view.load_i32(self.index)?;
            if cur > 0 {
                let prev = self.view.compare_exchange(
                    self.index,
                    AtomicValue::I32(cur),
                    AtomicValue::I32(cur - 1),
                )?;
                if prev == AtomicValue::I32(cur) {
                    return Ok(true);
                }
                continue;
            }
            let rem = match deadline {
                None => None,
                Some(dl) => {
                    let r = dl.saturating_duration_since(Instant::now());
                    if r.is_zero() {
                        return Ok(false);
                    }
                    Some(r)
                }
            };
            let _ = self.view.wait_i32(self.index, 0, rem, true)?;
        }
    }

    /// Releases `count` permits (clamped to `max_permits`) and wakes up to `count` waiting threads.
    pub fn release(&self, count: i32) -> Result<i32, AtomicsError> {
        if count <= 0 {
            return Err(AtomicsError::RangeError("release count must be positive".into()));
        }
        loop {
            let cur = self.view.load_i32(self.index)?;
            let next = cur.saturating_add(count).min(self.max_permits);
            let prev = self.view.compare_exchange(
                self.index,
                AtomicValue::I32(cur),
                AtomicValue::I32(next),
            )?;
            if prev == AtomicValue::I32(cur) {
                let _ = self.view.notify(self.index, Some(count as u32))?;
                return Ok(next);
            }
        }
    }

    /// Returns the currently available permit count.
    pub fn available_permits(&self) -> Result<i32, AtomicsError> {
        self.view.load_i32(self.index)
    }
}

/// Sequence lock (`seqlock`) over a `SharedArrayBuffer` for wait-free consistent multi-byte
/// snapshots by readers with a single writer (e.g. high-frequency shared telemetry or audio params).
///
/// Layout:
/// - `i32[0]` (`byte 0..4`): sequence counter (even = stable, odd = write in progress)
/// - `u8[4..4 + payload_len]`: payload bytes
#[derive(Clone, Debug)]
pub struct SharedSeqLock {
    hub: SharedMemoryHub,
    buffer_id: SharedBufferId,
    seq_view: SharedTypedView,
    payload_len: usize,
}

impl SharedSeqLock {
    const HEADER_BYTES: usize = 4;

    /// Allocates a new `SharedSeqLock` holding `payload_len` bytes.
    pub fn create(
        hub: &SharedMemoryHub,
        origin: impl Into<String>,
        payload_len: usize,
    ) -> Result<Self, AtomicsError> {
        if payload_len == 0 {
            return Err(AtomicsError::RangeError("SharedSeqLock payload_len must be > 0".into()));
        }
        let id = hub.create_buffer(origin, Self::HEADER_BYTES + payload_len)?;
        let seq_view = hub.view(id, AtomicElementKind::Int32, 0, Some(1))?;
        seq_view.store_i32(0, 0)?;
        Ok(Self { hub: hub.clone(), buffer_id: id, seq_view, payload_len })
    }

    /// Returns the backing [`SharedBufferId`].
    pub fn buffer_id(&self) -> SharedBufferId {
        self.buffer_id
    }

    /// Writes a consistent snapshot of `data` (must equal `payload_len`).
    pub fn write(&self, data: &[u8]) -> Result<(), AtomicsError> {
        if data.len() != self.payload_len {
            return Err(AtomicsError::RangeError(format!(
                "SharedSeqLock write len {} != payload_len {}",
                data.len(),
                self.payload_len
            )));
        }
        let block = self.hub.get_block(self.buffer_id)?;
        // Transition even -> odd to signal active write.
        let _ = self.seq_view.add(0, AtomicValue::I32(1))?;
        block.write_bytes(Self::HEADER_BYTES, data)?;
        // Transition odd -> even to publish snapshot.
        let _ = self.seq_view.add(0, AtomicValue::I32(1))?;
        Ok(())
    }

    /// Reads a consistent snapshot of the payload, retrying if a concurrent write occurred.
    pub fn read_consistent(&self) -> Result<Vec<u8>, AtomicsError> {
        let block = self.hub.get_block(self.buffer_id)?;
        loop {
            let s1 = self.seq_view.load_i32(0)?;
            if (s1 & 1) != 0 {
                SharedMemoryHub::pause(Some(1));
                continue;
            }
            let bytes = block.read_bytes(Self::HEADER_BYTES, self.payload_len)?;
            let s2 = self.seq_view.load_i32(0)?;
            if s1 == s2 {
                return Ok(bytes);
            }
        }
    }
}

// =============================================================================
// ECMA-262 Numeric Coercion Helpers for JS VM (`priti12`) Integration
// =============================================================================

/// ECMA-262 §7.1.6 `ToInt32(number)` abstract operation.
pub fn js_to_int32(n: f64) -> i32 {
    js_to_uint32(n) as i32
}

/// ECMA-262 §7.1.7 `ToUint32(number)` abstract operation.
pub fn js_to_uint32(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let int = n.trunc();
    let modulo = int.rem_euclid(4_294_967_296.0);
    modulo as u32
}

/// ECMA-262 §7.1.8 `ToInt16(number)` abstract operation.
pub fn js_to_int16(n: f64) -> i16 {
    (js_to_uint32(n) & 0xFFFF) as u16 as i16
}

/// ECMA-262 §7.1.9 `ToUint16(number)` abstract operation.
pub fn js_to_uint16(n: f64) -> u16 {
    (js_to_uint32(n) & 0xFFFF) as u16
}

/// ECMA-262 §7.1.10 `ToInt8(number)` abstract operation.
pub fn js_to_int8(n: f64) -> i8 {
    (js_to_uint32(n) & 0xFF) as u8 as i8
}

/// ECMA-262 §7.1.11 `ToUint8(number)` abstract operation.
pub fn js_to_uint8(n: f64) -> u8 {
    (js_to_uint32(n) & 0xFF) as u8
}

/// Converts an ECMAScript timeout `f64` (milliseconds, `NaN` -> `+∞`, `<= 0` -> `0ms`)
/// into `Option<Duration>` per ECMA-262 §25.4.13 step 4 (`ToNumber(timeout)`).
pub fn js_timeout_to_duration(timeout_ms: Option<f64>) -> Option<Duration> {
    let ms = timeout_ms?;
    if ms.is_nan() || ms.is_infinite() && ms.is_sign_positive() {
        return None;
    }
    if ms <= 0.0 {
        return Some(Duration::ZERO);
    }
    let clamped = ms.min(u64::MAX as f64 / 1_000_000.0);
    Some(Duration::from_secs_f64(clamped / 1000.0))
}

/// Converts an ECMAScript `count` argument for `Atomics.notify` (`undefined` or `+∞` -> `None`
/// meaning wake all; `NaN` or `<= 0` -> `Some(0)`) per ECMA-262 §25.4.9 step 4.
pub fn js_notify_count(count: Option<f64>) -> Option<u32> {
    let c = count?;
    if c.is_infinite() && c.is_sign_positive() {
        return None;
    }
    if c.is_nan() || c <= 0.0 {
        return Some(0);
    }
    if c >= u32::MAX as f64 {
        return Some(u32::MAX);
    }
    Some(c.trunc() as u32)
}

/// Converts a JS `f64` number into a typed [`AtomicValue`] for non-BigInt integer views.
pub fn js_number_to_atomic_value(kind: AtomicElementKind, n: f64) -> Result<AtomicValue, AtomicsError> {
    match kind {
        AtomicElementKind::Int8 => Ok(AtomicValue::I8(js_to_int8(n))),
        AtomicElementKind::Uint8 => Ok(AtomicValue::U8(js_to_uint8(n))),
        AtomicElementKind::Int16 => Ok(AtomicValue::I16(js_to_int16(n))),
        AtomicElementKind::Uint16 => Ok(AtomicValue::U16(js_to_uint16(n))),
        AtomicElementKind::Int32 => Ok(AtomicValue::I32(js_to_int32(n))),
        AtomicElementKind::Uint32 => Ok(AtomicValue::U32(js_to_uint32(n))),
        AtomicElementKind::BigInt64 | AtomicElementKind::BigUint64 => Err(AtomicsError::TypeError(
            format!("cannot convert Number to BigInt for {}", kind.ctor_name()),
        )),
    }
}
