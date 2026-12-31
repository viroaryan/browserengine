//! Spec-aligned error hierarchy for WebAssembly decoding, validation, linking, and execution.

use std::fmt;

/// All errors produced by [`crate::Module`], [`crate::Store`], and [`crate::ModuleInstance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmError {
    /// Binary decoding failure (maps to `WebAssembly.CompileError`).
    Decode(DecodeError),
    /// Static type or structural validation failure (maps to `WebAssembly.CompileError`).
    Validate(ValidationError),
    /// Import resolution or signature mismatch failure (maps to `WebAssembly.LinkError`).
    Link(LinkError),
    /// Runtime execution trap (maps to `WebAssembly.RuntimeError`).
    Trap(Trap),
    /// Text-format (WAT) parsing failure.
    Wat(String),
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(e) => write!(f, "CompileError: {e}"),
            Self::Validate(e) => write!(f, "CompileError: {e}"),
            Self::Link(e) => write!(f, "LinkError: {e}"),
            Self::Trap(e) => write!(f, "RuntimeError: {e}"),
            Self::Wat(msg) => write!(f, "WatError: {msg}"),
        }
    }
}

impl std::error::Error for WasmError {}

impl From<DecodeError> for WasmError {
    fn from(e: DecodeError) -> Self {
        Self::Decode(e)
    }
}

impl From<ValidationError> for WasmError {
    fn from(e: ValidationError) -> Self {
        Self::Validate(e)
    }
}

impl From<LinkError> for WasmError {
    fn from(e: LinkError) -> Self {
        Self::Link(e)
    }
}

impl From<Trap> for WasmError {
    fn from(e: Trap) -> Self {
        Self::Trap(e)
    }
}

/// Binary format decoding error with exact byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub message: String,
}

impl DecodeError {
    pub fn new(offset: usize, message: impl Into<String>) -> Self {
        Self { offset, message: message.into() }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at byte 0x{:x}: {}", self.offset, self.message)
    }
}

impl std::error::Error for DecodeError {}

/// Static module or function-body validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
}

impl ValidationError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}

/// Import linking / instantiation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkError {
    pub message: String,
}

impl LinkError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LinkError {}

/// WebAssembly runtime trap kinds (Core Spec §4.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trap {
    Unreachable,
    IntegerDivideByZero,
    IntegerOverflow,
    InvalidConversionToInteger,
    MemoryOutOfBounds { addr: u64, size: u32, len: usize },
    TableOutOfBounds { index: u32, len: u32 },
    UndefinedElement { index: u32 },
    IndirectCallTypeMismatch,
    CallStackExhausted,
    FuelExhausted,
    HostError(String),
}

impl fmt::Display for Trap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("unreachable executed"),
            Self::IntegerDivideByZero => f.write_str("integer divide by zero"),
            Self::IntegerOverflow => f.write_str("integer overflow"),
            Self::InvalidConversionToInteger => f.write_str("invalid conversion to integer"),
            Self::MemoryOutOfBounds { addr, size, len } => {
                write!(f, "out of bounds memory access (addr={addr}, size={size}, len={len})")
            }
            Self::TableOutOfBounds { index, len } => {
                write!(f, "out of bounds table access (index={index}, len={len})")
            }
            Self::UndefinedElement { index } => {
                write!(f, "uninitialized element at table index {index}")
            }
            Self::IndirectCallTypeMismatch => f.write_str("indirect call type mismatch"),
            Self::CallStackExhausted => f.write_str("call stack exhausted"),
            Self::FuelExhausted => f.write_str("wasm execution fuel exhausted"),
            Self::HostError(msg) => write!(f, "host error: {msg}"),
        }
    }
}

impl std::error::Error for Trap {}
