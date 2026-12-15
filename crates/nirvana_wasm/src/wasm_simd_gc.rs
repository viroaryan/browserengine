#![forbid(unsafe_code)]
//! WebAssembly 2.0 128-bit SIMD (`v128` + Relaxed SIMD), WasmGC Typed Heap
//! (`struct` / `array` / `i31` + subtyping + mark-sweep GC), Multi-Memory &
//! O(1)-stack Tail Calls (`return_call` / `return_call_indirect`), and
//! Component Model Canonical ABI.
//!
//! All subsystems are implemented in 100% safe Rust with zero external
//! dependencies and strict spec-aligned bounds, type, and trap semantics.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;

// ============================================================================
// Section 1: WebAssembly 2.0 128-bit SIMD & Relaxed SIMD
// ============================================================================

/// Error produced by SIMD decoding, validation, or execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimdError {
    /// Lane index exceeded the number of lanes for the given shape.
    InvalidLaneIndex {
        shape: LaneShape,
        lane: u8,
        max_lanes: u8,
    },
    /// Shuffle lane index exceeded 31.
    InvalidShuffleLane { position: usize, lane: u8 },
    /// Operand stack did not contain enough values for the SIMD instruction.
    StackUnderflow {
        op: &'static str,
        expected: usize,
        actual: usize,
    },
    /// Operand stack contained a value of the wrong type.
    TypeMismatch {
        op: &'static str,
        expected: &'static str,
        actual: &'static str,
    },
    /// Memory load or store exceeded linear memory bounds.
    MemoryOutOfBounds {
        offset: u64,
        access_size: u64,
        memory_size: u64,
    },
    /// Unknown or truncated `0xFD` SIMD opcode.
    UnknownOpcode { opcode: u32 },
    /// Truncated immediate payload while decoding a SIMD instruction.
    TruncatedImmediate { opcode: u32, expected_bytes: usize },
}

impl fmt::Display for SimdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLaneIndex {
                shape,
                lane,
                max_lanes,
            } => write!(
                f,
                "invalid lane index {lane} for {shape} (max {max_lanes} lanes)"
            ),
            Self::InvalidShuffleLane { position, lane } => {
                write!(f, "invalid shuffle lane {lane} at position {position}")
            }
            Self::StackUnderflow {
                op,
                expected,
                actual,
            } => write!(
                f,
                "SIMD stack underflow in {op}: expected {expected}, found {actual}"
            ),
            Self::TypeMismatch {
                op,
                expected,
                actual,
            } => write!(
                f,
                "SIMD type mismatch in {op}: expected {expected}, found {actual}"
            ),
            Self::MemoryOutOfBounds {
                offset,
                access_size,
                memory_size,
            } => write!(
                f,
                "SIMD memory out of bounds: offset {offset} + {access_size} > {memory_size}"
            ),
            Self::UnknownOpcode { opcode } => {
                write!(f, "unknown WebAssembly SIMD opcode 0xFD 0x{opcode:X}")
            }
            Self::TruncatedImmediate {
                opcode,
                expected_bytes,
            } => write!(
                f,
                "truncated SIMD immediate for opcode 0x{opcode:X}: expected {expected_bytes} bytes"
            ),
        }
    }
}

impl std::error::Error for SimdError {}

/// Interpretation of a 128-bit SIMD vector as typed lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LaneShape {
    /// 16 lanes of 8-bit integers.
    I8x16,
    /// 8 lanes of 16-bit integers.
    I16x8,
    /// 4 lanes of 32-bit integers.
    I32x4,
    /// 2 lanes of 64-bit integers.
    I64x2,
    /// 4 lanes of 32-bit IEEE-754 floats.
    F32x4,
    /// 2 lanes of 64-bit IEEE-754 floats.
    F64x2,
}

impl LaneShape {
    /// Number of lanes in a 128-bit vector for this shape.
    pub const fn lane_count(self) -> u8 {
        match self {
            Self::I8x16 => 16,
            Self::I16x8 => 8,
            Self::I32x4 | Self::F32x4 => 4,
            Self::I64x2 | Self::F64x2 => 2,
        }
    }

    /// Byte width of a single lane.
    pub const fn lane_bytes(self) -> usize {
        match self {
            Self::I8x16 => 1,
            Self::I16x8 => 2,
            Self::I32x4 | Self::F32x4 => 4,
            Self::I64x2 | Self::F64x2 => 8,
        }
    }

    /// Bit width of a single lane.
    pub const fn lane_bits(self) -> u32 {
        (self.lane_bytes() * 8) as u32
    }

    /// Returns `true` if the lanes represent IEEE-754 floating-point numbers.
    pub const fn is_float(self) -> bool {
        matches!(self, Self::F32x4 | Self::F64x2)
    }

    /// Returns `true` if the lanes represent integers.
    pub const fn is_int(self) -> bool {
        !self.is_float()
    }

    /// Returns the bitmask applied to shift amounts for integer lane shapes.
    pub const fn shift_mask(self) -> u32 {
        match self {
            Self::I8x16 => 7,
            Self::I16x8 => 15,
            Self::I32x4 => 31,
            Self::I64x2 => 63,
            Self::F32x4 | Self::F64x2 => 0,
        }
    }

    /// Validates that `lane` is within `0..self.lane_count()`.
    pub const fn check_lane(self, lane: u8) -> Result<(), SimdError> {
        let max_lanes = self.lane_count();
        if lane < max_lanes {
            Ok(())
        } else {
            Err(SimdError::InvalidLaneIndex {
                shape: self,
                lane,
                max_lanes,
            })
        }
    }
}

impl fmt::Display for LaneShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I8x16 => f.write_str("i8x16"),
            Self::I16x8 => f.write_str("i16x8"),
            Self::I32x4 => f.write_str("i32x4"),
            Self::I64x2 => f.write_str("i64x2"),
            Self::F32x4 => f.write_str("f32x4"),
            Self::F64x2 => f.write_str("f64x2"),
        }
    }
}

/// A 128-bit WebAssembly `v128` vector stored in little-endian lane order.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct V128 {
    bytes: [u8; 16],
}

impl fmt::Debug for V128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "V128(0x{:032x})", self.to_u128())
    }
}

impl fmt::Display for V128 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v128(0x{:032x})", self.to_u128())
    }
}

impl V128 {
    /// All-zero 128-bit vector.
    pub const ZERO: Self = Self { bytes: [0u8; 16] };

    /// All-ones 128-bit vector.
    pub const ALL_ONES: Self = Self {
        bytes: [0xFFu8; 16],
    };

    /// Constructs a `V128` from 16 raw little-endian bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self { bytes }
    }

    /// Returns the raw 16 little-endian bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.bytes
    }

    /// Returns the raw 16 little-endian bytes by value.
    pub const fn to_bytes(self) -> [u8; 16] {
        self.bytes
    }

    /// Constructs a `V128` from a little-endian `u128`.
    pub const fn from_u128(val: u128) -> Self {
        Self {
            bytes: val.to_le_bytes(),
        }
    }

    /// Converts this `V128` to a little-endian `u128`.
    pub const fn to_u128(self) -> u128 {
        u128::from_le_bytes(self.bytes)
    }

    /// Constructs a `V128` from 16 unsigned 8-bit lanes.
    pub const fn from_u8x16(lanes: [u8; 16]) -> Self {
        Self { bytes: lanes }
    }

    /// Extracts all 16 unsigned 8-bit lanes.
    pub const fn to_u8x16(self) -> [u8; 16] {
        self.bytes
    }

    /// Constructs a `V128` from 16 signed 8-bit lanes.
    pub fn from_i8x16(lanes: [i8; 16]) -> Self {
        let mut bytes = [0u8; 16];
        for (dst, src) in bytes.iter_mut().zip(lanes.iter()) {
            *dst = *src as u8;
        }
        Self { bytes }
    }

    /// Extracts all 16 signed 8-bit lanes.
    pub fn to_i8x16(self) -> [i8; 16] {
        let mut out = [0i8; 16];
        for (dst, src) in out.iter_mut().zip(self.bytes.iter()) {
            *dst = *src as i8;
        }
        out
    }

    /// Constructs a `V128` from 8 unsigned 16-bit lanes.
    pub fn from_u16x8(lanes: [u16; 8]) -> Self {
        let mut bytes = [0u8; 16];
        for (i, lane) in lanes.iter().enumerate() {
            let le = lane.to_le_bytes();
            bytes[i * 2] = le[0];
            bytes[i * 2 + 1] = le[1];
        }
        Self { bytes }
    }

    /// Extracts all 8 unsigned 16-bit lanes.
    pub fn to_u16x8(self) -> [u16; 8] {
        let mut out = [0u16; 8];
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = u16::from_le_bytes([self.bytes[i * 2], self.bytes[i * 2 + 1]]);
        }
        out
    }

    /// Constructs a `V128` from 8 signed 16-bit lanes.
    pub fn from_i16x8(lanes: [i16; 8]) -> Self {
        let mut u = [0u16; 8];
        for (dst, src) in u.iter_mut().zip(lanes.iter()) {
            *dst = *src as u16;
        }
        Self::from_u16x8(u)
    }

    /// Extracts all 8 signed 16-bit lanes.
    pub fn to_i16x8(self) -> [i16; 8] {
        let u = self.to_u16x8();
        let mut out = [0i16; 8];
        for (dst, src) in out.iter_mut().zip(u.iter()) {
            *dst = *src as i16;
        }
        out
    }

    /// Constructs a `V128` from 4 unsigned 32-bit lanes.
    pub fn from_u32x4(lanes: [u32; 4]) -> Self {
        let mut bytes = [0u8; 16];
        for (i, lane) in lanes.iter().enumerate() {
            let le = lane.to_le_bytes();
            bytes[i * 4..i * 4 + 4].copy_from_slice(&le);
        }
        Self { bytes }
    }

    /// Extracts all 4 unsigned 32-bit lanes.
    pub fn to_u32x4(self) -> [u32; 4] {
        let mut out = [0u32; 4];
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = u32::from_le_bytes([
                self.bytes[i * 4],
                self.bytes[i * 4 + 1],
                self.bytes[i * 4 + 2],
                self.bytes[i * 4 + 3],
            ]);
        }
        out
    }

    /// Constructs a `V128` from 4 signed 32-bit lanes.
    pub fn from_i32x4(lanes: [i32; 4]) -> Self {
        Self::from_u32x4([
            lanes[0] as u32,
            lanes[1] as u32,
            lanes[2] as u32,
            lanes[3] as u32,
        ])
    }

    /// Extracts all 4 signed 32-bit lanes.
    pub fn to_i32x4(self) -> [i32; 4] {
        let u = self.to_u32x4();
        [u[0] as i32, u[1] as i32, u[2] as i32, u[3] as i32]
    }

    /// Constructs a `V128` from 2 unsigned 64-bit lanes.
    pub fn from_u64x2(lanes: [u64; 2]) -> Self {
        let mut bytes = [0u8; 16];
        bytes[0..8].copy_from_slice(&lanes[0].to_le_bytes());
        bytes[8..16].copy_from_slice(&lanes[1].to_le_bytes());
        Self { bytes }
    }

    /// Extracts all 2 unsigned 64-bit lanes.
    pub fn to_u64x2(self) -> [u64; 2] {
        let lo = u64::from_le_bytes([
            self.bytes[0],
            self.bytes[1],
            self.bytes[2],
            self.bytes[3],
            self.bytes[4],
            self.bytes[5],
            self.bytes[6],
            self.bytes[7],
        ]);
        let hi = u64::from_le_bytes([
            self.bytes[8],
            self.bytes[9],
            self.bytes[10],
            self.bytes[11],
            self.bytes[12],
            self.bytes[13],
            self.bytes[14],
            self.bytes[15],
        ]);
        [lo, hi]
    }

    /// Constructs a `V128` from 2 signed 64-bit lanes.
    pub fn from_i64x2(lanes: [i64; 2]) -> Self {
        Self::from_u64x2([lanes[0] as u64, lanes[1] as u64])
    }

    /// Extracts all 2 signed 64-bit lanes.
    pub fn to_i64x2(self) -> [i64; 2] {
        let u = self.to_u64x2();
        [u[0] as i64, u[1] as i64]
    }

    /// Constructs a `V128` from 4 `f32` lanes.
    pub fn from_f32x4(lanes: [f32; 4]) -> Self {
        Self::from_u32x4([
            lanes[0].to_bits(),
            lanes[1].to_bits(),
            lanes[2].to_bits(),
            lanes[3].to_bits(),
        ])
    }

    /// Extracts all 4 `f32` lanes.
    pub fn to_f32x4(self) -> [f32; 4] {
        let u = self.to_u32x4();
        [
            f32::from_bits(u[0]),
            f32::from_bits(u[1]),
            f32::from_bits(u[2]),
            f32::from_bits(u[3]),
        ]
    }

    /// Constructs a `V128` from 2 `f64` lanes.
    pub fn from_f64x2(lanes: [f64; 2]) -> Self {
        Self::from_u64x2([lanes[0].to_bits(), lanes[1].to_bits()])
    }

    /// Extracts all 2 `f64` lanes.
    pub fn to_f64x2(self) -> [f64; 2] {
        let u = self.to_u64x2();
        [f64::from_bits(u[0]), f64::from_bits(u[1])]
    }

    /// Splats an 8-bit integer across all 16 lanes.
    pub const fn splat_i8(val: i8) -> Self {
        Self {
            bytes: [val as u8; 16],
        }
    }

    /// Splats a 16-bit integer across all 8 lanes.
    pub fn splat_i16(val: i16) -> Self {
        Self::from_i16x8([val; 8])
    }

    /// Splats a 32-bit integer across all 4 lanes.
    pub fn splat_i32(val: i32) -> Self {
        Self::from_i32x4([val; 4])
    }

    /// Splats a 64-bit integer across both 64-bit lanes.
    pub fn splat_i64(val: i64) -> Self {
        Self::from_i64x2([val; 2])
    }

    /// Splats an `f32` across all 4 lanes.
    pub fn splat_f32(val: f32) -> Self {
        Self::from_f32x4([val; 4])
    }

    /// Splats an `f64` across both lanes.
    pub fn splat_f64(val: f64) -> Self {
        Self::from_f64x2([val; 2])
    }

    /// Extracts a signed 8-bit lane sign-extended to `i32`.
    pub fn extract_lane_i8_s(self, lane: u8) -> Result<i32, SimdError> {
        LaneShape::I8x16.check_lane(lane)?;
        Ok((self.bytes[lane as usize] as i8) as i32)
    }

    /// Extracts an unsigned 8-bit lane zero-extended to `i32`.
    pub fn extract_lane_i8_u(self, lane: u8) -> Result<i32, SimdError> {
        LaneShape::I8x16.check_lane(lane)?;
        Ok(self.bytes[lane as usize] as i32)
    }

    /// Extracts a signed 16-bit lane sign-extended to `i32`.
    pub fn extract_lane_i16_s(self, lane: u8) -> Result<i32, SimdError> {
        LaneShape::I16x8.check_lane(lane)?;
        Ok(self.to_i16x8()[lane as usize] as i32)
    }

    /// Extracts an unsigned 16-bit lane zero-extended to `i32`.
    pub fn extract_lane_i16_u(self, lane: u8) -> Result<i32, SimdError> {
        LaneShape::I16x8.check_lane(lane)?;
        Ok(self.to_u16x8()[lane as usize] as i32)
    }

    /// Extracts a 32-bit integer lane.
    pub fn extract_lane_i32(self, lane: u8) -> Result<i32, SimdError> {
        LaneShape::I32x4.check_lane(lane)?;
        Ok(self.to_i32x4()[lane as usize])
    }

    /// Extracts a 64-bit integer lane.
    pub fn extract_lane_i64(self, lane: u8) -> Result<i64, SimdError> {
        LaneShape::I64x2.check_lane(lane)?;
        Ok(self.to_i64x2()[lane as usize])
    }

    /// Extracts a 32-bit float lane.
    pub fn extract_lane_f32(self, lane: u8) -> Result<f32, SimdError> {
        LaneShape::F32x4.check_lane(lane)?;
        Ok(self.to_f32x4()[lane as usize])
    }

    /// Extracts a 64-bit float lane.
    pub fn extract_lane_f64(self, lane: u8) -> Result<f64, SimdError> {
        LaneShape::F64x2.check_lane(lane)?;
        Ok(self.to_f64x2()[lane as usize])
    }

    /// Replaces an 8-bit lane and returns the updated `V128`.
    pub fn replace_lane_i8(mut self, lane: u8, val: i32) -> Result<Self, SimdError> {
        LaneShape::I8x16.check_lane(lane)?;
        self.bytes[lane as usize] = val as u8;
        Ok(self)
    }

    /// Replaces a 16-bit lane and returns the updated `V128`.
    pub fn replace_lane_i16(self, lane: u8, val: i32) -> Result<Self, SimdError> {
        LaneShape::I16x8.check_lane(lane)?;
        let mut lanes = self.to_u16x8();
        lanes[lane as usize] = val as u16;
        Ok(Self::from_u16x8(lanes))
    }

    /// Replaces a 32-bit integer lane and returns the updated `V128`.
    pub fn replace_lane_i32(self, lane: u8, val: i32) -> Result<Self, SimdError> {
        LaneShape::I32x4.check_lane(lane)?;
        let mut lanes = self.to_i32x4();
        lanes[lane as usize] = val;
        Ok(Self::from_i32x4(lanes))
    }

    /// Replaces a 64-bit integer lane and returns the updated `V128`.
    pub fn replace_lane_i64(self, lane: u8, val: i64) -> Result<Self, SimdError> {
        LaneShape::I64x2.check_lane(lane)?;
        let mut lanes = self.to_i64x2();
        lanes[lane as usize] = val;
        Ok(Self::from_i64x2(lanes))
    }

    /// Replaces a 32-bit float lane and returns the updated `V128`.
    pub fn replace_lane_f32(self, lane: u8, val: f32) -> Result<Self, SimdError> {
        LaneShape::F32x4.check_lane(lane)?;
        let mut lanes = self.to_f32x4();
        lanes[lane as usize] = val;
        Ok(Self::from_f32x4(lanes))
    }

    /// Replaces a 64-bit float lane and returns the updated `V128`.
    pub fn replace_lane_f64(self, lane: u8, val: f64) -> Result<Self, SimdError> {
        LaneShape::F64x2.check_lane(lane)?;
        let mut lanes = self.to_f64x2();
        lanes[lane as usize] = val;
        Ok(Self::from_f64x2(lanes))
    }
}

/// Scalar or vector value on the SIMD execution stack.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SimdStackVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(V128),
}

impl SimdStackVal {
    /// Human-readable type name for diagnostics.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::I32(_) => "i32",
            Self::I64(_) => "i64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::V128(_) => "v128",
        }
    }
}

/// SIMD memory load and store operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdMemOp {
    /// `v128.load` (16 bytes).
    V128Load,
    /// `v128.load8x8_s` (8 signed bytes widened to `i16x8`).
    V128Load8x8S,
    /// `v128.load8x8_u` (8 unsigned bytes widened to `i16x8`).
    V128Load8x8U,
    /// `v128.load16x4_s` (4 signed i16s widened to `i32x4`).
    V128Load16x4S,
    /// `v128.load16x4_u` (4 unsigned u16s widened to `i32x4`).
    V128Load16x4U,
    /// `v128.load32x2_s` (2 signed i32s widened to `i64x2`).
    V128Load32x2S,
    /// `v128.load32x2_u` (2 unsigned u32s widened to `i64x2`).
    V128Load32x2U,
    /// `v128.load8_splat` (1 byte splatted to `i8x16`).
    V128Load8Splat,
    /// `v128.load16_splat` (2 bytes splatted to `i16x8`).
    V128Load16Splat,
    /// `v128.load32_splat` (4 bytes splatted to `i32x4`).
    V128Load32Splat,
    /// `v128.load64_splat` (8 bytes splatted to `i64x2`).
    V128Load64Splat,
    /// `v128.load32_zero` (4 bytes in lane 0, zero-extended to 128 bits).
    V128Load32Zero,
    /// `v128.load64_zero` (8 bytes in lane 0, zero-extended to 128 bits).
    V128Load64Zero,
    /// `v128.store` (16 bytes).
    V128Store,
    /// `v128.load8_lane` (1 byte into specified lane).
    V128Load8Lane(u8),
    /// `v128.load16_lane` (2 bytes into specified lane).
    V128Load16Lane(u8),
    /// `v128.load32_lane` (4 bytes into specified lane).
    V128Load32Lane(u8),
    /// `v128.load64_lane` (8 bytes into specified lane).
    V128Load64Lane(u8),
    /// `v128.store8_lane` (1 byte from specified lane).
    V128Store8Lane(u8),
    /// `v128.store16_lane` (2 bytes from specified lane).
    V128Store16Lane(u8),
    /// `v128.store32_lane` (4 bytes from specified lane).
    V128Store32Lane(u8),
    /// `v128.store64_lane` (8 bytes from specified lane).
    V128Store64Lane(u8),
}

impl SimdMemOp {
    /// Byte width accessed in linear memory.
    pub const fn access_size(self) -> usize {
        match self {
            Self::V128Load | Self::V128Store => 16,
            Self::V128Load8x8S
            | Self::V128Load8x8U
            | Self::V128Load16x4S
            | Self::V128Load16x4U
            | Self::V128Load32x2S
            | Self::V128Load32x2U
            | Self::V128Load64Splat
            | Self::V128Load64Zero
            | Self::V128Load64Lane(_)
            | Self::V128Store64Lane(_) => 8,
            Self::V128Load32Splat
            | Self::V128Load32Zero
            | Self::V128Load32Lane(_)
            | Self::V128Store32Lane(_) => 4,
            Self::V128Load16Splat | Self::V128Load16Lane(_) | Self::V128Store16Lane(_) => 2,
            Self::V128Load8Splat | Self::V128Load8Lane(_) | Self::V128Store8Lane(_) => 1,
        }
    }
}

/// Complete WebAssembly 2.0 128-bit SIMD + Relaxed SIMD instruction set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdOp {
    // --- Constant, Swizzle, Shuffle ---
    V128Const(V128),
    I8x16Shuffle([u8; 16]),
    I8x16Swizzle,

    // --- Splat ---
    I8x16Splat,
    I16x8Splat,
    I32x4Splat,
    I64x2Splat,
    F32x4Splat,
    F64x2Splat,

    // --- Extract / Replace Lane ---
    I8x16ExtractLaneS(u8),
    I8x16ExtractLaneU(u8),
    I8x16ReplaceLane(u8),
    I16x8ExtractLaneS(u8),
    I16x8ExtractLaneU(u8),
    I16x8ReplaceLane(u8),
    I32x4ExtractLane(u8),
    I32x4ReplaceLane(u8),
    I64x2ExtractLane(u8),
    I64x2ReplaceLane(u8),
    F32x4ExtractLane(u8),
    F32x4ReplaceLane(u8),
    F64x2ExtractLane(u8),
    F64x2ReplaceLane(u8),

    // --- Comparisons: i8x16 ---
    I8x16Eq,
    I8x16Ne,
    I8x16LtS,
    I8x16LtU,
    I8x16GtS,
    I8x16GtU,
    I8x16LeS,
    I8x16LeU,
    I8x16GeS,
    I8x16GeU,

    // --- Comparisons: i16x8 ---
    I16x8Eq,
    I16x8Ne,
    I16x8LtS,
    I16x8LtU,
    I16x8GtS,
    I16x8GtU,
    I16x8LeS,
    I16x8LeU,
    I16x8GeS,
    I16x8GeU,

    // --- Comparisons: i32x4 ---
    I32x4Eq,
    I32x4Ne,
    I32x4LtS,
    I32x4LtU,
    I32x4GtS,
    I32x4GtU,
    I32x4LeS,
    I32x4LeU,
    I32x4GeS,
    I32x4GeU,

    // --- Comparisons: i64x2 ---
    I64x2Eq,
    I64x2Ne,
    I64x2LtS,
    I64x2GtS,
    I64x2LeS,
    I64x2GeS,

    // --- Comparisons: f32x4 ---
    F32x4Eq,
    F32x4Ne,
    F32x4Lt,
    F32x4Gt,
    F32x4Le,
    F32x4Ge,

    // --- Comparisons: f64x2 ---
    F64x2Eq,
    F64x2Ne,
    F64x2Lt,
    F64x2Gt,
    F64x2Le,
    F64x2Ge,

    // --- Bitwise v128 ---
    V128Not,
    V128And,
    V128AndNot,
    V128Or,
    V128Xor,
    V128Bitselect,
    V128AnyTrue,

    // --- i8x16 arithmetic & bit ops ---
    I8x16Abs,
    I8x16Neg,
    I8x16Popcnt,
    I8x16AllTrue,
    I8x16Bitmask,
    I8x16NarrowI16x8S,
    I8x16NarrowI16x8U,
    I8x16Shl,
    I8x16ShrS,
    I8x16ShrU,
    I8x16Add,
    I8x16AddSatS,
    I8x16AddSatU,
    I8x16Sub,
    I8x16SubSatS,
    I8x16SubSatU,
    I8x16MinS,
    I8x16MinU,
    I8x16MaxS,
    I8x16MaxU,
    I8x16AvgrU,

    // --- i16x8 arithmetic & widening/narrowing ---
    I16x8ExtAddPairwiseI8x16S,
    I16x8ExtAddPairwiseI8x16U,
    I16x8Abs,
    I16x8Neg,
    I16x8Q15MulrSatS,
    I16x8AllTrue,
    I16x8Bitmask,
    I16x8NarrowI32x4S,
    I16x8NarrowI32x4U,
    I16x8ExtendLowI8x16S,
    I16x8ExtendHighI8x16S,
    I16x8ExtendLowI8x16U,
    I16x8ExtendHighI8x16U,
    I16x8Shl,
    I16x8ShrS,
    I16x8ShrU,
    I16x8Add,
    I16x8AddSatS,
    I16x8AddSatU,
    I16x8Sub,
    I16x8SubSatS,
    I16x8SubSatU,
    I16x8Mul,
    I16x8MinS,
    I16x8MinU,
    I16x8MaxS,
    I16x8MaxU,
    I16x8AvgrU,
    I16x8ExtMulLowI8x16S,
    I16x8ExtMulHighI8x16S,
    I16x8ExtMulLowI8x16U,
    I16x8ExtMulHighI8x16U,

    // --- i32x4 arithmetic & widening/dot ---
    I32x4ExtAddPairwiseI16x8S,
    I32x4ExtAddPairwiseI16x8U,
    I32x4Abs,
    I32x4Neg,
    I32x4AllTrue,
    I32x4Bitmask,
    I32x4ExtendLowI16x8S,
    I32x4ExtendHighI16x8S,
    I32x4ExtendLowI16x8U,
    I32x4ExtendHighI16x8U,
    I32x4Shl,
    I32x4ShrS,
    I32x4ShrU,
    I32x4Add,
    I32x4Sub,
    I32x4Mul,
    I32x4MinS,
    I32x4MinU,
    I32x4MaxS,
    I32x4MaxU,
    I32x4DotI16x8S,
    I32x4ExtMulLowI16x8S,
    I32x4ExtMulHighI16x8S,
    I32x4ExtMulLowI16x8U,
    I32x4ExtMulHighI16x8U,

    // --- i64x2 arithmetic & widening ---
    I64x2Abs,
    I64x2Neg,
    I64x2AllTrue,
    I64x2Bitmask,
    I64x2ExtendLowI32x4S,
    I64x2ExtendHighI32x4S,
    I64x2ExtendLowI32x4U,
    I64x2ExtendHighI32x4U,
    I64x2Shl,
    I64x2ShrS,
    I64x2ShrU,
    I64x2Add,
    I64x2Sub,
    I64x2Mul,
    I64x2ExtMulLowI32x4S,
    I64x2ExtMulHighI32x4S,
    I64x2ExtMulLowI32x4U,
    I64x2ExtMulHighI32x4U,

    // --- f32x4 arithmetic & rounding ---
    F32x4Ceil,
    F32x4Floor,
    F32x4Trunc,
    F32x4Nearest,
    F32x4Abs,
    F32x4Neg,
    F32x4Sqrt,
    F32x4Add,
    F32x4Sub,
    F32x4Mul,
    F32x4Div,
    F32x4Min,
    F32x4Max,
    F32x4PMin,
    F32x4PMax,

    // --- f64x2 arithmetic & rounding ---
    F64x2Ceil,
    F64x2Floor,
    F64x2Trunc,
    F64x2Nearest,
    F64x2Abs,
    F64x2Neg,
    F64x2Sqrt,
    F64x2Add,
    F64x2Sub,
    F64x2Mul,
    F64x2Div,
    F64x2Min,
    F64x2Max,
    F64x2PMin,
    F64x2PMax,

    // --- Conversions ---
    I32x4TruncSatF32x4S,
    I32x4TruncSatF32x4U,
    F32x4ConvertI32x4S,
    F32x4ConvertI32x4U,
    I32x4TruncSatF64x2SZero,
    I32x4TruncSatF64x2UZero,
    F64x2ConvertLowI32x4S,
    F64x2ConvertLowI32x4U,
    F32x4DemoteF64x2Zero,
    F64x2PromoteLowF32x4,

    // --- Relaxed SIMD (0xFD 0x100..0x113) ---
    I8x16RelaxedSwizzle,
    I32x4RelaxedTruncF32x4S,
    I32x4RelaxedTruncF32x4U,
    I32x4RelaxedTruncF64x2SZero,
    I32x4RelaxedTruncF64x2UZero,
    F32x4RelaxedMadd,
    F32x4RelaxedNmadd,
    F64x2RelaxedMadd,
    F64x2RelaxedNmadd,
    I8x16RelaxedLaneselect,
    I16x8RelaxedLaneselect,
    I32x4RelaxedLaneselect,
    I64x2RelaxedLaneselect,
    F32x4RelaxedMin,
    F32x4RelaxedMax,
    F64x2RelaxedMin,
    F64x2RelaxedMax,
    I16x8RelaxedQ15MulrS,
    I16x8RelaxedDotI8x16I7x16S,
    I32x4RelaxedDotI8x16I7x16AddS,
}

impl SimdOp {
    /// Returns the WebAssembly `0xFD`-prefixed numeric opcode for this instruction.
    pub const fn opcode(&self) -> u32 {
        match self {
            Self::V128Const(_) => 0x0C,
            Self::I8x16Shuffle(_) => 0x0D,
            Self::I8x16Swizzle => 0x0E,
            Self::I8x16Splat => 0x0F,
            Self::I16x8Splat => 0x10,
            Self::I32x4Splat => 0x11,
            Self::I64x2Splat => 0x12,
            Self::F32x4Splat => 0x13,
            Self::F64x2Splat => 0x14,
            Self::I8x16ExtractLaneS(_) => 0x15,
            Self::I8x16ExtractLaneU(_) => 0x16,
            Self::I8x16ReplaceLane(_) => 0x17,
            Self::I16x8ExtractLaneS(_) => 0x18,
            Self::I16x8ExtractLaneU(_) => 0x19,
            Self::I16x8ReplaceLane(_) => 0x1A,
            Self::I32x4ExtractLane(_) => 0x1B,
            Self::I32x4ReplaceLane(_) => 0x1C,
            Self::I64x2ExtractLane(_) => 0x1D,
            Self::I64x2ReplaceLane(_) => 0x1E,
            Self::F32x4ExtractLane(_) => 0x1F,
            Self::F32x4ReplaceLane(_) => 0x20,
            Self::F64x2ExtractLane(_) => 0x21,
            Self::F64x2ReplaceLane(_) => 0x22,
            Self::I8x16Eq => 0x23,
            Self::I8x16Ne => 0x24,
            Self::I8x16LtS => 0x25,
            Self::I8x16LtU => 0x26,
            Self::I8x16GtS => 0x27,
            Self::I8x16GtU => 0x28,
            Self::I8x16LeS => 0x29,
            Self::I8x16LeU => 0x2A,
            Self::I8x16GeS => 0x2B,
            Self::I8x16GeU => 0x2C,
            Self::I16x8Eq => 0x2D,
            Self::I16x8Ne => 0x2E,
            Self::I16x8LtS => 0x2F,
            Self::I16x8LtU => 0x30,
            Self::I16x8GtS => 0x31,
            Self::I16x8GtU => 0x32,
            Self::I16x8LeS => 0x33,
            Self::I16x8LeU => 0x34,
            Self::I16x8GeS => 0x35,
            Self::I16x8GeU => 0x36,
            Self::I32x4Eq => 0x37,
            Self::I32x4Ne => 0x38,
            Self::I32x4LtS => 0x39,
            Self::I32x4LtU => 0x3A,
            Self::I32x4GtS => 0x3B,
            Self::I32x4GtU => 0x3C,
            Self::I32x4LeS => 0x3D,
            Self::I32x4LeU => 0x3E,
            Self::I32x4GeS => 0x3F,
            Self::I32x4GeU => 0x40,
            Self::F32x4Eq => 0x41,
            Self::F32x4Ne => 0x42,
            Self::F32x4Lt => 0x43,
            Self::F32x4Gt => 0x44,
            Self::F32x4Le => 0x45,
            Self::F32x4Ge => 0x46,
            Self::F64x2Eq => 0x47,
            Self::F64x2Ne => 0x48,
            Self::F64x2Lt => 0x49,
            Self::F64x2Gt => 0x4A,
            Self::F64x2Le => 0x4B,
            Self::F64x2Ge => 0x4C,
            Self::V128Not => 0x4D,
            Self::V128And => 0x4E,
            Self::V128AndNot => 0x4F,
            Self::V128Or => 0x50,
            Self::V128Xor => 0x51,
            Self::V128Bitselect => 0x52,
            Self::V128AnyTrue => 0x53,
            Self::I8x16Abs => 0x60,
            Self::I8x16Neg => 0x61,
            Self::I8x16Popcnt => 0x62,
            Self::I8x16AllTrue => 0x63,
            Self::I8x16Bitmask => 0x64,
            Self::I8x16NarrowI16x8S => 0x65,
            Self::I8x16NarrowI16x8U => 0x66,
            Self::F32x4Ceil => 0x67,
            Self::F32x4Floor => 0x68,
            Self::F32x4Trunc => 0x69,
            Self::F32x4Nearest => 0x6A,
            Self::I8x16Shl => 0x6B,
            Self::I8x16ShrS => 0x6C,
            Self::I8x16ShrU => 0x6D,
            Self::I8x16Add => 0x6E,
            Self::I8x16AddSatS => 0x6F,
            Self::I8x16AddSatU => 0x70,
            Self::I8x16Sub => 0x71,
            Self::I8x16SubSatS => 0x72,
            Self::I8x16SubSatU => 0x73,
            Self::F64x2Ceil => 0x74,
            Self::F64x2Floor => 0x75,
            Self::I8x16MinS => 0x76,
            Self::I8x16MinU => 0x77,
            Self::I8x16MaxS => 0x78,
            Self::I8x16MaxU => 0x79,
            Self::F64x2Trunc => 0x7A,
            Self::I8x16AvgrU => 0x7B,
            Self::I16x8ExtAddPairwiseI8x16S => 0x7C,
            Self::I16x8ExtAddPairwiseI8x16U => 0x7D,
            Self::I32x4ExtAddPairwiseI16x8S => 0x7E,
            Self::I32x4ExtAddPairwiseI16x8U => 0x7F,
            Self::I16x8Abs => 0x80,
            Self::I16x8Neg => 0x81,
            Self::I16x8Q15MulrSatS => 0x82,
            Self::I16x8AllTrue => 0x83,
            Self::I16x8Bitmask => 0x84,
            Self::I16x8NarrowI32x4S => 0x85,
            Self::I16x8NarrowI32x4U => 0x86,
            Self::I16x8ExtendLowI8x16S => 0x87,
            Self::I16x8ExtendHighI8x16S => 0x88,
            Self::I16x8ExtendLowI8x16U => 0x89,
            Self::I16x8ExtendHighI8x16U => 0x8A,
            Self::I16x8Shl => 0x8B,
            Self::I16x8ShrS => 0x8C,
            Self::I16x8ShrU => 0x8D,
            Self::I16x8Add => 0x8E,
            Self::I16x8AddSatS => 0x8F,
            Self::I16x8AddSatU => 0x90,
            Self::I16x8Sub => 0x91,
            Self::I16x8SubSatS => 0x92,
            Self::I16x8SubSatU => 0x93,
            Self::F64x2Nearest => 0x94,
            Self::I16x8Mul => 0x95,
            Self::I16x8MinS => 0x96,
            Self::I16x8MinU => 0x97,
            Self::I16x8MaxS => 0x98,
            Self::I16x8MaxU => 0x99,
            Self::I16x8AvgrU => 0x9B,
            Self::I16x8ExtMulLowI8x16S => 0x9C,
            Self::I16x8ExtMulHighI8x16S => 0x9D,
            Self::I16x8ExtMulLowI8x16U => 0x9E,
            Self::I16x8ExtMulHighI8x16U => 0x9F,
            Self::I32x4Abs => 0xA0,
            Self::I32x4Neg => 0xA1,
            Self::I32x4AllTrue => 0xA3,
            Self::I32x4Bitmask => 0xA4,
            Self::I32x4ExtendLowI16x8S => 0xA7,
            Self::I32x4ExtendHighI16x8S => 0xA8,
            Self::I32x4ExtendLowI16x8U => 0xA9,
            Self::I32x4ExtendHighI16x8U => 0xAA,
            Self::I32x4Shl => 0xAB,
            Self::I32x4ShrS => 0xAC,
            Self::I32x4ShrU => 0xAD,
            Self::I32x4Add => 0xAE,
            Self::I32x4Sub => 0xB1,
            Self::I32x4Mul => 0xB5,
            Self::I32x4MinS => 0xB6,
            Self::I32x4MinU => 0xB7,
            Self::I32x4MaxS => 0xB8,
            Self::I32x4MaxU => 0xB9,
            Self::I32x4DotI16x8S => 0xBA,
            Self::I32x4ExtMulLowI16x8S => 0xBC,
            Self::I32x4ExtMulHighI16x8S => 0xBD,
            Self::I32x4ExtMulLowI16x8U => 0xBE,
            Self::I32x4ExtMulHighI16x8U => 0xBF,
            Self::I64x2Abs => 0xC0,
            Self::I64x2Neg => 0xC1,
            Self::I64x2AllTrue => 0xC3,
            Self::I64x2Bitmask => 0xC4,
            Self::I64x2ExtendLowI32x4S => 0xC7,
            Self::I64x2ExtendHighI32x4S => 0xC8,
            Self::I64x2ExtendLowI32x4U => 0xC9,
            Self::I64x2ExtendHighI32x4U => 0xCA,
            Self::I64x2Shl => 0xCB,
            Self::I64x2ShrS => 0xCC,
            Self::I64x2ShrU => 0xCD,
            Self::I64x2Add => 0xCE,
            Self::I64x2Sub => 0xD1,
            Self::I64x2Mul => 0xD5,
            Self::I64x2Eq => 0xD6,
            Self::I64x2Ne => 0xD7,
            Self::I64x2LtS => 0xD8,
            Self::I64x2GtS => 0xD9,
            Self::I64x2LeS => 0xDA,
            Self::I64x2GeS => 0xDB,
            Self::I64x2ExtMulLowI32x4S => 0xDC,
            Self::I64x2ExtMulHighI32x4S => 0xDD,
            Self::I64x2ExtMulLowI32x4U => 0xDE,
            Self::I64x2ExtMulHighI32x4U => 0xDF,
            Self::F32x4Abs => 0xE0,
            Self::F32x4Neg => 0xE1,
            Self::F32x4Sqrt => 0xE3,
            Self::F32x4Add => 0xE4,
            Self::F32x4Sub => 0xE5,
            Self::F32x4Mul => 0xE6,
            Self::F32x4Div => 0xE7,
            Self::F32x4Min => 0xE8,
            Self::F32x4Max => 0xE9,
            Self::F32x4PMin => 0xEA,
            Self::F32x4PMax => 0xEB,
            Self::F64x2Abs => 0xEC,
            Self::F64x2Neg => 0xED,
            Self::F64x2Sqrt => 0xEF,
            Self::F64x2Add => 0xF0,
            Self::F64x2Sub => 0xF1,
            Self::F64x2Mul => 0xF2,
            Self::F64x2Div => 0xF3,
            Self::F64x2Min => 0xF4,
            Self::F64x2Max => 0xF5,
            Self::F64x2PMin => 0xF6,
            Self::F64x2PMax => 0xF7,
            Self::I32x4TruncSatF32x4S => 0xF8,
            Self::I32x4TruncSatF32x4U => 0xF9,
            Self::F32x4ConvertI32x4S => 0xFA,
            Self::F32x4ConvertI32x4U => 0xFB,
            Self::I32x4TruncSatF64x2SZero => 0xFC,
            Self::I32x4TruncSatF64x2UZero => 0xFD,
            Self::F64x2ConvertLowI32x4S => 0xFE,
            Self::F64x2ConvertLowI32x4U => 0xFF,
            Self::F32x4DemoteF64x2Zero => 0x5E,
            Self::F64x2PromoteLowF32x4 => 0x5F,
            Self::I8x16RelaxedSwizzle => 0x100,
            Self::I32x4RelaxedTruncF32x4S => 0x101,
            Self::I32x4RelaxedTruncF32x4U => 0x102,
            Self::I32x4RelaxedTruncF64x2SZero => 0x103,
            Self::I32x4RelaxedTruncF64x2UZero => 0x104,
            Self::F32x4RelaxedMadd => 0x105,
            Self::F32x4RelaxedNmadd => 0x106,
            Self::F64x2RelaxedMadd => 0x107,
            Self::F64x2RelaxedNmadd => 0x108,
            Self::I8x16RelaxedLaneselect => 0x109,
            Self::I16x8RelaxedLaneselect => 0x10A,
            Self::I32x4RelaxedLaneselect => 0x10B,
            Self::I64x2RelaxedLaneselect => 0x10C,
            Self::F32x4RelaxedMin => 0x10D,
            Self::F32x4RelaxedMax => 0x10E,
            Self::F64x2RelaxedMin => 0x10F,
            Self::F64x2RelaxedMax => 0x110,
            Self::I16x8RelaxedQ15MulrS => 0x111,
            Self::I16x8RelaxedDotI8x16I7x16S => 0x112,
            Self::I32x4RelaxedDotI8x16I7x16AddS => 0x113,
        }
    }

    /// Decodes a `SimdOp` from its `0xFD` numeric opcode and immediate payload bytes.
    /// Returns `(op, bytes_consumed)`.
    pub fn from_opcode(opcode: u32, payload: &[u8]) -> Result<(Self, usize), SimdError> {
        let take_lane = |shape: LaneShape| -> Result<(u8, usize), SimdError> {
            let lane = *payload.first().ok_or(SimdError::TruncatedImmediate {
                opcode,
                expected_bytes: 1,
            })?;
            shape.check_lane(lane)?;
            Ok((lane, 1))
        };
        match opcode {
            0x0C => {
                if payload.len() < 16 {
                    return Err(SimdError::TruncatedImmediate {
                        opcode,
                        expected_bytes: 16,
                    });
                }
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(&payload[..16]);
                Ok((Self::V128Const(V128::from_bytes(bytes)), 16))
            }
            0x0D => {
                if payload.len() < 16 {
                    return Err(SimdError::TruncatedImmediate {
                        opcode,
                        expected_bytes: 16,
                    });
                }
                let mut lanes = [0u8; 16];
                for (pos, &lane) in payload[..16].iter().enumerate() {
                    if lane >= 32 {
                        return Err(SimdError::InvalidShuffleLane {
                            position: pos,
                            lane,
                        });
                    }
                    lanes[pos] = lane;
                }
                Ok((Self::I8x16Shuffle(lanes), 16))
            }
            0x0E => Ok((Self::I8x16Swizzle, 0)),
            0x0F => Ok((Self::I8x16Splat, 0)),
            0x10 => Ok((Self::I16x8Splat, 0)),
            0x11 => Ok((Self::I32x4Splat, 0)),
            0x12 => Ok((Self::I64x2Splat, 0)),
            0x13 => Ok((Self::F32x4Splat, 0)),
            0x14 => Ok((Self::F64x2Splat, 0)),
            0x15 => {
                let (l, n) = take_lane(LaneShape::I8x16)?;
                Ok((Self::I8x16ExtractLaneS(l), n))
            }
            0x16 => {
                let (l, n) = take_lane(LaneShape::I8x16)?;
                Ok((Self::I8x16ExtractLaneU(l), n))
            }
            0x17 => {
                let (l, n) = take_lane(LaneShape::I8x16)?;
                Ok((Self::I8x16ReplaceLane(l), n))
            }
            0x18 => {
                let (l, n) = take_lane(LaneShape::I16x8)?;
                Ok((Self::I16x8ExtractLaneS(l), n))
            }
            0x19 => {
                let (l, n) = take_lane(LaneShape::I16x8)?;
                Ok((Self::I16x8ExtractLaneU(l), n))
            }
            0x1A => {
                let (l, n) = take_lane(LaneShape::I16x8)?;
                Ok((Self::I16x8ReplaceLane(l), n))
            }
            0x1B => {
                let (l, n) = take_lane(LaneShape::I32x4)?;
                Ok((Self::I32x4ExtractLane(l), n))
            }
            0x1C => {
                let (l, n) = take_lane(LaneShape::I32x4)?;
                Ok((Self::I32x4ReplaceLane(l), n))
            }
            0x1D => {
                let (l, n) = take_lane(LaneShape::I64x2)?;
                Ok((Self::I64x2ExtractLane(l), n))
            }
            0x1E => {
                let (l, n) = take_lane(LaneShape::I64x2)?;
                Ok((Self::I64x2ReplaceLane(l), n))
            }
            0x1F => {
                let (l, n) = take_lane(LaneShape::F32x4)?;
                Ok((Self::F32x4ExtractLane(l), n))
            }
            0x20 => {
                let (l, n) = take_lane(LaneShape::F32x4)?;
                Ok((Self::F32x4ReplaceLane(l), n))
            }
            0x21 => {
                let (l, n) = take_lane(LaneShape::F64x2)?;
                Ok((Self::F64x2ExtractLane(l), n))
            }
            0x22 => {
                let (l, n) = take_lane(LaneShape::F64x2)?;
                Ok((Self::F64x2ReplaceLane(l), n))
            }
            0x23 => Ok((Self::I8x16Eq, 0)),
            0x24 => Ok((Self::I8x16Ne, 0)),
            0x25 => Ok((Self::I8x16LtS, 0)),
            0x26 => Ok((Self::I8x16LtU, 0)),
            0x27 => Ok((Self::I8x16GtS, 0)),
            0x28 => Ok((Self::I8x16GtU, 0)),
            0x29 => Ok((Self::I8x16LeS, 0)),
            0x2A => Ok((Self::I8x16LeU, 0)),
            0x2B => Ok((Self::I8x16GeS, 0)),
            0x2C => Ok((Self::I8x16GeU, 0)),
            0x2D => Ok((Self::I16x8Eq, 0)),
            0x2E => Ok((Self::I16x8Ne, 0)),
            0x2F => Ok((Self::I16x8LtS, 0)),
            0x30 => Ok((Self::I16x8LtU, 0)),
            0x31 => Ok((Self::I16x8GtS, 0)),
            0x32 => Ok((Self::I16x8GtU, 0)),
            0x33 => Ok((Self::I16x8LeS, 0)),
            0x34 => Ok((Self::I16x8LeU, 0)),
            0x35 => Ok((Self::I16x8GeS, 0)),
            0x36 => Ok((Self::I16x8GeU, 0)),
            0x37 => Ok((Self::I32x4Eq, 0)),
            0x38 => Ok((Self::I32x4Ne, 0)),
            0x39 => Ok((Self::I32x4LtS, 0)),
            0x3A => Ok((Self::I32x4LtU, 0)),
            0x3B => Ok((Self::I32x4GtS, 0)),
            0x3C => Ok((Self::I32x4GtU, 0)),
            0x3D => Ok((Self::I32x4LeS, 0)),
            0x3E => Ok((Self::I32x4LeU, 0)),
            0x3F => Ok((Self::I32x4GeS, 0)),
            0x40 => Ok((Self::I32x4GeU, 0)),
            0x41 => Ok((Self::F32x4Eq, 0)),
            0x42 => Ok((Self::F32x4Ne, 0)),
            0x43 => Ok((Self::F32x4Lt, 0)),
            0x44 => Ok((Self::F32x4Gt, 0)),
            0x45 => Ok((Self::F32x4Le, 0)),
            0x46 => Ok((Self::F32x4Ge, 0)),
            0x47 => Ok((Self::F64x2Eq, 0)),
            0x48 => Ok((Self::F64x2Ne, 0)),
            0x49 => Ok((Self::F64x2Lt, 0)),
            0x4A => Ok((Self::F64x2Gt, 0)),
            0x4B => Ok((Self::F64x2Le, 0)),
            0x4C => Ok((Self::F64x2Ge, 0)),
            0x4D => Ok((Self::V128Not, 0)),
            0x4E => Ok((Self::V128And, 0)),
            0x4F => Ok((Self::V128AndNot, 0)),
            0x50 => Ok((Self::V128Or, 0)),
            0x51 => Ok((Self::V128Xor, 0)),
            0x52 => Ok((Self::V128Bitselect, 0)),
            0x53 => Ok((Self::V128AnyTrue, 0)),
            0x5E => Ok((Self::F32x4DemoteF64x2Zero, 0)),
            0x5F => Ok((Self::F64x2PromoteLowF32x4, 0)),
            0x60 => Ok((Self::I8x16Abs, 0)),
            0x61 => Ok((Self::I8x16Neg, 0)),
            0x62 => Ok((Self::I8x16Popcnt, 0)),
            0x63 => Ok((Self::I8x16AllTrue, 0)),
            0x64 => Ok((Self::I8x16Bitmask, 0)),
            0x65 => Ok((Self::I8x16NarrowI16x8S, 0)),
            0x66 => Ok((Self::I8x16NarrowI16x8U, 0)),
            0x67 => Ok((Self::F32x4Ceil, 0)),
            0x68 => Ok((Self::F32x4Floor, 0)),
            0x69 => Ok((Self::F32x4Trunc, 0)),
            0x6A => Ok((Self::F32x4Nearest, 0)),
            0x6B => Ok((Self::I8x16Shl, 0)),
            0x6C => Ok((Self::I8x16ShrS, 0)),
            0x6D => Ok((Self::I8x16ShrU, 0)),
            0x6E => Ok((Self::I8x16Add, 0)),
            0x6F => Ok((Self::I8x16AddSatS, 0)),
            0x70 => Ok((Self::I8x16AddSatU, 0)),
            0x71 => Ok((Self::I8x16Sub, 0)),
            0x72 => Ok((Self::I8x16SubSatS, 0)),
            0x73 => Ok((Self::I8x16SubSatU, 0)),
            0x74 => Ok((Self::F64x2Ceil, 0)),
            0x75 => Ok((Self::F64x2Floor, 0)),
            0x76 => Ok((Self::I8x16MinS, 0)),
            0x77 => Ok((Self::I8x16MinU, 0)),
            0x78 => Ok((Self::I8x16MaxS, 0)),
            0x79 => Ok((Self::I8x16MaxU, 0)),
            0x7A => Ok((Self::F64x2Trunc, 0)),
            0x7B => Ok((Self::I8x16AvgrU, 0)),
            0x7C => Ok((Self::I16x8ExtAddPairwiseI8x16S, 0)),
            0x7D => Ok((Self::I16x8ExtAddPairwiseI8x16U, 0)),
            0x7E => Ok((Self::I32x4ExtAddPairwiseI16x8S, 0)),
            0x7F => Ok((Self::I32x4ExtAddPairwiseI16x8U, 0)),
            0x80 => Ok((Self::I16x8Abs, 0)),
            0x81 => Ok((Self::I16x8Neg, 0)),
            0x82 => Ok((Self::I16x8Q15MulrSatS, 0)),
            0x83 => Ok((Self::I16x8AllTrue, 0)),
            0x84 => Ok((Self::I16x8Bitmask, 0)),
            0x85 => Ok((Self::I16x8NarrowI32x4S, 0)),
            0x86 => Ok((Self::I16x8NarrowI32x4U, 0)),
            0x87 => Ok((Self::I16x8ExtendLowI8x16S, 0)),
            0x88 => Ok((Self::I16x8ExtendHighI8x16S, 0)),
            0x89 => Ok((Self::I16x8ExtendLowI8x16U, 0)),
            0x8A => Ok((Self::I16x8ExtendHighI8x16U, 0)),
            0x8B => Ok((Self::I16x8Shl, 0)),
            0x8C => Ok((Self::I16x8ShrS, 0)),
            0x8D => Ok((Self::I16x8ShrU, 0)),
            0x8E => Ok((Self::I16x8Add, 0)),
            0x8F => Ok((Self::I16x8AddSatS, 0)),
            0x90 => Ok((Self::I16x8AddSatU, 0)),
            0x91 => Ok((Self::I16x8Sub, 0)),
            0x92 => Ok((Self::I16x8SubSatS, 0)),
            0x93 => Ok((Self::I16x8SubSatU, 0)),
            0x94 => Ok((Self::F64x2Nearest, 0)),
            0x95 => Ok((Self::I16x8Mul, 0)),
            0x96 => Ok((Self::I16x8MinS, 0)),
            0x97 => Ok((Self::I16x8MinU, 0)),
            0x98 => Ok((Self::I16x8MaxS, 0)),
            0x99 => Ok((Self::I16x8MaxU, 0)),
            0x9B => Ok((Self::I16x8AvgrU, 0)),
            0x9C => Ok((Self::I16x8ExtMulLowI8x16S, 0)),
            0x9D => Ok((Self::I16x8ExtMulHighI8x16S, 0)),
            0x9E => Ok((Self::I16x8ExtMulLowI8x16U, 0)),
            0x9F => Ok((Self::I16x8ExtMulHighI8x16U, 0)),
            0xA0 => Ok((Self::I32x4Abs, 0)),
            0xA1 => Ok((Self::I32x4Neg, 0)),
            0xA3 => Ok((Self::I32x4AllTrue, 0)),
            0xA4 => Ok((Self::I32x4Bitmask, 0)),
            0xA7 => Ok((Self::I32x4ExtendLowI16x8S, 0)),
            0xA8 => Ok((Self::I32x4ExtendHighI16x8S, 0)),
            0xA9 => Ok((Self::I32x4ExtendLowI16x8U, 0)),
            0xAA => Ok((Self::I32x4ExtendHighI16x8U, 0)),
            0xAB => Ok((Self::I32x4Shl, 0)),
            0xAC => Ok((Self::I32x4ShrS, 0)),
            0xAD => Ok((Self::I32x4ShrU, 0)),
            0xAE => Ok((Self::I32x4Add, 0)),
            0xB1 => Ok((Self::I32x4Sub, 0)),
            0xB5 => Ok((Self::I32x4Mul, 0)),
            0xB6 => Ok((Self::I32x4MinS, 0)),
            0xB7 => Ok((Self::I32x4MinU, 0)),
            0xB8 => Ok((Self::I32x4MaxS, 0)),
            0xB9 => Ok((Self::I32x4MaxU, 0)),
            0xBA => Ok((Self::I32x4DotI16x8S, 0)),
            0xBC => Ok((Self::I32x4ExtMulLowI16x8S, 0)),
            0xBD => Ok((Self::I32x4ExtMulHighI16x8S, 0)),
            0xBE => Ok((Self::I32x4ExtMulLowI16x8U, 0)),
            0xBF => Ok((Self::I32x4ExtMulHighI16x8U, 0)),
            0xC0 => Ok((Self::I64x2Abs, 0)),
            0xC1 => Ok((Self::I64x2Neg, 0)),
            0xC3 => Ok((Self::I64x2AllTrue, 0)),
            0xC4 => Ok((Self::I64x2Bitmask, 0)),
            0xC7 => Ok((Self::I64x2ExtendLowI32x4S, 0)),
            0xC8 => Ok((Self::I64x2ExtendHighI32x4S, 0)),
            0xC9 => Ok((Self::I64x2ExtendLowI32x4U, 0)),
            0xCA => Ok((Self::I64x2ExtendHighI32x4U, 0)),
            0xCB => Ok((Self::I64x2Shl, 0)),
            0xCC => Ok((Self::I64x2ShrS, 0)),
            0xCD => Ok((Self::I64x2ShrU, 0)),
            0xCE => Ok((Self::I64x2Add, 0)),
            0xD1 => Ok((Self::I64x2Sub, 0)),
            0xD5 => Ok((Self::I64x2Mul, 0)),
            0xD6 => Ok((Self::I64x2Eq, 0)),
            0xD7 => Ok((Self::I64x2Ne, 0)),
            0xD8 => Ok((Self::I64x2LtS, 0)),
            0xD9 => Ok((Self::I64x2GtS, 0)),
            0xDA => Ok((Self::I64x2LeS, 0)),
            0xDB => Ok((Self::I64x2GeS, 0)),
            0xDC => Ok((Self::I64x2ExtMulLowI32x4S, 0)),
            0xDD => Ok((Self::I64x2ExtMulHighI32x4S, 0)),
            0xDE => Ok((Self::I64x2ExtMulLowI32x4U, 0)),
            0xDF => Ok((Self::I64x2ExtMulHighI32x4U, 0)),
            0xE0 => Ok((Self::F32x4Abs, 0)),
            0xE1 => Ok((Self::F32x4Neg, 0)),
            0xE3 => Ok((Self::F32x4Sqrt, 0)),
            0xE4 => Ok((Self::F32x4Add, 0)),
            0xE5 => Ok((Self::F32x4Sub, 0)),
            0xE6 => Ok((Self::F32x4Mul, 0)),
            0xE7 => Ok((Self::F32x4Div, 0)),
            0xE8 => Ok((Self::F32x4Min, 0)),
            0xE9 => Ok((Self::F32x4Max, 0)),
            0xEA => Ok((Self::F32x4PMin, 0)),
            0xEB => Ok((Self::F32x4PMax, 0)),
            0xEC => Ok((Self::F64x2Abs, 0)),
            0xED => Ok((Self::F64x2Neg, 0)),
            0xEF => Ok((Self::F64x2Sqrt, 0)),
            0xF0 => Ok((Self::F64x2Add, 0)),
            0xF1 => Ok((Self::F64x2Sub, 0)),
            0xF2 => Ok((Self::F64x2Mul, 0)),
            0xF3 => Ok((Self::F64x2Div, 0)),
            0xF4 => Ok((Self::F64x2Min, 0)),
            0xF5 => Ok((Self::F64x2Max, 0)),
            0xF6 => Ok((Self::F64x2PMin, 0)),
            0xF7 => Ok((Self::F64x2PMax, 0)),
            0xF8 => Ok((Self::I32x4TruncSatF32x4S, 0)),
            0xF9 => Ok((Self::I32x4TruncSatF32x4U, 0)),
            0xFA => Ok((Self::F32x4ConvertI32x4S, 0)),
            0xFB => Ok((Self::F32x4ConvertI32x4U, 0)),
            0xFC => Ok((Self::I32x4TruncSatF64x2SZero, 0)),
            0xFD => Ok((Self::I32x4TruncSatF64x2UZero, 0)),
            0xFE => Ok((Self::F64x2ConvertLowI32x4S, 0)),
            0xFF => Ok((Self::F64x2ConvertLowI32x4U, 0)),
            0x100 => Ok((Self::I8x16RelaxedSwizzle, 0)),
            0x101 => Ok((Self::I32x4RelaxedTruncF32x4S, 0)),
            0x102 => Ok((Self::I32x4RelaxedTruncF32x4U, 0)),
            0x103 => Ok((Self::I32x4RelaxedTruncF64x2SZero, 0)),
            0x104 => Ok((Self::I32x4RelaxedTruncF64x2UZero, 0)),
            0x105 => Ok((Self::F32x4RelaxedMadd, 0)),
            0x106 => Ok((Self::F32x4RelaxedNmadd, 0)),
            0x107 => Ok((Self::F64x2RelaxedMadd, 0)),
            0x108 => Ok((Self::F64x2RelaxedNmadd, 0)),
            0x109 => Ok((Self::I8x16RelaxedLaneselect, 0)),
            0x10A => Ok((Self::I16x8RelaxedLaneselect, 0)),
            0x10B => Ok((Self::I32x4RelaxedLaneselect, 0)),
            0x10C => Ok((Self::I64x2RelaxedLaneselect, 0)),
            0x10D => Ok((Self::F32x4RelaxedMin, 0)),
            0x10E => Ok((Self::F32x4RelaxedMax, 0)),
            0x10F => Ok((Self::F64x2RelaxedMin, 0)),
            0x110 => Ok((Self::F64x2RelaxedMax, 0)),
            0x111 => Ok((Self::I16x8RelaxedQ15MulrS, 0)),
            0x112 => Ok((Self::I16x8RelaxedDotI8x16I7x16S, 0)),
            0x113 => Ok((Self::I32x4RelaxedDotI8x16I7x16AddS, 0)),
            _ => Err(SimdError::UnknownOpcode { opcode }),
        }
    }

    /// Returns the WAT mnemonic for this SIMD instruction.
    pub const fn mnemonic(&self) -> &'static str {
        match self {
            Self::V128Const(_) => "v128.const",
            Self::I8x16Shuffle(_) => "i8x16.shuffle",
            Self::I8x16Swizzle => "i8x16.swizzle",
            Self::I8x16Splat => "i8x16.splat",
            Self::I16x8Splat => "i16x8.splat",
            Self::I32x4Splat => "i32x4.splat",
            Self::I64x2Splat => "i64x2.splat",
            Self::F32x4Splat => "f32x4.splat",
            Self::F64x2Splat => "f64x2.splat",
            Self::I8x16ExtractLaneS(_) => "i8x16.extract_lane_s",
            Self::I8x16ExtractLaneU(_) => "i8x16.extract_lane_u",
            Self::I8x16ReplaceLane(_) => "i8x16.replace_lane",
            Self::I16x8ExtractLaneS(_) => "i16x8.extract_lane_s",
            Self::I16x8ExtractLaneU(_) => "i16x8.extract_lane_u",
            Self::I16x8ReplaceLane(_) => "i16x8.replace_lane",
            Self::I32x4ExtractLane(_) => "i32x4.extract_lane",
            Self::I32x4ReplaceLane(_) => "i32x4.replace_lane",
            Self::I64x2ExtractLane(_) => "i64x2.extract_lane",
            Self::I64x2ReplaceLane(_) => "i64x2.replace_lane",
            Self::F32x4ExtractLane(_) => "f32x4.extract_lane",
            Self::F32x4ReplaceLane(_) => "f32x4.replace_lane",
            Self::F64x2ExtractLane(_) => "f64x2.extract_lane",
            Self::F64x2ReplaceLane(_) => "f64x2.replace_lane",
            Self::I8x16Eq => "i8x16.eq",
            Self::I8x16Ne => "i8x16.ne",
            Self::I8x16LtS => "i8x16.lt_s",
            Self::I8x16LtU => "i8x16.lt_u",
            Self::I8x16GtS => "i8x16.gt_s",
            Self::I8x16GtU => "i8x16.gt_u",
            Self::I8x16LeS => "i8x16.le_s",
            Self::I8x16LeU => "i8x16.le_u",
            Self::I8x16GeS => "i8x16.ge_s",
            Self::I8x16GeU => "i8x16.ge_u",
            Self::I16x8Eq => "i16x8.eq",
            Self::I16x8Ne => "i16x8.ne",
            Self::I16x8LtS => "i16x8.lt_s",
            Self::I16x8LtU => "i16x8.lt_u",
            Self::I16x8GtS => "i16x8.gt_s",
            Self::I16x8GtU => "i16x8.gt_u",
            Self::I16x8LeS => "i16x8.le_s",
            Self::I16x8LeU => "i16x8.le_u",
            Self::I16x8GeS => "i16x8.ge_s",
            Self::I16x8GeU => "i16x8.ge_u",
            Self::I32x4Eq => "i32x4.eq",
            Self::I32x4Ne => "i32x4.ne",
            Self::I32x4LtS => "i32x4.lt_s",
            Self::I32x4LtU => "i32x4.lt_u",
            Self::I32x4GtS => "i32x4.gt_s",
            Self::I32x4GtU => "i32x4.gt_u",
            Self::I32x4LeS => "i32x4.le_s",
            Self::I32x4LeU => "i32x4.le_u",
            Self::I32x4GeS => "i32x4.ge_s",
            Self::I32x4GeU => "i32x4.ge_u",
            Self::I64x2Eq => "i64x2.eq",
            Self::I64x2Ne => "i64x2.ne",
            Self::I64x2LtS => "i64x2.lt_s",
            Self::I64x2GtS => "i64x2.gt_s",
            Self::I64x2LeS => "i64x2.le_s",
            Self::I64x2GeS => "i64x2.ge_s",
            Self::F32x4Eq => "f32x4.eq",
            Self::F32x4Ne => "f32x4.ne",
            Self::F32x4Lt => "f32x4.lt",
            Self::F32x4Gt => "f32x4.gt",
            Self::F32x4Le => "f32x4.le",
            Self::F32x4Ge => "f32x4.ge",
            Self::F64x2Eq => "f64x2.eq",
            Self::F64x2Ne => "f64x2.ne",
            Self::F64x2Lt => "f64x2.lt",
            Self::F64x2Gt => "f64x2.gt",
            Self::F64x2Le => "f64x2.le",
            Self::F64x2Ge => "f64x2.ge",
            Self::V128Not => "v128.not",
            Self::V128And => "v128.and",
            Self::V128AndNot => "v128.andnot",
            Self::V128Or => "v128.or",
            Self::V128Xor => "v128.xor",
            Self::V128Bitselect => "v128.bitselect",
            Self::V128AnyTrue => "v128.any_true",
            Self::I8x16Abs => "i8x16.abs",
            Self::I8x16Neg => "i8x16.neg",
            Self::I8x16Popcnt => "i8x16.popcnt",
            Self::I8x16AllTrue => "i8x16.all_true",
            Self::I8x16Bitmask => "i8x16.bitmask",
            Self::I8x16NarrowI16x8S => "i8x16.narrow_i16x8_s",
            Self::I8x16NarrowI16x8U => "i8x16.narrow_i16x8_u",
            Self::I8x16Shl => "i8x16.shl",
            Self::I8x16ShrS => "i8x16.shr_s",
            Self::I8x16ShrU => "i8x16.shr_u",
            Self::I8x16Add => "i8x16.add",
            Self::I8x16AddSatS => "i8x16.add_sat_s",
            Self::I8x16AddSatU => "i8x16.add_sat_u",
            Self::I8x16Sub => "i8x16.sub",
            Self::I8x16SubSatS => "i8x16.sub_sat_s",
            Self::I8x16SubSatU => "i8x16.sub_sat_u",
            Self::I8x16MinS => "i8x16.min_s",
            Self::I8x16MinU => "i8x16.min_u",
            Self::I8x16MaxS => "i8x16.max_s",
            Self::I8x16MaxU => "i8x16.max_u",
            Self::I8x16AvgrU => "i8x16.avgr_u",
            Self::I16x8ExtAddPairwiseI8x16S => "i16x8.extadd_pairwise_i8x16_s",
            Self::I16x8ExtAddPairwiseI8x16U => "i16x8.extadd_pairwise_i8x16_u",
            Self::I16x8Abs => "i16x8.abs",
            Self::I16x8Neg => "i16x8.neg",
            Self::I16x8Q15MulrSatS => "i16x8.q15mulr_sat_s",
            Self::I16x8AllTrue => "i16x8.all_true",
            Self::I16x8Bitmask => "i16x8.bitmask",
            Self::I16x8NarrowI32x4S => "i16x8.narrow_i32x4_s",
            Self::I16x8NarrowI32x4U => "i16x8.narrow_i32x4_u",
            Self::I16x8ExtendLowI8x16S => "i16x8.extend_low_i8x16_s",
            Self::I16x8ExtendHighI8x16S => "i16x8.extend_high_i8x16_s",
            Self::I16x8ExtendLowI8x16U => "i16x8.extend_low_i8x16_u",
            Self::I16x8ExtendHighI8x16U => "i16x8.extend_high_i8x16_u",
            Self::I16x8Shl => "i16x8.shl",
            Self::I16x8ShrS => "i16x8.shr_s",
            Self::I16x8ShrU => "i16x8.shr_u",
            Self::I16x8Add => "i16x8.add",
            Self::I16x8AddSatS => "i16x8.add_sat_s",
            Self::I16x8AddSatU => "i16x8.add_sat_u",
            Self::I16x8Sub => "i16x8.sub",
            Self::I16x8SubSatS => "i16x8.sub_sat_s",
            Self::I16x8SubSatU => "i16x8.sub_sat_u",
            Self::I16x8Mul => "i16x8.mul",
            Self::I16x8MinS => "i16x8.min_s",
            Self::I16x8MinU => "i16x8.min_u",
            Self::I16x8MaxS => "i16x8.max_s",
            Self::I16x8MaxU => "i16x8.max_u",
            Self::I16x8AvgrU => "i16x8.avgr_u",
            Self::I16x8ExtMulLowI8x16S => "i16x8.extmul_low_i8x16_s",
            Self::I16x8ExtMulHighI8x16S => "i16x8.extmul_high_i8x16_s",
            Self::I16x8ExtMulLowI8x16U => "i16x8.extmul_low_i8x16_u",
            Self::I16x8ExtMulHighI8x16U => "i16x8.extmul_high_i8x16_u",
            Self::I32x4ExtAddPairwiseI16x8S => "i32x4.extadd_pairwise_i16x8_s",
            Self::I32x4ExtAddPairwiseI16x8U => "i32x4.extadd_pairwise_i16x8_u",
            Self::I32x4Abs => "i32x4.abs",
            Self::I32x4Neg => "i32x4.neg",
            Self::I32x4AllTrue => "i32x4.all_true",
            Self::I32x4Bitmask => "i32x4.bitmask",
            Self::I32x4ExtendLowI16x8S => "i32x4.extend_low_i16x8_s",
            Self::I32x4ExtendHighI16x8S => "i32x4.extend_high_i16x8_s",
            Self::I32x4ExtendLowI16x8U => "i32x4.extend_low_i16x8_u",
            Self::I32x4ExtendHighI16x8U => "i32x4.extend_high_i16x8_u",
            Self::I32x4Shl => "i32x4.shl",
            Self::I32x4ShrS => "i32x4.shr_s",
            Self::I32x4ShrU => "i32x4.shr_u",
            Self::I32x4Add => "i32x4.add",
            Self::I32x4Sub => "i32x4.sub",
            Self::I32x4Mul => "i32x4.mul",
            Self::I32x4MinS => "i32x4.min_s",
            Self::I32x4MinU => "i32x4.min_u",
            Self::I32x4MaxS => "i32x4.max_s",
            Self::I32x4MaxU => "i32x4.max_u",
            Self::I32x4DotI16x8S => "i32x4.dot_i16x8_s",
            Self::I32x4ExtMulLowI16x8S => "i32x4.extmul_low_i16x8_s",
            Self::I32x4ExtMulHighI16x8S => "i32x4.extmul_high_i16x8_s",
            Self::I32x4ExtMulLowI16x8U => "i32x4.extmul_low_i16x8_u",
            Self::I32x4ExtMulHighI16x8U => "i32x4.extmul_high_i16x8_u",
            Self::I64x2Abs => "i64x2.abs",
            Self::I64x2Neg => "i64x2.neg",
            Self::I64x2AllTrue => "i64x2.all_true",
            Self::I64x2Bitmask => "i64x2.bitmask",
            Self::I64x2ExtendLowI32x4S => "i64x2.extend_low_i32x4_s",
            Self::I64x2ExtendHighI32x4S => "i64x2.extend_high_i32x4_s",
            Self::I64x2ExtendLowI32x4U => "i64x2.extend_low_i32x4_u",
            Self::I64x2ExtendHighI32x4U => "i64x2.extend_high_i32x4_u",
            Self::I64x2Shl => "i64x2.shl",
            Self::I64x2ShrS => "i64x2.shr_s",
            Self::I64x2ShrU => "i64x2.shr_u",
            Self::I64x2Add => "i64x2.add",
            Self::I64x2Sub => "i64x2.sub",
            Self::I64x2Mul => "i64x2.mul",
            Self::I64x2ExtMulLowI32x4S => "i64x2.extmul_low_i32x4_s",
            Self::I64x2ExtMulHighI32x4S => "i64x2.extmul_high_i32x4_s",
            Self::I64x2ExtMulLowI32x4U => "i64x2.extmul_low_i32x4_u",
            Self::I64x2ExtMulHighI32x4U => "i64x2.extmul_high_i32x4_u",
            Self::F32x4Ceil => "f32x4.ceil",
            Self::F32x4Floor => "f32x4.floor",
            Self::F32x4Trunc => "f32x4.trunc",
            Self::F32x4Nearest => "f32x4.nearest",
            Self::F32x4Abs => "f32x4.abs",
            Self::F32x4Neg => "f32x4.neg",
            Self::F32x4Sqrt => "f32x4.sqrt",
            Self::F32x4Add => "f32x4.add",
            Self::F32x4Sub => "f32x4.sub",
            Self::F32x4Mul => "f32x4.mul",
            Self::F32x4Div => "f32x4.div",
            Self::F32x4Min => "f32x4.min",
            Self::F32x4Max => "f32x4.max",
            Self::F32x4PMin => "f32x4.pmin",
            Self::F32x4PMax => "f32x4.pmax",
            Self::F64x2Ceil => "f64x2.ceil",
            Self::F64x2Floor => "f64x2.floor",
            Self::F64x2Trunc => "f64x2.trunc",
            Self::F64x2Nearest => "f64x2.nearest",
            Self::F64x2Abs => "f64x2.abs",
            Self::F64x2Neg => "f64x2.neg",
            Self::F64x2Sqrt => "f64x2.sqrt",
            Self::F64x2Add => "f64x2.add",
            Self::F64x2Sub => "f64x2.sub",
            Self::F64x2Mul => "f64x2.mul",
            Self::F64x2Div => "f64x2.div",
            Self::F64x2Min => "f64x2.min",
            Self::F64x2Max => "f64x2.max",
            Self::F64x2PMin => "f64x2.pmin",
            Self::F64x2PMax => "f64x2.pmax",
            Self::I32x4TruncSatF32x4S => "i32x4.trunc_sat_f32x4_s",
            Self::I32x4TruncSatF32x4U => "i32x4.trunc_sat_f32x4_u",
            Self::F32x4ConvertI32x4S => "f32x4.convert_i32x4_s",
            Self::F32x4ConvertI32x4U => "f32x4.convert_i32x4_u",
            Self::I32x4TruncSatF64x2SZero => "i32x4.trunc_sat_f64x2_s_zero",
            Self::I32x4TruncSatF64x2UZero => "i32x4.trunc_sat_f64x2_u_zero",
            Self::F64x2ConvertLowI32x4S => "f64x2.convert_low_i32x4_s",
            Self::F64x2ConvertLowI32x4U => "f64x2.convert_low_i32x4_u",
            Self::F32x4DemoteF64x2Zero => "f32x4.demote_f64x2_zero",
            Self::F64x2PromoteLowF32x4 => "f64x2.promote_low_f32x4",
            Self::I8x16RelaxedSwizzle => "i8x16.relaxed_swizzle",
            Self::I32x4RelaxedTruncF32x4S => "i32x4.relaxed_trunc_f32x4_s",
            Self::I32x4RelaxedTruncF32x4U => "i32x4.relaxed_trunc_f32x4_u",
            Self::I32x4RelaxedTruncF64x2SZero => "i32x4.relaxed_trunc_f64x2_s_zero",
            Self::I32x4RelaxedTruncF64x2UZero => "i32x4.relaxed_trunc_f64x2_u_zero",
            Self::F32x4RelaxedMadd => "f32x4.relaxed_madd",
            Self::F32x4RelaxedNmadd => "f32x4.relaxed_nmadd",
            Self::F64x2RelaxedMadd => "f64x2.relaxed_madd",
            Self::F64x2RelaxedNmadd => "f64x2.relaxed_nmadd",
            Self::I8x16RelaxedLaneselect => "i8x16.relaxed_laneselect",
            Self::I16x8RelaxedLaneselect => "i16x8.relaxed_laneselect",
            Self::I32x4RelaxedLaneselect => "i32x4.relaxed_laneselect",
            Self::I64x2RelaxedLaneselect => "i64x2.relaxed_laneselect",
            Self::F32x4RelaxedMin => "f32x4.relaxed_min",
            Self::F32x4RelaxedMax => "f32x4.relaxed_max",
            Self::F64x2RelaxedMin => "f64x2.relaxed_min",
            Self::F64x2RelaxedMax => "f64x2.relaxed_max",
            Self::I16x8RelaxedQ15MulrS => "i16x8.relaxed_q15mulr_s",
            Self::I16x8RelaxedDotI8x16I7x16S => "i16x8.relaxed_dot_i8x16_i7x16_s",
            Self::I32x4RelaxedDotI8x16I7x16AddS => "i32x4.relaxed_dot_i8x16_i7x16_add_s",
        }
    }

    /// Returns the primary lane shape of the instruction, or `None` for shape-agnostic `v128` bit ops.
    pub const fn lane_shape(&self) -> Option<LaneShape> {
        match self {
            Self::V128Const(_)
            | Self::V128Not
            | Self::V128And
            | Self::V128AndNot
            | Self::V128Or
            | Self::V128Xor
            | Self::V128Bitselect
            | Self::V128AnyTrue => None,

            Self::I8x16Shuffle(_)
            | Self::I8x16Swizzle
            | Self::I8x16Splat
            | Self::I8x16ExtractLaneS(_)
            | Self::I8x16ExtractLaneU(_)
            | Self::I8x16ReplaceLane(_)
            | Self::I8x16Eq
            | Self::I8x16Ne
            | Self::I8x16LtS
            | Self::I8x16LtU
            | Self::I8x16GtS
            | Self::I8x16GtU
            | Self::I8x16LeS
            | Self::I8x16LeU
            | Self::I8x16GeS
            | Self::I8x16GeU
            | Self::I8x16Abs
            | Self::I8x16Neg
            | Self::I8x16Popcnt
            | Self::I8x16AllTrue
            | Self::I8x16Bitmask
            | Self::I8x16NarrowI16x8S
            | Self::I8x16NarrowI16x8U
            | Self::I8x16Shl
            | Self::I8x16ShrS
            | Self::I8x16ShrU
            | Self::I8x16Add
            | Self::I8x16AddSatS
            | Self::I8x16AddSatU
            | Self::I8x16Sub
            | Self::I8x16SubSatS
            | Self::I8x16SubSatU
            | Self::I8x16MinS
            | Self::I8x16MinU
            | Self::I8x16MaxS
            | Self::I8x16MaxU
            | Self::I8x16AvgrU
            | Self::I8x16RelaxedSwizzle
            | Self::I8x16RelaxedLaneselect => Some(LaneShape::I8x16),

            Self::I16x8Splat
            | Self::I16x8ExtractLaneS(_)
            | Self::I16x8ExtractLaneU(_)
            | Self::I16x8ReplaceLane(_)
            | Self::I16x8Eq
            | Self::I16x8Ne
            | Self::I16x8LtS
            | Self::I16x8LtU
            | Self::I16x8GtS
            | Self::I16x8GtU
            | Self::I16x8LeS
            | Self::I16x8LeU
            | Self::I16x8GeS
            | Self::I16x8GeU
            | Self::I16x8ExtAddPairwiseI8x16S
            | Self::I16x8ExtAddPairwiseI8x16U
            | Self::I16x8Abs
            | Self::I16x8Neg
            | Self::I16x8Q15MulrSatS
            | Self::I16x8AllTrue
            | Self::I16x8Bitmask
            | Self::I16x8NarrowI32x4S
            | Self::I16x8NarrowI32x4U
            | Self::I16x8ExtendLowI8x16S
            | Self::I16x8ExtendHighI8x16S
            | Self::I16x8ExtendLowI8x16U
            | Self::I16x8ExtendHighI8x16U
            | Self::I16x8Shl
            | Self::I16x8ShrS
            | Self::I16x8ShrU
            | Self::I16x8Add
            | Self::I16x8AddSatS
            | Self::I16x8AddSatU
            | Self::I16x8Sub
            | Self::I16x8SubSatS
            | Self::I16x8SubSatU
            | Self::I16x8Mul
            | Self::I16x8MinS
            | Self::I16x8MinU
            | Self::I16x8MaxS
            | Self::I16x8MaxU
            | Self::I16x8AvgrU
            | Self::I16x8ExtMulLowI8x16S
            | Self::I16x8ExtMulHighI8x16S
            | Self::I16x8ExtMulLowI8x16U
            | Self::I16x8ExtMulHighI8x16U
            | Self::I16x8RelaxedLaneselect
            | Self::I16x8RelaxedQ15MulrS
            | Self::I16x8RelaxedDotI8x16I7x16S => Some(LaneShape::I16x8),

            Self::I32x4Splat
            | Self::I32x4ExtractLane(_)
            | Self::I32x4ReplaceLane(_)
            | Self::I32x4Eq
            | Self::I32x4Ne
            | Self::I32x4LtS
            | Self::I32x4LtU
            | Self::I32x4GtS
            | Self::I32x4GtU
            | Self::I32x4LeS
            | Self::I32x4LeU
            | Self::I32x4GeS
            | Self::I32x4GeU
            | Self::I32x4ExtAddPairwiseI16x8S
            | Self::I32x4ExtAddPairwiseI16x8U
            | Self::I32x4Abs
            | Self::I32x4Neg
            | Self::I32x4AllTrue
            | Self::I32x4Bitmask
            | Self::I32x4ExtendLowI16x8S
            | Self::I32x4ExtendHighI16x8S
            | Self::I32x4ExtendLowI16x8U
            | Self::I32x4ExtendHighI16x8U
            | Self::I32x4Shl
            | Self::I32x4ShrS
            | Self::I32x4ShrU
            | Self::I32x4Add
            | Self::I32x4Sub
            | Self::I32x4Mul
            | Self::I32x4MinS
            | Self::I32x4MinU
            | Self::I32x4MaxS
            | Self::I32x4MaxU
            | Self::I32x4DotI16x8S
            | Self::I32x4ExtMulLowI16x8S
            | Self::I32x4ExtMulHighI16x8S
            | Self::I32x4ExtMulLowI16x8U
            | Self::I32x4ExtMulHighI16x8U
            | Self::I32x4TruncSatF32x4S
            | Self::I32x4TruncSatF32x4U
            | Self::I32x4TruncSatF64x2SZero
            | Self::I32x4TruncSatF64x2UZero
            | Self::I32x4RelaxedTruncF32x4S
            | Self::I32x4RelaxedTruncF32x4U
            | Self::I32x4RelaxedTruncF64x2SZero
            | Self::I32x4RelaxedTruncF64x2UZero
            | Self::I32x4RelaxedLaneselect
            | Self::I32x4RelaxedDotI8x16I7x16AddS => Some(LaneShape::I32x4),

            Self::I64x2Splat
            | Self::I64x2ExtractLane(_)
            | Self::I64x2ReplaceLane(_)
            | Self::I64x2Eq
            | Self::I64x2Ne
            | Self::I64x2LtS
            | Self::I64x2GtS
            | Self::I64x2LeS
            | Self::I64x2GeS
            | Self::I64x2Abs
            | Self::I64x2Neg
            | Self::I64x2AllTrue
            | Self::I64x2Bitmask
            | Self::I64x2ExtendLowI32x4S
            | Self::I64x2ExtendHighI32x4S
            | Self::I64x2ExtendLowI32x4U
            | Self::I64x2ExtendHighI32x4U
            | Self::I64x2Shl
            | Self::I64x2ShrS
            | Self::I64x2ShrU
            | Self::I64x2Add
            | Self::I64x2Sub
            | Self::I64x2Mul
            | Self::I64x2ExtMulLowI32x4S
            | Self::I64x2ExtMulHighI32x4S
            | Self::I64x2ExtMulLowI32x4U
            | Self::I64x2ExtMulHighI32x4U
            | Self::I64x2RelaxedLaneselect => Some(LaneShape::I64x2),

            Self::F32x4Splat
            | Self::F32x4ExtractLane(_)
            | Self::F32x4ReplaceLane(_)
            | Self::F32x4Eq
            | Self::F32x4Ne
            | Self::F32x4Lt
            | Self::F32x4Gt
            | Self::F32x4Le
            | Self::F32x4Ge
            | Self::F32x4Ceil
            | Self::F32x4Floor
            | Self::F32x4Trunc
            | Self::F32x4Nearest
            | Self::F32x4Abs
            | Self::F32x4Neg
            | Self::F32x4Sqrt
            | Self::F32x4Add
            | Self::F32x4Sub
            | Self::F32x4Mul
            | Self::F32x4Div
            | Self::F32x4Min
            | Self::F32x4Max
            | Self::F32x4PMin
            | Self::F32x4PMax
            | Self::F32x4ConvertI32x4S
            | Self::F32x4ConvertI32x4U
            | Self::F32x4DemoteF64x2Zero
            | Self::F32x4RelaxedMadd
            | Self::F32x4RelaxedNmadd
            | Self::F32x4RelaxedMin
            | Self::F32x4RelaxedMax => Some(LaneShape::F32x4),

            Self::F64x2Splat
            | Self::F64x2ExtractLane(_)
            | Self::F64x2ReplaceLane(_)
            | Self::F64x2Eq
            | Self::F64x2Ne
            | Self::F64x2Lt
            | Self::F64x2Gt
            | Self::F64x2Le
            | Self::F64x2Ge
            | Self::F64x2Ceil
            | Self::F64x2Floor
            | Self::F64x2Trunc
            | Self::F64x2Nearest
            | Self::F64x2Abs
            | Self::F64x2Neg
            | Self::F64x2Sqrt
            | Self::F64x2Add
            | Self::F64x2Sub
            | Self::F64x2Mul
            | Self::F64x2Div
            | Self::F64x2Min
            | Self::F64x2Max
            | Self::F64x2PMin
            | Self::F64x2PMax
            | Self::F64x2ConvertLowI32x4S
            | Self::F64x2ConvertLowI32x4U
            | Self::F64x2PromoteLowF32x4
            | Self::F64x2RelaxedMadd
            | Self::F64x2RelaxedNmadd
            | Self::F64x2RelaxedMin
            | Self::F64x2RelaxedMax => Some(LaneShape::F64x2),
        }
    }
}

/// WebAssembly canonical quiet NaN for `f32`.
const CANONICAL_NAN_F32: f32 = f32::from_bits(0x7FC0_0000);

/// WebAssembly canonical quiet NaN for `f64`.
const CANONICAL_NAN_F64: f64 = f64::from_bits(0x7FF8_0000_0000_0000);

/// WebAssembly `nearest` (IEEE-754 roundTiesToEven) for `f32`.
fn wasm_nearest_f32(x: f32) -> f32 {
    if x.is_nan() {
        return CANONICAL_NAN_F32;
    }
    if x.is_infinite() || x == 0.0 {
        return x;
    }
    let rounded = x.round_ties_even();
    if rounded == 0.0 {
        0.0_f32.copysign(x)
    } else {
        rounded
    }
}

/// WebAssembly `nearest` (IEEE-754 roundTiesToEven) for `f64`.
fn wasm_nearest_f64(x: f64) -> f64 {
    if x.is_nan() {
        return CANONICAL_NAN_F64;
    }
    if x.is_infinite() || x == 0.0 {
        return x;
    }
    let rounded = x.round_ties_even();
    if rounded == 0.0 {
        0.0_f64.copysign(x)
    } else {
        rounded
    }
}

/// WebAssembly `f32.min` (propagates NaN, prefers `-0.0` over `+0.0`).
fn wasm_f32_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        CANONICAL_NAN_F32
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else if a < b {
        a
    } else {
        b
    }
}

/// WebAssembly `f32.max` (propagates NaN, prefers `+0.0` over `-0.0`).
fn wasm_f32_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        CANONICAL_NAN_F32
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else if a > b {
        a
    } else {
        b
    }
}

/// WebAssembly `f64.min` (propagates NaN, prefers `-0.0` over `+0.0`).
fn wasm_f64_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        CANONICAL_NAN_F64
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() {
            -0.0
        } else {
            0.0
        }
    } else if a < b {
        a
    } else {
        b
    }
}

/// WebAssembly `f64.max` (propagates NaN, prefers `+0.0` over `-0.0`).
fn wasm_f64_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        CANONICAL_NAN_F64
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() {
            0.0
        } else {
            -0.0
        }
    } else if a > b {
        a
    } else {
        b
    }
}

/// WebAssembly `f32x4.pmin` (`b < a ? b : a`).
fn wasm_f32_pmin(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// WebAssembly `f32x4.pmax` (`a < b ? b : a`).
fn wasm_f32_pmax(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}

/// WebAssembly `f64x2.pmin` (`b < a ? b : a`).
fn wasm_f64_pmin(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// WebAssembly `f64x2.pmax` (`a < b ? b : a`).
fn wasm_f64_pmax(a: f64, b: f64) -> f64 {
    if a < b { b } else { a }
}

/// WebAssembly saturating `f32 -> i32`.
fn trunc_sat_f32_to_i32(x: f32) -> i32 {
    if x.is_nan() {
        0
    } else if x >= 2147483648.0_f32 {
        i32::MAX
    } else if x <= -2147483648.0_f32 {
        i32::MIN
    } else {
        x.trunc() as i32
    }
}

/// WebAssembly saturating `f32 -> u32`.
fn trunc_sat_f32_to_u32(x: f32) -> u32 {
    if x.is_nan() || x <= 0.0 {
        0
    } else if x >= 4294967296.0_f32 {
        u32::MAX
    } else {
        x.trunc() as u32
    }
}

/// WebAssembly saturating `f64 -> i32`.
fn trunc_sat_f64_to_i32(x: f64) -> i32 {
    if x.is_nan() {
        0
    } else if x >= 2147483647.0_f64 {
        i32::MAX
    } else if x <= -2147483648.0_f64 {
        i32::MIN
    } else {
        x.trunc() as i32
    }
}

/// WebAssembly saturating `f64 -> u32`.
fn trunc_sat_f64_to_u32(x: f64) -> u32 {
    if x.is_nan() || x <= 0.0 {
        0
    } else if x >= 4294967295.0_f64 {
        u32::MAX
    } else {
        x.trunc() as u32
    }
}

/// Q15 saturating rounding multiplication: `sat_i16((a * b + 0x4000) >> 15)`.
fn q15_mulr_sat_s(a: i16, b: i16) -> i16 {
    let prod = (a as i32) * (b as i32) + 0x4000;
    let shifted = prod >> 15;
    shifted.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Saturating narrow `i16 -> i8`.
fn sat_i16_to_i8(x: i16) -> i8 {
    x.clamp(i8::MIN as i16, i8::MAX as i16) as i8
}

/// Saturating narrow `i16 -> u8`.
fn sat_i16_to_u8(x: i16) -> u8 {
    x.clamp(0, u8::MAX as i16) as u8
}

/// Saturating narrow `i32 -> i16`.
fn sat_i32_to_i16(x: i32) -> i16 {
    x.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Saturating narrow `i32 -> u16`.
fn sat_i32_to_u16(x: i32) -> u16 {
    x.clamp(0, u16::MAX as i32) as u16
}

/// Execution telemetry for `SimdExecutor`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SimdStats {
    /// Total SIMD instructions executed.
    pub ops_executed: u64,
    /// Total SIMD memory operations executed.
    pub mem_ops_executed: u64,
    /// Total Relaxed SIMD instructions executed.
    pub relaxed_ops_executed: u64,
}

/// Stack-based and direct-dispatch WebAssembly 2.0 128-bit SIMD execution engine.
#[derive(Debug, Clone, Default)]
pub struct SimdExecutor {
    stack: Vec<SimdStackVal>,
    stats: SimdStats,
}

impl SimdExecutor {
    /// Creates a new SIMD executor with an empty operand stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns execution statistics.
    pub fn stats(&self) -> &SimdStats {
        &self.stats
    }

    /// Resets the operand stack and statistics.
    pub fn reset(&mut self) {
        self.stack.clear();
        self.stats = SimdStats::default();
    }

    /// Returns the current stack depth.
    pub fn stack_len(&self) -> usize {
        self.stack.len()
    }

    /// Returns an immutable slice of the operand stack.
    pub fn stack(&self) -> &[SimdStackVal] {
        &self.stack
    }

    /// Pushes a `SimdStackVal` onto the stack.
    pub fn push(&mut self, val: SimdStackVal) {
        self.stack.push(val);
    }

    /// Pushes a `V128` onto the stack.
    pub fn push_v128(&mut self, v: V128) {
        self.stack.push(SimdStackVal::V128(v));
    }

    /// Pushes an `i32` onto the stack.
    pub fn push_i32(&mut self, v: i32) {
        self.stack.push(SimdStackVal::I32(v));
    }

    /// Pushes an `i64` onto the stack.
    pub fn push_i64(&mut self, v: i64) {
        self.stack.push(SimdStackVal::I64(v));
    }

    /// Pushes an `f32` onto the stack.
    pub fn push_f32(&mut self, v: f32) {
        self.stack.push(SimdStackVal::F32(v));
    }

    /// Pushes an `f64` onto the stack.
    pub fn push_f64(&mut self, v: f64) {
        self.stack.push(SimdStackVal::F64(v));
    }

    /// Pops the top value from the stack.
    pub fn pop(&mut self) -> Option<SimdStackVal> {
        self.stack.pop()
    }

    fn pop_v128(&mut self, op: &'static str) -> Result<V128, SimdError> {
        match self.stack.pop() {
            Some(SimdStackVal::V128(v)) => Ok(v),
            Some(other) => Err(SimdError::TypeMismatch {
                op,
                expected: "v128",
                actual: other.type_name(),
            }),
            None => Err(SimdError::StackUnderflow {
                op,
                expected: 1,
                actual: 0,
            }),
        }
    }

    fn pop_i32(&mut self, op: &'static str) -> Result<i32, SimdError> {
        match self.stack.pop() {
            Some(SimdStackVal::I32(v)) => Ok(v),
            Some(other) => Err(SimdError::TypeMismatch {
                op,
                expected: "i32",
                actual: other.type_name(),
            }),
            None => Err(SimdError::StackUnderflow {
                op,
                expected: 1,
                actual: 0,
            }),
        }
    }

    fn pop_i64(&mut self, op: &'static str) -> Result<i64, SimdError> {
        match self.stack.pop() {
            Some(SimdStackVal::I64(v)) => Ok(v),
            Some(other) => Err(SimdError::TypeMismatch {
                op,
                expected: "i64",
                actual: other.type_name(),
            }),
            None => Err(SimdError::StackUnderflow {
                op,
                expected: 1,
                actual: 0,
            }),
        }
    }

    fn pop_f32(&mut self, op: &'static str) -> Result<f32, SimdError> {
        match self.stack.pop() {
            Some(SimdStackVal::F32(v)) => Ok(v),
            Some(other) => Err(SimdError::TypeMismatch {
                op,
                expected: "f32",
                actual: other.type_name(),
            }),
            None => Err(SimdError::StackUnderflow {
                op,
                expected: 1,
                actual: 0,
            }),
        }
    }

    fn pop_f64(&mut self, op: &'static str) -> Result<f64, SimdError> {
        match self.stack.pop() {
            Some(SimdStackVal::F64(v)) => Ok(v),
            Some(other) => Err(SimdError::TypeMismatch {
                op,
                expected: "f64",
                actual: other.type_name(),
            }),
            None => Err(SimdError::StackUnderflow {
                op,
                expected: 1,
                actual: 0,
            }),
        }
    }

    fn pop_v128_pair(&mut self, op: &'static str) -> Result<(V128, V128), SimdError> {
        let b = self.pop_v128(op)?;
        let a = self.pop_v128(op)?;
        Ok((a, b))
    }

    fn pop_v128_triple(&mut self, op: &'static str) -> Result<(V128, V128, V128), SimdError> {
        let c = self.pop_v128(op)?;
        let b = self.pop_v128(op)?;
        let a = self.pop_v128(op)?;
        Ok((a, b, c))
    }

    /// Executes a sequence of `SimdOp` instructions on the stack.
    pub fn execute_batch(&mut self, ops: &[SimdOp]) -> Result<(), SimdError> {
        for &op in ops {
            self.execute(op)?;
        }
        Ok(())
    }

    /// Executes a single `SimdMemOp` against `memory` at `base_addr + offset`.
    pub fn execute_mem(
        &mut self,
        op: SimdMemOp,
        memory: &mut [u8],
        base_addr: u32,
        offset: u32,
    ) -> Result<(), SimdError> {
        self.stats.mem_ops_executed += 1;
        let ea = (base_addr as u64) + (offset as u64);
        let access = op.access_size() as u64;
        let mem_len = memory.len() as u64;
        if ea.checked_add(access).is_none_or(|end| end > mem_len) {
            return Err(SimdError::MemoryOutOfBounds {
                offset: ea,
                access_size: access,
                memory_size: mem_len,
            });
        }
        let start = ea as usize;
        match op {
            SimdMemOp::V128Load => {
                let mut bytes = [0u8; 16];
                bytes.copy_from_slice(&memory[start..start + 16]);
                self.push_v128(V128::from_bytes(bytes));
            }
            SimdMemOp::V128Load8x8S => {
                let mut lanes = [0i16; 8];
                for (i, dst) in lanes.iter_mut().enumerate() {
                    *dst = (memory[start + i] as i8) as i16;
                }
                self.push_v128(V128::from_i16x8(lanes));
            }
            SimdMemOp::V128Load8x8U => {
                let mut lanes = [0u16; 8];
                for (i, dst) in lanes.iter_mut().enumerate() {
                    *dst = memory[start + i] as u16;
                }
                self.push_v128(V128::from_u16x8(lanes));
            }
            SimdMemOp::V128Load16x4S => {
                let mut lanes = [0i32; 4];
                for (i, dst) in lanes.iter_mut().enumerate() {
                    let v = i16::from_le_bytes([memory[start + i * 2], memory[start + i * 2 + 1]]);
                    *dst = v as i32;
                }
                self.push_v128(V128::from_i32x4(lanes));
            }
            SimdMemOp::V128Load16x4U => {
                let mut lanes = [0u32; 4];
                for (i, dst) in lanes.iter_mut().enumerate() {
                    let v = u16::from_le_bytes([memory[start + i * 2], memory[start + i * 2 + 1]]);
                    *dst = v as u32;
                }
                self.push_v128(V128::from_u32x4(lanes));
            }
            SimdMemOp::V128Load32x2S => {
                let lo = i32::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                ]) as i64;
                let hi = i32::from_le_bytes([
                    memory[start + 4],
                    memory[start + 5],
                    memory[start + 6],
                    memory[start + 7],
                ]) as i64;
                self.push_v128(V128::from_i64x2([lo, hi]));
            }
            SimdMemOp::V128Load32x2U => {
                let lo = u32::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                ]) as u64;
                let hi = u32::from_le_bytes([
                    memory[start + 4],
                    memory[start + 5],
                    memory[start + 6],
                    memory[start + 7],
                ]) as u64;
                self.push_v128(V128::from_u64x2([lo, hi]));
            }
            SimdMemOp::V128Load8Splat => {
                self.push_v128(V128::splat_i8(memory[start] as i8));
            }
            SimdMemOp::V128Load16Splat => {
                let v = i16::from_le_bytes([memory[start], memory[start + 1]]);
                self.push_v128(V128::splat_i16(v));
            }
            SimdMemOp::V128Load32Splat => {
                let v = i32::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                ]);
                self.push_v128(V128::splat_i32(v));
            }
            SimdMemOp::V128Load64Splat => {
                let v = i64::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                    memory[start + 4],
                    memory[start + 5],
                    memory[start + 6],
                    memory[start + 7],
                ]);
                self.push_v128(V128::splat_i64(v));
            }
            SimdMemOp::V128Load32Zero => {
                let v = u32::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                ]);
                self.push_v128(V128::from_u32x4([v, 0, 0, 0]));
            }
            SimdMemOp::V128Load64Zero => {
                let v = u64::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                    memory[start + 4],
                    memory[start + 5],
                    memory[start + 6],
                    memory[start + 7],
                ]);
                self.push_v128(V128::from_u64x2([v, 0]));
            }
            SimdMemOp::V128Store => {
                let v = self.pop_v128("v128.store")?;
                memory[start..start + 16].copy_from_slice(v.as_bytes());
            }
            SimdMemOp::V128Load8Lane(lane) => {
                LaneShape::I8x16.check_lane(lane)?;
                let v = self.pop_v128("v128.load8_lane")?;
                let updated = v.replace_lane_i8(lane, memory[start] as i32)?;
                self.push_v128(updated);
            }
            SimdMemOp::V128Load16Lane(lane) => {
                LaneShape::I16x8.check_lane(lane)?;
                let v = self.pop_v128("v128.load16_lane")?;
                let val = u16::from_le_bytes([memory[start], memory[start + 1]]) as i32;
                let updated = v.replace_lane_i16(lane, val)?;
                self.push_v128(updated);
            }
            SimdMemOp::V128Load32Lane(lane) => {
                LaneShape::I32x4.check_lane(lane)?;
                let v = self.pop_v128("v128.load32_lane")?;
                let val = i32::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                ]);
                let updated = v.replace_lane_i32(lane, val)?;
                self.push_v128(updated);
            }
            SimdMemOp::V128Load64Lane(lane) => {
                LaneShape::I64x2.check_lane(lane)?;
                let v = self.pop_v128("v128.load64_lane")?;
                let val = i64::from_le_bytes([
                    memory[start],
                    memory[start + 1],
                    memory[start + 2],
                    memory[start + 3],
                    memory[start + 4],
                    memory[start + 5],
                    memory[start + 6],
                    memory[start + 7],
                ]);
                let updated = v.replace_lane_i64(lane, val)?;
                self.push_v128(updated);
            }
            SimdMemOp::V128Store8Lane(lane) => {
                LaneShape::I8x16.check_lane(lane)?;
                let v = self.pop_v128("v128.store8_lane")?;
                memory[start] = v.as_bytes()[lane as usize];
            }
            SimdMemOp::V128Store16Lane(lane) => {
                LaneShape::I16x8.check_lane(lane)?;
                let v = self.pop_v128("v128.store16_lane")?;
                let le = v.to_u16x8()[lane as usize].to_le_bytes();
                memory[start..start + 2].copy_from_slice(&le);
            }
            SimdMemOp::V128Store32Lane(lane) => {
                LaneShape::I32x4.check_lane(lane)?;
                let v = self.pop_v128("v128.store32_lane")?;
                let le = v.to_u32x4()[lane as usize].to_le_bytes();
                memory[start..start + 4].copy_from_slice(&le);
            }
            SimdMemOp::V128Store64Lane(lane) => {
                LaneShape::I64x2.check_lane(lane)?;
                let v = self.pop_v128("v128.store64_lane")?;
                let le = v.to_u64x2()[lane as usize].to_le_bytes();
                memory[start..start + 8].copy_from_slice(&le);
            }
        }
        Ok(())
    }

    /// Executes a single `SimdOp` on the operand stack.
    pub fn execute(&mut self, op: SimdOp) -> Result<(), SimdError> {
        self.stats.ops_executed += 1;
        if op.opcode() >= 0x100 {
            self.stats.relaxed_ops_executed += 1;
        }
        let name = op.mnemonic();
        match op {
            SimdOp::V128Const(v) => {
                self.push_v128(v);
            }
            SimdOp::I8x16Shuffle(indices) => {
                let (a, b) = self.pop_v128_pair(name)?;
                let ab = a.as_bytes();
                let bb = b.as_bytes();
                let mut out = [0u8; 16];
                for (pos, &idx) in indices.iter().enumerate() {
                    if idx < 16 {
                        out[pos] = ab[idx as usize];
                    } else if idx < 32 {
                        out[pos] = bb[(idx - 16) as usize];
                    } else {
                        return Err(SimdError::InvalidShuffleLane {
                            position: pos,
                            lane: idx,
                        });
                    }
                }
                self.push_v128(V128::from_bytes(out));
            }
            SimdOp::I8x16Swizzle | SimdOp::I8x16RelaxedSwizzle => {
                let (vals, idx_vec) = self.pop_v128_pair(name)?;
                let vb = vals.as_bytes();
                let ib = idx_vec.as_bytes();
                let mut out = [0u8; 16];
                for (pos, &idx) in ib.iter().enumerate() {
                    out[pos] = if idx < 16 { vb[idx as usize] } else { 0 };
                }
                self.push_v128(V128::from_bytes(out));
            }
            SimdOp::I8x16Splat => {
                let v = self.pop_i32(name)?;
                self.push_v128(V128::splat_i8(v as i8));
            }
            SimdOp::I16x8Splat => {
                let v = self.pop_i32(name)?;
                self.push_v128(V128::splat_i16(v as i16));
            }
            SimdOp::I32x4Splat => {
                let v = self.pop_i32(name)?;
                self.push_v128(V128::splat_i32(v));
            }
            SimdOp::I64x2Splat => {
                let v = self.pop_i64(name)?;
                self.push_v128(V128::splat_i64(v));
            }
            SimdOp::F32x4Splat => {
                let v = self.pop_f32(name)?;
                self.push_v128(V128::splat_f32(v));
            }
            SimdOp::F64x2Splat => {
                let v = self.pop_f64(name)?;
                self.push_v128(V128::splat_f64(v));
            }
            SimdOp::I8x16ExtractLaneS(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i32(v.extract_lane_i8_s(lane)?);
            }
            SimdOp::I8x16ExtractLaneU(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i32(v.extract_lane_i8_u(lane)?);
            }
            SimdOp::I8x16ReplaceLane(lane) => {
                let scalar = self.pop_i32(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_i8(lane, scalar)?);
            }
            SimdOp::I16x8ExtractLaneS(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i32(v.extract_lane_i16_s(lane)?);
            }
            SimdOp::I16x8ExtractLaneU(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i32(v.extract_lane_i16_u(lane)?);
            }
            SimdOp::I16x8ReplaceLane(lane) => {
                let scalar = self.pop_i32(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_i16(lane, scalar)?);
            }
            SimdOp::I32x4ExtractLane(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i32(v.extract_lane_i32(lane)?);
            }
            SimdOp::I32x4ReplaceLane(lane) => {
                let scalar = self.pop_i32(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_i32(lane, scalar)?);
            }
            SimdOp::I64x2ExtractLane(lane) => {
                let v = self.pop_v128(name)?;
                self.push_i64(v.extract_lane_i64(lane)?);
            }
            SimdOp::I64x2ReplaceLane(lane) => {
                let scalar = self.pop_i64(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_i64(lane, scalar)?);
            }
            SimdOp::F32x4ExtractLane(lane) => {
                let v = self.pop_v128(name)?;
                self.push_f32(v.extract_lane_f32(lane)?);
            }
            SimdOp::F32x4ReplaceLane(lane) => {
                let scalar = self.pop_f32(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_f32(lane, scalar)?);
            }
            SimdOp::F64x2ExtractLane(lane) => {
                let v = self.pop_v128(name)?;
                self.push_f64(v.extract_lane_f64(lane)?);
            }
            SimdOp::F64x2ReplaceLane(lane) => {
                let scalar = self.pop_f64(name)?;
                let v = self.pop_v128(name)?;
                self.push_v128(v.replace_lane_f64(lane, scalar)?);
            }

            // --- Bitwise v128 ---
            SimdOp::V128Not => {
                let a = self.pop_v128(name)?;
                self.push_v128(V128::from_u128(!a.to_u128()));
            }
            SimdOp::V128And => {
                let (a, b) = self.pop_v128_pair(name)?;
                self.push_v128(V128::from_u128(a.to_u128() & b.to_u128()));
            }
            SimdOp::V128AndNot => {
                let (a, b) = self.pop_v128_pair(name)?;
                self.push_v128(V128::from_u128(a.to_u128() & !b.to_u128()));
            }
            SimdOp::V128Or => {
                let (a, b) = self.pop_v128_pair(name)?;
                self.push_v128(V128::from_u128(a.to_u128() | b.to_u128()));
            }
            SimdOp::V128Xor => {
                let (a, b) = self.pop_v128_pair(name)?;
                self.push_v128(V128::from_u128(a.to_u128() ^ b.to_u128()));
            }
            SimdOp::V128Bitselect => {
                let (a, b, mask) = self.pop_v128_triple(name)?;
                let m = mask.to_u128();
                let res = (a.to_u128() & m) | (b.to_u128() & !m);
                self.push_v128(V128::from_u128(res));
            }
            SimdOp::V128AnyTrue => {
                let a = self.pop_v128(name)?;
                self.push_i32(i32::from(a.to_u128() != 0));
            }

            // --- i8x16 comparisons ---
            SimdOp::I8x16Eq => self.binop_i8x16(name, |a, b| if a == b { -1 } else { 0 })?,
            SimdOp::I8x16Ne => self.binop_i8x16(name, |a, b| if a != b { -1 } else { 0 })?,
            SimdOp::I8x16LtS => self.binop_i8x16(name, |a, b| if a < b { -1 } else { 0 })?,
            SimdOp::I8x16LtU => self.binop_u8x16(name, |a, b| if a < b { 0xFF } else { 0 })?,
            SimdOp::I8x16GtS => self.binop_i8x16(name, |a, b| if a > b { -1 } else { 0 })?,
            SimdOp::I8x16GtU => self.binop_u8x16(name, |a, b| if a > b { 0xFF } else { 0 })?,
            SimdOp::I8x16LeS => self.binop_i8x16(name, |a, b| if a <= b { -1 } else { 0 })?,
            SimdOp::I8x16LeU => self.binop_u8x16(name, |a, b| if a <= b { 0xFF } else { 0 })?,
            SimdOp::I8x16GeS => self.binop_i8x16(name, |a, b| if a >= b { -1 } else { 0 })?,
            SimdOp::I8x16GeU => self.binop_u8x16(name, |a, b| if a >= b { 0xFF } else { 0 })?,

            // --- i16x8 comparisons ---
            SimdOp::I16x8Eq => self.binop_i16x8(name, |a, b| if a == b { -1 } else { 0 })?,
            SimdOp::I16x8Ne => self.binop_i16x8(name, |a, b| if a != b { -1 } else { 0 })?,
            SimdOp::I16x8LtS => self.binop_i16x8(name, |a, b| if a < b { -1 } else { 0 })?,
            SimdOp::I16x8LtU => self.binop_u16x8(name, |a, b| if a < b { 0xFFFF } else { 0 })?,
            SimdOp::I16x8GtS => self.binop_i16x8(name, |a, b| if a > b { -1 } else { 0 })?,
            SimdOp::I16x8GtU => self.binop_u16x8(name, |a, b| if a > b { 0xFFFF } else { 0 })?,
            SimdOp::I16x8LeS => self.binop_i16x8(name, |a, b| if a <= b { -1 } else { 0 })?,
            SimdOp::I16x8LeU => self.binop_u16x8(name, |a, b| if a <= b { 0xFFFF } else { 0 })?,
            SimdOp::I16x8GeS => self.binop_i16x8(name, |a, b| if a >= b { -1 } else { 0 })?,
            SimdOp::I16x8GeU => self.binop_u16x8(name, |a, b| if a >= b { 0xFFFF } else { 0 })?,

            // --- i32x4 comparisons ---
            SimdOp::I32x4Eq => self.binop_i32x4(name, |a, b| if a == b { -1 } else { 0 })?,
            SimdOp::I32x4Ne => self.binop_i32x4(name, |a, b| if a != b { -1 } else { 0 })?,
            SimdOp::I32x4LtS => self.binop_i32x4(name, |a, b| if a < b { -1 } else { 0 })?,
            SimdOp::I32x4LtU => {
                self.binop_u32x4(name, |a, b| if a < b { u32::MAX } else { 0 })?;
            }
            SimdOp::I32x4GtS => self.binop_i32x4(name, |a, b| if a > b { -1 } else { 0 })?,
            SimdOp::I32x4GtU => {
                self.binop_u32x4(name, |a, b| if a > b { u32::MAX } else { 0 })?;
            }
            SimdOp::I32x4LeS => self.binop_i32x4(name, |a, b| if a <= b { -1 } else { 0 })?,
            SimdOp::I32x4LeU => {
                self.binop_u32x4(name, |a, b| if a <= b { u32::MAX } else { 0 })?;
            }
            SimdOp::I32x4GeS => self.binop_i32x4(name, |a, b| if a >= b { -1 } else { 0 })?,
            SimdOp::I32x4GeU => {
                self.binop_u32x4(name, |a, b| if a >= b { u32::MAX } else { 0 })?;
            }

            // --- i64x2 comparisons ---
            SimdOp::I64x2Eq => self.binop_i64x2(name, |a, b| if a == b { -1 } else { 0 })?,
            SimdOp::I64x2Ne => self.binop_i64x2(name, |a, b| if a != b { -1 } else { 0 })?,
            SimdOp::I64x2LtS => self.binop_i64x2(name, |a, b| if a < b { -1 } else { 0 })?,
            SimdOp::I64x2GtS => self.binop_i64x2(name, |a, b| if a > b { -1 } else { 0 })?,
            SimdOp::I64x2LeS => self.binop_i64x2(name, |a, b| if a <= b { -1 } else { 0 })?,
            SimdOp::I64x2GeS => self.binop_i64x2(name, |a, b| if a >= b { -1 } else { 0 })?,

            // --- f32x4 comparisons ---
            SimdOp::F32x4Eq => self.cmp_f32x4(name, |a, b| a == b)?,
            SimdOp::F32x4Ne => self.cmp_f32x4(name, |a, b| a != b)?,
            SimdOp::F32x4Lt => self.cmp_f32x4(name, |a, b| a < b)?,
            SimdOp::F32x4Gt => self.cmp_f32x4(name, |a, b| a > b)?,
            SimdOp::F32x4Le => self.cmp_f32x4(name, |a, b| a <= b)?,
            SimdOp::F32x4Ge => self.cmp_f32x4(name, |a, b| a >= b)?,

            // --- f64x2 comparisons ---
            SimdOp::F64x2Eq => self.cmp_f64x2(name, |a, b| a == b)?,
            SimdOp::F64x2Ne => self.cmp_f64x2(name, |a, b| a != b)?,
            SimdOp::F64x2Lt => self.cmp_f64x2(name, |a, b| a < b)?,
            SimdOp::F64x2Gt => self.cmp_f64x2(name, |a, b| a > b)?,
            SimdOp::F64x2Le => self.cmp_f64x2(name, |a, b| a <= b)?,
            SimdOp::F64x2Ge => self.cmp_f64x2(name, |a, b| a >= b)?,

            // --- i8x16 arithmetic ---
            SimdOp::I8x16Abs => self.unop_i8x16(name, |a| a.wrapping_abs())?,
            SimdOp::I8x16Neg => self.unop_i8x16(name, |a| a.wrapping_neg())?,
            SimdOp::I8x16Popcnt => self.unop_u8x16(name, |a| a.count_ones() as u8)?,
            SimdOp::I8x16AllTrue => {
                let a = self.pop_v128(name)?;
                let all = a.to_u8x16().iter().all(|&x| x != 0);
                self.push_i32(i32::from(all));
            }
            SimdOp::I8x16Bitmask => {
                let a = self.pop_v128(name)?;
                let mut mask = 0i32;
                for (i, &b) in a.to_u8x16().iter().enumerate() {
                    if (b & 0x80) != 0 {
                        mask |= 1 << i;
                    }
                }
                self.push_i32(mask);
            }
            SimdOp::I8x16NarrowI16x8S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let al = a.to_i16x8();
                let bl = b.to_i16x8();
                let mut out = [0i8; 16];
                for i in 0..8 {
                    out[i] = sat_i16_to_i8(al[i]);
                    out[i + 8] = sat_i16_to_i8(bl[i]);
                }
                self.push_v128(V128::from_i8x16(out));
            }
            SimdOp::I8x16NarrowI16x8U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let al = a.to_i16x8();
                let bl = b.to_i16x8();
                let mut out = [0u8; 16];
                for i in 0..8 {
                    out[i] = sat_i16_to_u8(al[i]);
                    out[i + 8] = sat_i16_to_u8(bl[i]);
                }
                self.push_v128(V128::from_u8x16(out));
            }
            SimdOp::I8x16Shl => {
                let shift = (self.pop_i32(name)? as u32) & 7;
                let a = self.pop_v128(name)?;
                let mut out = [0u8; 16];
                for (dst, &src) in out.iter_mut().zip(a.to_u8x16().iter()) {
                    *dst = src.wrapping_shl(shift);
                }
                self.push_v128(V128::from_u8x16(out));
            }
            SimdOp::I8x16ShrS => {
                let shift = (self.pop_i32(name)? as u32) & 7;
                let a = self.pop_v128(name)?;
                let mut out = [0i8; 16];
                for (dst, &src) in out.iter_mut().zip(a.to_i8x16().iter()) {
                    *dst = src.wrapping_shr(shift);
                }
                self.push_v128(V128::from_i8x16(out));
            }
            SimdOp::I8x16ShrU => {
                let shift = (self.pop_i32(name)? as u32) & 7;
                let a = self.pop_v128(name)?;
                let mut out = [0u8; 16];
                for (dst, &src) in out.iter_mut().zip(a.to_u8x16().iter()) {
                    *dst = src.wrapping_shr(shift);
                }
                self.push_v128(V128::from_u8x16(out));
            }
            SimdOp::I8x16Add => self.binop_i8x16(name, |a, b| a.wrapping_add(b))?,
            SimdOp::I8x16AddSatS => self.binop_i8x16(name, |a, b| a.saturating_add(b))?,
            SimdOp::I8x16AddSatU => self.binop_u8x16(name, |a, b| a.saturating_add(b))?,
            SimdOp::I8x16Sub => self.binop_i8x16(name, |a, b| a.wrapping_sub(b))?,
            SimdOp::I8x16SubSatS => self.binop_i8x16(name, |a, b| a.saturating_sub(b))?,
            SimdOp::I8x16SubSatU => self.binop_u8x16(name, |a, b| a.saturating_sub(b))?,
            SimdOp::I8x16MinS => self.binop_i8x16(name, |a, b| a.min(b))?,
            SimdOp::I8x16MinU => self.binop_u8x16(name, |a, b| a.min(b))?,
            SimdOp::I8x16MaxS => self.binop_i8x16(name, |a, b| a.max(b))?,
            SimdOp::I8x16MaxU => self.binop_u8x16(name, |a, b| a.max(b))?,
            SimdOp::I8x16AvgrU => {
                self.binop_u8x16(name, |a, b| (((a as u16) + (b as u16) + 1) >> 1) as u8)?;
            }

            // --- i16x8 arithmetic ---
            SimdOp::I16x8ExtAddPairwiseI8x16S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i8x16();
                let mut out = [0i16; 8];
                for i in 0..8 {
                    out[i] = (al[i * 2] as i16) + (al[i * 2 + 1] as i16);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ExtAddPairwiseI8x16U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u8x16();
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = (al[i * 2] as u16) + (al[i * 2 + 1] as u16);
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8Abs => self.unop_i16x8(name, |a| a.wrapping_abs())?,
            SimdOp::I16x8Neg => self.unop_i16x8(name, |a| a.wrapping_neg())?,
            SimdOp::I16x8Q15MulrSatS | SimdOp::I16x8RelaxedQ15MulrS => {
                self.binop_i16x8(name, q15_mulr_sat_s)?;
            }
            SimdOp::I16x8AllTrue => {
                let a = self.pop_v128(name)?;
                let all = a.to_u16x8().iter().all(|&x| x != 0);
                self.push_i32(i32::from(all));
            }
            SimdOp::I16x8Bitmask => {
                let a = self.pop_v128(name)?;
                let mut mask = 0i32;
                for (i, &w) in a.to_u16x8().iter().enumerate() {
                    if (w & 0x8000) != 0 {
                        mask |= 1 << i;
                    }
                }
                self.push_i32(mask);
            }
            SimdOp::I16x8NarrowI32x4S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let al = a.to_i32x4();
                let bl = b.to_i32x4();
                let mut out = [0i16; 8];
                for i in 0..4 {
                    out[i] = sat_i32_to_i16(al[i]);
                    out[i + 4] = sat_i32_to_i16(bl[i]);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8NarrowI32x4U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let al = a.to_i32x4();
                let bl = b.to_i32x4();
                let mut out = [0u16; 8];
                for i in 0..4 {
                    out[i] = sat_i32_to_u16(al[i]);
                    out[i + 4] = sat_i32_to_u16(bl[i]);
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8ExtendLowI8x16S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i8x16();
                let mut out = [0i16; 8];
                for i in 0..8 {
                    out[i] = al[i] as i16;
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ExtendHighI8x16S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i8x16();
                let mut out = [0i16; 8];
                for i in 0..8 {
                    out[i] = al[i + 8] as i16;
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ExtendLowI8x16U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u8x16();
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = al[i] as u16;
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8ExtendHighI8x16U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u8x16();
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = al[i + 8] as u16;
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8Shl => {
                let shift = (self.pop_i32(name)? as u32) & 15;
                let a = self.pop_v128(name)?;
                let mut out = [0u16; 8];
                for (dst, &src) in out.iter_mut().zip(a.to_u16x8().iter()) {
                    *dst = src.wrapping_shl(shift);
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8ShrS => {
                let shift = (self.pop_i32(name)? as u32) & 15;
                let a = self.pop_v128(name)?;
                let mut out = [0i16; 8];
                for (dst, &src) in out.iter_mut().zip(a.to_i16x8().iter()) {
                    *dst = src.wrapping_shr(shift);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ShrU => {
                let shift = (self.pop_i32(name)? as u32) & 15;
                let a = self.pop_v128(name)?;
                let mut out = [0u16; 8];
                for (dst, &src) in out.iter_mut().zip(a.to_u16x8().iter()) {
                    *dst = src.wrapping_shr(shift);
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8Add => self.binop_i16x8(name, |a, b| a.wrapping_add(b))?,
            SimdOp::I16x8AddSatS => self.binop_i16x8(name, |a, b| a.saturating_add(b))?,
            SimdOp::I16x8AddSatU => self.binop_u16x8(name, |a, b| a.saturating_add(b))?,
            SimdOp::I16x8Sub => self.binop_i16x8(name, |a, b| a.wrapping_sub(b))?,
            SimdOp::I16x8SubSatS => self.binop_i16x8(name, |a, b| a.saturating_sub(b))?,
            SimdOp::I16x8SubSatU => self.binop_u16x8(name, |a, b| a.saturating_sub(b))?,
            SimdOp::I16x8Mul => self.binop_i16x8(name, |a, b| a.wrapping_mul(b))?,
            SimdOp::I16x8MinS => self.binop_i16x8(name, |a, b| a.min(b))?,
            SimdOp::I16x8MinU => self.binop_u16x8(name, |a, b| a.min(b))?,
            SimdOp::I16x8MaxS => self.binop_i16x8(name, |a, b| a.max(b))?,
            SimdOp::I16x8MaxU => self.binop_u16x8(name, |a, b| a.max(b))?,
            SimdOp::I16x8AvgrU => {
                self.binop_u16x8(name, |a, b| (((a as u32) + (b as u32) + 1) >> 1) as u16)?;
            }
            SimdOp::I16x8ExtMulLowI8x16S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i8x16(), b.to_i8x16());
                let mut out = [0i16; 8];
                for i in 0..8 {
                    out[i] = (al[i] as i16) * (bl[i] as i16);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ExtMulHighI8x16S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i8x16(), b.to_i8x16());
                let mut out = [0i16; 8];
                for i in 0..8 {
                    out[i] = (al[i + 8] as i16) * (bl[i + 8] as i16);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I16x8ExtMulLowI8x16U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u8x16(), b.to_u8x16());
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = (al[i] as u16) * (bl[i] as u16);
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I16x8ExtMulHighI8x16U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u8x16(), b.to_u8x16());
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = (al[i + 8] as u16) * (bl[i + 8] as u16);
                }
                self.push_v128(V128::from_u16x8(out));
            }

            // --- i32x4 arithmetic ---
            SimdOp::I32x4ExtAddPairwiseI16x8S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i16x8();
                let mut out = [0i32; 4];
                for i in 0..4 {
                    out[i] = (al[i * 2] as i32) + (al[i * 2 + 1] as i32);
                }
                self.push_v128(V128::from_i32x4(out));
            }
            SimdOp::I32x4ExtAddPairwiseI16x8U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u16x8();
                let mut out = [0u32; 4];
                for i in 0..4 {
                    out[i] = (al[i * 2] as u32) + (al[i * 2 + 1] as u32);
                }
                self.push_v128(V128::from_u32x4(out));
            }
            SimdOp::I32x4Abs => self.unop_i32x4(name, |a| a.wrapping_abs())?,
            SimdOp::I32x4Neg => self.unop_i32x4(name, |a| a.wrapping_neg())?,
            SimdOp::I32x4AllTrue => {
                let a = self.pop_v128(name)?;
                let all = a.to_u32x4().iter().all(|&x| x != 0);
                self.push_i32(i32::from(all));
            }
            SimdOp::I32x4Bitmask => {
                let a = self.pop_v128(name)?;
                let mut mask = 0i32;
                for (i, &w) in a.to_u32x4().iter().enumerate() {
                    if (w & 0x8000_0000) != 0 {
                        mask |= 1 << i;
                    }
                }
                self.push_i32(mask);
            }
            SimdOp::I32x4ExtendLowI16x8S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i16x8();
                self.push_v128(V128::from_i32x4([
                    al[0] as i32,
                    al[1] as i32,
                    al[2] as i32,
                    al[3] as i32,
                ]));
            }
            SimdOp::I32x4ExtendHighI16x8S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i16x8();
                self.push_v128(V128::from_i32x4([
                    al[4] as i32,
                    al[5] as i32,
                    al[6] as i32,
                    al[7] as i32,
                ]));
            }
            SimdOp::I32x4ExtendLowI16x8U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u16x8();
                self.push_v128(V128::from_u32x4([
                    al[0] as u32,
                    al[1] as u32,
                    al[2] as u32,
                    al[3] as u32,
                ]));
            }
            SimdOp::I32x4ExtendHighI16x8U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u16x8();
                self.push_v128(V128::from_u32x4([
                    al[4] as u32,
                    al[5] as u32,
                    al[6] as u32,
                    al[7] as u32,
                ]));
            }
            SimdOp::I32x4Shl => {
                let shift = (self.pop_i32(name)? as u32) & 31;
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_u32x4([
                    al[0].wrapping_shl(shift),
                    al[1].wrapping_shl(shift),
                    al[2].wrapping_shl(shift),
                    al[3].wrapping_shl(shift),
                ]));
            }
            SimdOp::I32x4ShrS => {
                let shift = (self.pop_i32(name)? as u32) & 31;
                let a = self.pop_v128(name)?;
                let al = a.to_i32x4();
                self.push_v128(V128::from_i32x4([
                    al[0].wrapping_shr(shift),
                    al[1].wrapping_shr(shift),
                    al[2].wrapping_shr(shift),
                    al[3].wrapping_shr(shift),
                ]));
            }
            SimdOp::I32x4ShrU => {
                let shift = (self.pop_i32(name)? as u32) & 31;
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_u32x4([
                    al[0].wrapping_shr(shift),
                    al[1].wrapping_shr(shift),
                    al[2].wrapping_shr(shift),
                    al[3].wrapping_shr(shift),
                ]));
            }
            SimdOp::I32x4Add => self.binop_i32x4(name, |a, b| a.wrapping_add(b))?,
            SimdOp::I32x4Sub => self.binop_i32x4(name, |a, b| a.wrapping_sub(b))?,
            SimdOp::I32x4Mul => self.binop_i32x4(name, |a, b| a.wrapping_mul(b))?,
            SimdOp::I32x4MinS => self.binop_i32x4(name, |a, b| a.min(b))?,
            SimdOp::I32x4MinU => self.binop_u32x4(name, |a, b| a.min(b))?,
            SimdOp::I32x4MaxS => self.binop_i32x4(name, |a, b| a.max(b))?,
            SimdOp::I32x4MaxU => self.binop_u32x4(name, |a, b| a.max(b))?,
            SimdOp::I32x4DotI16x8S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i16x8(), b.to_i16x8());
                let mut out = [0i32; 4];
                for i in 0..4 {
                    let p0 = (al[i * 2] as i32).wrapping_mul(bl[i * 2] as i32);
                    let p1 = (al[i * 2 + 1] as i32).wrapping_mul(bl[i * 2 + 1] as i32);
                    out[i] = p0.wrapping_add(p1);
                }
                self.push_v128(V128::from_i32x4(out));
            }
            SimdOp::I32x4ExtMulLowI16x8S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i16x8(), b.to_i16x8());
                self.push_v128(V128::from_i32x4([
                    (al[0] as i32) * (bl[0] as i32),
                    (al[1] as i32) * (bl[1] as i32),
                    (al[2] as i32) * (bl[2] as i32),
                    (al[3] as i32) * (bl[3] as i32),
                ]));
            }
            SimdOp::I32x4ExtMulHighI16x8S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i16x8(), b.to_i16x8());
                self.push_v128(V128::from_i32x4([
                    (al[4] as i32) * (bl[4] as i32),
                    (al[5] as i32) * (bl[5] as i32),
                    (al[6] as i32) * (bl[6] as i32),
                    (al[7] as i32) * (bl[7] as i32),
                ]));
            }
            SimdOp::I32x4ExtMulLowI16x8U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u16x8(), b.to_u16x8());
                self.push_v128(V128::from_u32x4([
                    (al[0] as u32) * (bl[0] as u32),
                    (al[1] as u32) * (bl[1] as u32),
                    (al[2] as u32) * (bl[2] as u32),
                    (al[3] as u32) * (bl[3] as u32),
                ]));
            }
            SimdOp::I32x4ExtMulHighI16x8U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u16x8(), b.to_u16x8());
                self.push_v128(V128::from_u32x4([
                    (al[4] as u32) * (bl[4] as u32),
                    (al[5] as u32) * (bl[5] as u32),
                    (al[6] as u32) * (bl[6] as u32),
                    (al[7] as u32) * (bl[7] as u32),
                ]));
            }

            // --- i64x2 arithmetic ---
            SimdOp::I64x2Abs => self.unop_i64x2(name, |a| a.wrapping_abs())?,
            SimdOp::I64x2Neg => self.unop_i64x2(name, |a| a.wrapping_neg())?,
            SimdOp::I64x2AllTrue => {
                let a = self.pop_v128(name)?;
                let al = a.to_u64x2();
                self.push_i32(i32::from(al[0] != 0 && al[1] != 0));
            }
            SimdOp::I64x2Bitmask => {
                let a = self.pop_v128(name)?;
                let al = a.to_u64x2();
                let mut mask = 0i32;
                if (al[0] & (1u64 << 63)) != 0 {
                    mask |= 1;
                }
                if (al[1] & (1u64 << 63)) != 0 {
                    mask |= 2;
                }
                self.push_i32(mask);
            }
            SimdOp::I64x2ExtendLowI32x4S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i32x4();
                self.push_v128(V128::from_i64x2([al[0] as i64, al[1] as i64]));
            }
            SimdOp::I64x2ExtendHighI32x4S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i32x4();
                self.push_v128(V128::from_i64x2([al[2] as i64, al[3] as i64]));
            }
            SimdOp::I64x2ExtendLowI32x4U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_u64x2([al[0] as u64, al[1] as u64]));
            }
            SimdOp::I64x2ExtendHighI32x4U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_u64x2([al[2] as u64, al[3] as u64]));
            }
            SimdOp::I64x2Shl => {
                let shift = (self.pop_i32(name)? as u32) & 63;
                let a = self.pop_v128(name)?;
                let al = a.to_u64x2();
                self.push_v128(V128::from_u64x2([
                    al[0].wrapping_shl(shift),
                    al[1].wrapping_shl(shift),
                ]));
            }
            SimdOp::I64x2ShrS => {
                let shift = (self.pop_i32(name)? as u32) & 63;
                let a = self.pop_v128(name)?;
                let al = a.to_i64x2();
                self.push_v128(V128::from_i64x2([
                    al[0].wrapping_shr(shift),
                    al[1].wrapping_shr(shift),
                ]));
            }
            SimdOp::I64x2ShrU => {
                let shift = (self.pop_i32(name)? as u32) & 63;
                let a = self.pop_v128(name)?;
                let al = a.to_u64x2();
                self.push_v128(V128::from_u64x2([
                    al[0].wrapping_shr(shift),
                    al[1].wrapping_shr(shift),
                ]));
            }
            SimdOp::I64x2Add => self.binop_i64x2(name, |a, b| a.wrapping_add(b))?,
            SimdOp::I64x2Sub => self.binop_i64x2(name, |a, b| a.wrapping_sub(b))?,
            SimdOp::I64x2Mul => self.binop_i64x2(name, |a, b| a.wrapping_mul(b))?,
            SimdOp::I64x2ExtMulLowI32x4S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i32x4(), b.to_i32x4());
                self.push_v128(V128::from_i64x2([
                    (al[0] as i64) * (bl[0] as i64),
                    (al[1] as i64) * (bl[1] as i64),
                ]));
            }
            SimdOp::I64x2ExtMulHighI32x4S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i32x4(), b.to_i32x4());
                self.push_v128(V128::from_i64x2([
                    (al[2] as i64) * (bl[2] as i64),
                    (al[3] as i64) * (bl[3] as i64),
                ]));
            }
            SimdOp::I64x2ExtMulLowI32x4U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u32x4(), b.to_u32x4());
                self.push_v128(V128::from_u64x2([
                    (al[0] as u64) * (bl[0] as u64),
                    (al[1] as u64) * (bl[1] as u64),
                ]));
            }
            SimdOp::I64x2ExtMulHighI32x4U => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_u32x4(), b.to_u32x4());
                self.push_v128(V128::from_u64x2([
                    (al[2] as u64) * (bl[2] as u64),
                    (al[3] as u64) * (bl[3] as u64),
                ]));
            }

            // --- f32x4 arithmetic & rounding ---
            SimdOp::F32x4Ceil => self.unop_f32x4(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F32 } else { x.ceil() }
            })?,
            SimdOp::F32x4Floor => self.unop_f32x4(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F32 } else { x.floor() }
            })?,
            SimdOp::F32x4Trunc => self.unop_f32x4(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F32 } else { x.trunc() }
            })?,
            SimdOp::F32x4Nearest => self.unop_f32x4(name, wasm_nearest_f32)?,
            SimdOp::F32x4Abs => self.unop_f32x4(name, |x| f32::from_bits(x.to_bits() & 0x7FFF_FFFF))?,
            SimdOp::F32x4Neg => self.unop_f32x4(name, |x| f32::from_bits(x.to_bits() ^ 0x8000_0000))?,
            SimdOp::F32x4Sqrt => self.unop_f32x4(name, |x| {
                let r = x.sqrt();
                if r.is_nan() { CANONICAL_NAN_F32 } else { r }
            })?,
            SimdOp::F32x4Add => self.binop_f32x4(name, |a, b| a + b)?,
            SimdOp::F32x4Sub => self.binop_f32x4(name, |a, b| a - b)?,
            SimdOp::F32x4Mul => self.binop_f32x4(name, |a, b| a * b)?,
            SimdOp::F32x4Div => self.binop_f32x4(name, |a, b| a / b)?,
            SimdOp::F32x4Min => self.binop_f32x4(name, wasm_f32_min)?,
            SimdOp::F32x4Max => self.binop_f32x4(name, wasm_f32_max)?,
            SimdOp::F32x4PMin | SimdOp::F32x4RelaxedMin => {
                self.binop_f32x4(name, wasm_f32_pmin)?;
            }
            SimdOp::F32x4PMax | SimdOp::F32x4RelaxedMax => {
                self.binop_f32x4(name, wasm_f32_pmax)?;
            }

            // --- f64x2 arithmetic & rounding ---
            SimdOp::F64x2Ceil => self.unop_f64x2(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F64 } else { x.ceil() }
            })?,
            SimdOp::F64x2Floor => self.unop_f64x2(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F64 } else { x.floor() }
            })?,
            SimdOp::F64x2Trunc => self.unop_f64x2(name, |x| {
                if x.is_nan() { CANONICAL_NAN_F64 } else { x.trunc() }
            })?,
            SimdOp::F64x2Nearest => self.unop_f64x2(name, wasm_nearest_f64)?,
            SimdOp::F64x2Abs => {
                self.unop_f64x2(name, |x| f64::from_bits(x.to_bits() & 0x7FFF_FFFF_FFFF_FFFF))?;
            }
            SimdOp::F64x2Neg => {
                self.unop_f64x2(name, |x| f64::from_bits(x.to_bits() ^ 0x8000_0000_0000_0000))?;
            }
            SimdOp::F64x2Sqrt => self.unop_f64x2(name, |x| {
                let r = x.sqrt();
                if r.is_nan() { CANONICAL_NAN_F64 } else { r }
            })?,
            SimdOp::F64x2Add => self.binop_f64x2(name, |a, b| a + b)?,
            SimdOp::F64x2Sub => self.binop_f64x2(name, |a, b| a - b)?,
            SimdOp::F64x2Mul => self.binop_f64x2(name, |a, b| a * b)?,
            SimdOp::F64x2Div => self.binop_f64x2(name, |a, b| a / b)?,
            SimdOp::F64x2Min => self.binop_f64x2(name, wasm_f64_min)?,
            SimdOp::F64x2Max => self.binop_f64x2(name, wasm_f64_max)?,
            SimdOp::F64x2PMin | SimdOp::F64x2RelaxedMin => {
                self.binop_f64x2(name, wasm_f64_pmin)?;
            }
            SimdOp::F64x2PMax | SimdOp::F64x2RelaxedMax => {
                self.binop_f64x2(name, wasm_f64_pmax)?;
            }

            // --- Conversions ---
            SimdOp::I32x4TruncSatF32x4S | SimdOp::I32x4RelaxedTruncF32x4S => {
                let a = self.pop_v128(name)?;
                let al = a.to_f32x4();
                self.push_v128(V128::from_i32x4([
                    trunc_sat_f32_to_i32(al[0]),
                    trunc_sat_f32_to_i32(al[1]),
                    trunc_sat_f32_to_i32(al[2]),
                    trunc_sat_f32_to_i32(al[3]),
                ]));
            }
            SimdOp::I32x4TruncSatF32x4U | SimdOp::I32x4RelaxedTruncF32x4U => {
                let a = self.pop_v128(name)?;
                let al = a.to_f32x4();
                self.push_v128(V128::from_u32x4([
                    trunc_sat_f32_to_u32(al[0]),
                    trunc_sat_f32_to_u32(al[1]),
                    trunc_sat_f32_to_u32(al[2]),
                    trunc_sat_f32_to_u32(al[3]),
                ]));
            }
            SimdOp::F32x4ConvertI32x4S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i32x4();
                self.push_v128(V128::from_f32x4([
                    al[0] as f32,
                    al[1] as f32,
                    al[2] as f32,
                    al[3] as f32,
                ]));
            }
            SimdOp::F32x4ConvertI32x4U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_f32x4([
                    al[0] as f32,
                    al[1] as f32,
                    al[2] as f32,
                    al[3] as f32,
                ]));
            }
            SimdOp::I32x4TruncSatF64x2SZero | SimdOp::I32x4RelaxedTruncF64x2SZero => {
                let a = self.pop_v128(name)?;
                let al = a.to_f64x2();
                self.push_v128(V128::from_i32x4([
                    trunc_sat_f64_to_i32(al[0]),
                    trunc_sat_f64_to_i32(al[1]),
                    0,
                    0,
                ]));
            }
            SimdOp::I32x4TruncSatF64x2UZero | SimdOp::I32x4RelaxedTruncF64x2UZero => {
                let a = self.pop_v128(name)?;
                let al = a.to_f64x2();
                self.push_v128(V128::from_u32x4([
                    trunc_sat_f64_to_u32(al[0]),
                    trunc_sat_f64_to_u32(al[1]),
                    0,
                    0,
                ]));
            }
            SimdOp::F64x2ConvertLowI32x4S => {
                let a = self.pop_v128(name)?;
                let al = a.to_i32x4();
                self.push_v128(V128::from_f64x2([al[0] as f64, al[1] as f64]));
            }
            SimdOp::F64x2ConvertLowI32x4U => {
                let a = self.pop_v128(name)?;
                let al = a.to_u32x4();
                self.push_v128(V128::from_f64x2([al[0] as f64, al[1] as f64]));
            }
            SimdOp::F32x4DemoteF64x2Zero => {
                let a = self.pop_v128(name)?;
                let al = a.to_f64x2();
                self.push_v128(V128::from_f32x4([al[0] as f32, al[1] as f32, 0.0, 0.0]));
            }
            SimdOp::F64x2PromoteLowF32x4 => {
                let a = self.pop_v128(name)?;
                let al = a.to_f32x4();
                self.push_v128(V128::from_f64x2([al[0] as f64, al[1] as f64]));
            }

            // --- Relaxed SIMD FMA, laneselect, and dot ---
            SimdOp::F32x4RelaxedMadd => {
                let (a, b, c) = self.pop_v128_triple(name)?;
                let (al, bl, cl) = (a.to_f32x4(), b.to_f32x4(), c.to_f32x4());
                self.push_v128(V128::from_f32x4([
                    al[0].mul_add(bl[0], cl[0]),
                    al[1].mul_add(bl[1], cl[1]),
                    al[2].mul_add(bl[2], cl[2]),
                    al[3].mul_add(bl[3], cl[3]),
                ]));
            }
            SimdOp::F32x4RelaxedNmadd => {
                let (a, b, c) = self.pop_v128_triple(name)?;
                let (al, bl, cl) = (a.to_f32x4(), b.to_f32x4(), c.to_f32x4());
                self.push_v128(V128::from_f32x4([
                    (-al[0]).mul_add(bl[0], cl[0]),
                    (-al[1]).mul_add(bl[1], cl[1]),
                    (-al[2]).mul_add(bl[2], cl[2]),
                    (-al[3]).mul_add(bl[3], cl[3]),
                ]));
            }
            SimdOp::F64x2RelaxedMadd => {
                let (a, b, c) = self.pop_v128_triple(name)?;
                let (al, bl, cl) = (a.to_f64x2(), b.to_f64x2(), c.to_f64x2());
                self.push_v128(V128::from_f64x2([
                    al[0].mul_add(bl[0], cl[0]),
                    al[1].mul_add(bl[1], cl[1]),
                ]));
            }
            SimdOp::F64x2RelaxedNmadd => {
                let (a, b, c) = self.pop_v128_triple(name)?;
                let (al, bl, cl) = (a.to_f64x2(), b.to_f64x2(), c.to_f64x2());
                self.push_v128(V128::from_f64x2([
                    (-al[0]).mul_add(bl[0], cl[0]),
                    (-al[1]).mul_add(bl[1], cl[1]),
                ]));
            }
            SimdOp::I8x16RelaxedLaneselect => {
                let (a, b, mask) = self.pop_v128_triple(name)?;
                let (al, bl, ml) = (a.to_u8x16(), b.to_u8x16(), mask.to_u8x16());
                let mut out = [0u8; 16];
                for i in 0..16 {
                    out[i] = if (ml[i] & 0x80) != 0 { al[i] } else { bl[i] };
                }
                self.push_v128(V128::from_u8x16(out));
            }
            SimdOp::I16x8RelaxedLaneselect => {
                let (a, b, mask) = self.pop_v128_triple(name)?;
                let (al, bl, ml) = (a.to_u16x8(), b.to_u16x8(), mask.to_u16x8());
                let mut out = [0u16; 8];
                for i in 0..8 {
                    out[i] = if (ml[i] & 0x8000) != 0 { al[i] } else { bl[i] };
                }
                self.push_v128(V128::from_u16x8(out));
            }
            SimdOp::I32x4RelaxedLaneselect => {
                let (a, b, mask) = self.pop_v128_triple(name)?;
                let (al, bl, ml) = (a.to_u32x4(), b.to_u32x4(), mask.to_u32x4());
                let mut out = [0u32; 4];
                for i in 0..4 {
                    out[i] = if (ml[i] & 0x8000_0000) != 0 {
                        al[i]
                    } else {
                        bl[i]
                    };
                }
                self.push_v128(V128::from_u32x4(out));
            }
            SimdOp::I64x2RelaxedLaneselect => {
                let (a, b, mask) = self.pop_v128_triple(name)?;
                let (al, bl, ml) = (a.to_u64x2(), b.to_u64x2(), mask.to_u64x2());
                let mut out = [0u64; 2];
                for i in 0..2 {
                    out[i] = if (ml[i] & (1u64 << 63)) != 0 {
                        al[i]
                    } else {
                        bl[i]
                    };
                }
                self.push_v128(V128::from_u64x2(out));
            }
            SimdOp::I16x8RelaxedDotI8x16I7x16S => {
                let (a, b) = self.pop_v128_pair(name)?;
                let (al, bl) = (a.to_i8x16(), b.to_i8x16());
                let mut out = [0i16; 8];
                for i in 0..8 {
                    let p0 = (al[i * 2] as i16) * (bl[i * 2] as i16);
                    let p1 = (al[i * 2 + 1] as i16) * (bl[i * 2 + 1] as i16);
                    out[i] = p0.saturating_add(p1);
                }
                self.push_v128(V128::from_i16x8(out));
            }
            SimdOp::I32x4RelaxedDotI8x16I7x16AddS => {
                let (a, b, c) = self.pop_v128_triple(name)?;
                let (al, bl, cl) = (a.to_i8x16(), b.to_i8x16(), c.to_i32x4());
                let mut out = [0i32; 4];
                for i in 0..4 {
                    let mut acc = cl[i];
                    for k in 0..4 {
                        let prod = (al[i * 4 + k] as i32) * (bl[i * 4 + k] as i32);
                        acc = acc.wrapping_add(prod);
                    }
                    out[i] = acc;
                }
                self.push_v128(V128::from_i32x4(out));
            }
        }
        Ok(())
    }

    fn unop_i8x16<F: Fn(i8) -> i8>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let mut out = [0i8; 16];
        for (dst, &src) in out.iter_mut().zip(a.to_i8x16().iter()) {
            *dst = f(src);
        }
        self.push_v128(V128::from_i8x16(out));
        Ok(())
    }

    fn unop_u8x16<F: Fn(u8) -> u8>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let mut out = [0u8; 16];
        for (dst, &src) in out.iter_mut().zip(a.to_u8x16().iter()) {
            *dst = f(src);
        }
        self.push_v128(V128::from_u8x16(out));
        Ok(())
    }

    fn binop_i8x16<F: Fn(i8, i8) -> i8>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_i8x16(), b.to_i8x16());
        let mut out = [0i8; 16];
        for i in 0..16 {
            out[i] = f(al[i], bl[i]);
        }
        self.push_v128(V128::from_i8x16(out));
        Ok(())
    }

    fn binop_u8x16<F: Fn(u8, u8) -> u8>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_u8x16(), b.to_u8x16());
        let mut out = [0u8; 16];
        for i in 0..16 {
            out[i] = f(al[i], bl[i]);
        }
        self.push_v128(V128::from_u8x16(out));
        Ok(())
    }

    fn unop_i16x8<F: Fn(i16) -> i16>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let mut out = [0i16; 8];
        for (dst, &src) in out.iter_mut().zip(a.to_i16x8().iter()) {
            *dst = f(src);
        }
        self.push_v128(V128::from_i16x8(out));
        Ok(())
    }

    fn binop_i16x8<F: Fn(i16, i16) -> i16>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_i16x8(), b.to_i16x8());
        let mut out = [0i16; 8];
        for i in 0..8 {
            out[i] = f(al[i], bl[i]);
        }
        self.push_v128(V128::from_i16x8(out));
        Ok(())
    }

    fn binop_u16x8<F: Fn(u16, u16) -> u16>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_u16x8(), b.to_u16x8());
        let mut out = [0u16; 8];
        for i in 0..8 {
            out[i] = f(al[i], bl[i]);
        }
        self.push_v128(V128::from_u16x8(out));
        Ok(())
    }

    fn unop_i32x4<F: Fn(i32) -> i32>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let al = a.to_i32x4();
        self.push_v128(V128::from_i32x4([
            f(al[0]),
            f(al[1]),
            f(al[2]),
            f(al[3]),
        ]));
        Ok(())
    }

    fn binop_i32x4<F: Fn(i32, i32) -> i32>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_i32x4(), b.to_i32x4());
        self.push_v128(V128::from_i32x4([
            f(al[0], bl[0]),
            f(al[1], bl[1]),
            f(al[2], bl[2]),
            f(al[3], bl[3]),
        ]));
        Ok(())
    }

    fn binop_u32x4<F: Fn(u32, u32) -> u32>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_u32x4(), b.to_u32x4());
        self.push_v128(V128::from_u32x4([
            f(al[0], bl[0]),
            f(al[1], bl[1]),
            f(al[2], bl[2]),
            f(al[3], bl[3]),
        ]));
        Ok(())
    }

    fn unop_i64x2<F: Fn(i64) -> i64>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let al = a.to_i64x2();
        self.push_v128(V128::from_i64x2([f(al[0]), f(al[1])]));
        Ok(())
    }

    fn binop_i64x2<F: Fn(i64, i64) -> i64>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_i64x2(), b.to_i64x2());
        self.push_v128(V128::from_i64x2([f(al[0], bl[0]), f(al[1], bl[1])]));
        Ok(())
    }

    fn unop_f32x4<F: Fn(f32) -> f32>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let al = a.to_f32x4();
        self.push_v128(V128::from_f32x4([
            f(al[0]),
            f(al[1]),
            f(al[2]),
            f(al[3]),
        ]));
        Ok(())
    }

    fn binop_f32x4<F: Fn(f32, f32) -> f32>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_f32x4(), b.to_f32x4());
        self.push_v128(V128::from_f32x4([
            f(al[0], bl[0]),
            f(al[1], bl[1]),
            f(al[2], bl[2]),
            f(al[3], bl[3]),
        ]));
        Ok(())
    }

    fn cmp_f32x4<F: Fn(f32, f32) -> bool>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_f32x4(), b.to_f32x4());
        self.push_v128(V128::from_u32x4([
            if f(al[0], bl[0]) { u32::MAX } else { 0 },
            if f(al[1], bl[1]) { u32::MAX } else { 0 },
            if f(al[2], bl[2]) { u32::MAX } else { 0 },
            if f(al[3], bl[3]) { u32::MAX } else { 0 },
        ]));
        Ok(())
    }

    fn unop_f64x2<F: Fn(f64) -> f64>(&mut self, op: &'static str, f: F) -> Result<(), SimdError> {
        let a = self.pop_v128(op)?;
        let al = a.to_f64x2();
        self.push_v128(V128::from_f64x2([f(al[0]), f(al[1])]));
        Ok(())
    }

    fn binop_f64x2<F: Fn(f64, f64) -> f64>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_f64x2(), b.to_f64x2());
        self.push_v128(V128::from_f64x2([f(al[0], bl[0]), f(al[1], bl[1])]));
        Ok(())
    }

    fn cmp_f64x2<F: Fn(f64, f64) -> bool>(
        &mut self,
        op: &'static str,
        f: F,
    ) -> Result<(), SimdError> {
        let (a, b) = self.pop_v128_pair(op)?;
        let (al, bl) = (a.to_f64x2(), b.to_f64x2());
        self.push_v128(V128::from_u64x2([
            if f(al[0], bl[0]) { u64::MAX } else { 0 },
            if f(al[1], bl[1]) { u64::MAX } else { 0 },
        ]));
        Ok(())
    }
}

/// Static value type for SIMD instruction signature validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdValType {
    I32,
    I64,
    F32,
    F64,
    V128,
}

/// Static operand signature `(params, results)` for a `SimdOp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimdSignature {
    pub params: &'static [SimdValType],
    pub results: &'static [SimdValType],
}

impl SimdOp {
    /// Encodes this `SimdOp` (including `0xFD` prefix, LEB128 opcode, and immediates) into `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.push(0xFD);
        let mut op = self.opcode();
        loop {
            let mut byte = (op & 0x7F) as u8;
            op >>= 7;
            if op != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if op == 0 {
                break;
            }
        }
        match *self {
            Self::V128Const(v) => out.extend_from_slice(v.as_bytes()),
            Self::I8x16Shuffle(lanes) => out.extend_from_slice(&lanes),
            Self::I8x16ExtractLaneS(l)
            | Self::I8x16ExtractLaneU(l)
            | Self::I8x16ReplaceLane(l)
            | Self::I16x8ExtractLaneS(l)
            | Self::I16x8ExtractLaneU(l)
            | Self::I16x8ReplaceLane(l)
            | Self::I32x4ExtractLane(l)
            | Self::I32x4ReplaceLane(l)
            | Self::I64x2ExtractLane(l)
            | Self::I64x2ReplaceLane(l)
            | Self::F32x4ExtractLane(l)
            | Self::F32x4ReplaceLane(l)
            | Self::F64x2ExtractLane(l)
            | Self::F64x2ReplaceLane(l) => out.push(l),
            _ => {}
        }
    }

    /// Decodes a `0xFD`-prefixed SIMD instruction from a byte slice, returning `(op, total_bytes)`.
    pub fn decode(bytes: &[u8]) -> Result<(Self, usize), SimdError> {
        if bytes.first() != Some(&0xFD) {
            return Err(SimdError::UnknownOpcode {
                opcode: bytes.first().copied().unwrap_or(0) as u32,
            });
        }
        let mut idx = 1usize;
        let mut opcode = 0u32;
        let mut shift = 0u32;
        loop {
            let b = *bytes.get(idx).ok_or(SimdError::TruncatedImmediate {
                opcode,
                expected_bytes: 1,
            })?;
            idx += 1;
            opcode |= ((b & 0x7F) as u32) << shift;
            if (b & 0x80) == 0 {
                break;
            }
            shift += 7;
            if shift >= 32 {
                return Err(SimdError::UnknownOpcode { opcode });
            }
        }
        let (op, imm_len) = Self::from_opcode(opcode, &bytes[idx..])?;
        Ok((op, idx + imm_len))
    }

    /// Returns the static stack signature of this SIMD instruction.
    pub const fn signature(&self) -> SimdSignature {
        use SimdValType as T;
        match self {
            Self::V128Const(_) => SimdSignature {
                params: &[],
                results: &[T::V128],
            },
            Self::I8x16Splat | Self::I16x8Splat | Self::I32x4Splat => SimdSignature {
                params: &[T::I32],
                results: &[T::V128],
            },
            Self::I64x2Splat => SimdSignature {
                params: &[T::I64],
                results: &[T::V128],
            },
            Self::F32x4Splat => SimdSignature {
                params: &[T::F32],
                results: &[T::V128],
            },
            Self::F64x2Splat => SimdSignature {
                params: &[T::F64],
                results: &[T::V128],
            },
            Self::I8x16ExtractLaneS(_)
            | Self::I8x16ExtractLaneU(_)
            | Self::I16x8ExtractLaneS(_)
            | Self::I16x8ExtractLaneU(_)
            | Self::I32x4ExtractLane(_)
            | Self::V128AnyTrue
            | Self::I8x16AllTrue
            | Self::I8x16Bitmask
            | Self::I16x8AllTrue
            | Self::I16x8Bitmask
            | Self::I32x4AllTrue
            | Self::I32x4Bitmask
            | Self::I64x2AllTrue
            | Self::I64x2Bitmask => SimdSignature {
                params: &[T::V128],
                results: &[T::I32],
            },
            Self::I64x2ExtractLane(_) => SimdSignature {
                params: &[T::V128],
                results: &[T::I64],
            },
            Self::F32x4ExtractLane(_) => SimdSignature {
                params: &[T::V128],
                results: &[T::F32],
            },
            Self::F64x2ExtractLane(_) => SimdSignature {
                params: &[T::V128],
                results: &[T::F64],
            },
            Self::I8x16ReplaceLane(_)
            | Self::I16x8ReplaceLane(_)
            | Self::I32x4ReplaceLane(_)
            | Self::I8x16Shl
            | Self::I8x16ShrS
            | Self::I8x16ShrU
            | Self::I16x8Shl
            | Self::I16x8ShrS
            | Self::I16x8ShrU
            | Self::I32x4Shl
            | Self::I32x4ShrS
            | Self::I32x4ShrU
            | Self::I64x2Shl
            | Self::I64x2ShrS
            | Self::I64x2ShrU => SimdSignature {
                params: &[T::V128, T::I32],
                results: &[T::V128],
            },
            Self::I64x2ReplaceLane(_) => SimdSignature {
                params: &[T::V128, T::I64],
                results: &[T::V128],
            },
            Self::F32x4ReplaceLane(_) => SimdSignature {
                params: &[T::V128, T::F32],
                results: &[T::V128],
            },
            Self::F64x2ReplaceLane(_) => SimdSignature {
                params: &[T::V128, T::F64],
                results: &[T::V128],
            },
            Self::V128Not
            | Self::I8x16Abs
            | Self::I8x16Neg
            | Self::I8x16Popcnt
            | Self::I16x8ExtAddPairwiseI8x16S
            | Self::I16x8ExtAddPairwiseI8x16U
            | Self::I16x8Abs
            | Self::I16x8Neg
            | Self::I16x8ExtendLowI8x16S
            | Self::I16x8ExtendHighI8x16S
            | Self::I16x8ExtendLowI8x16U
            | Self::I16x8ExtendHighI8x16U
            | Self::I32x4ExtAddPairwiseI16x8S
            | Self::I32x4ExtAddPairwiseI16x8U
            | Self::I32x4Abs
            | Self::I32x4Neg
            | Self::I32x4ExtendLowI16x8S
            | Self::I32x4ExtendHighI16x8S
            | Self::I32x4ExtendLowI16x8U
            | Self::I32x4ExtendHighI16x8U
            | Self::I64x2Abs
            | Self::I64x2Neg
            | Self::I64x2ExtendLowI32x4S
            | Self::I64x2ExtendHighI32x4S
            | Self::I64x2ExtendLowI32x4U
            | Self::I64x2ExtendHighI32x4U
            | Self::F32x4Ceil
            | Self::F32x4Floor
            | Self::F32x4Trunc
            | Self::F32x4Nearest
            | Self::F32x4Abs
            | Self::F32x4Neg
            | Self::F32x4Sqrt
            | Self::F64x2Ceil
            | Self::F64x2Floor
            | Self::F64x2Trunc
            | Self::F64x2Nearest
            | Self::F64x2Abs
            | Self::F64x2Neg
            | Self::F64x2Sqrt
            | Self::I32x4TruncSatF32x4S
            | Self::I32x4TruncSatF32x4U
            | Self::F32x4ConvertI32x4S
            | Self::F32x4ConvertI32x4U
            | Self::I32x4TruncSatF64x2SZero
            | Self::I32x4TruncSatF64x2UZero
            | Self::F64x2ConvertLowI32x4S
            | Self::F64x2ConvertLowI32x4U
            | Self::F32x4DemoteF64x2Zero
            | Self::F64x2PromoteLowF32x4
            | Self::I32x4RelaxedTruncF32x4S
            | Self::I32x4RelaxedTruncF32x4U
            | Self::I32x4RelaxedTruncF64x2SZero
            | Self::I32x4RelaxedTruncF64x2UZero => SimdSignature {
                params: &[T::V128],
                results: &[T::V128],
            },
            Self::V128Bitselect
            | Self::F32x4RelaxedMadd
            | Self::F32x4RelaxedNmadd
            | Self::F64x2RelaxedMadd
            | Self::F64x2RelaxedNmadd
            | Self::I8x16RelaxedLaneselect
            | Self::I16x8RelaxedLaneselect
            | Self::I32x4RelaxedLaneselect
            | Self::I64x2RelaxedLaneselect
            | Self::I32x4RelaxedDotI8x16I7x16AddS => SimdSignature {
                params: &[T::V128, T::V128, T::V128],
                results: &[T::V128],
            },
            _ => SimdSignature {
                params: &[T::V128, T::V128],
                results: &[T::V128],
            },
        }
    }
}

// ============================================================================
// Section 2: WasmGC Typed Heap, Subtype Hierarchy & Mark-Sweep GC
// ============================================================================

/// Error produced by WasmGC type validation, heap allocation, or execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GcError {
    /// Referenced type ID does not exist in the registry.
    UnknownType(GcTypeId),
    /// Attempted to subtype a `sub final` type.
    CannotSubtypeFinal {
        sub_type: GcTypeId,
        super_type: GcTypeId,
    },
    /// WasmGC 1.0 allows at most one declared supertype per subtype.
    TooManySupertypes { sub_type: GcTypeId, count: usize },
    /// Supertype declaration creates an invalid forward reference or cycle.
    InvalidSupertypeCycle {
        sub_type: GcTypeId,
        super_type: GcTypeId,
    },
    /// Composite type does not satisfy structural subtyping against its supertype.
    IncompatibleSubtype {
        sub_type: GcTypeId,
        super_type: GcTypeId,
        reason: String,
    },
    /// Expected a struct type but found another composite kind.
    NotAStructType(GcTypeId),
    /// Expected an array type but found another composite kind.
    NotAnArrayType(GcTypeId),
    /// Field index out of range for the struct type.
    FieldOutOfBounds {
        type_id: GcTypeId,
        field_index: u32,
        field_count: usize,
    },
    /// Attempted to mutate an immutable struct field or array element.
    ImmutableField { type_id: GcTypeId, index: u32 },
    /// Field or element value did not match the declared storage type.
    FieldTypeMismatch {
        type_id: GcTypeId,
        index: u32,
        expected: String,
        actual: String,
    },
    /// Dereferenced a null reference (Wasm trap: null reference).
    NullReference { op: &'static str },
    /// Dereferenced a freed or invalid heap handle.
    InvalidHeapRef(GcHeapId),
    /// Array index or range exceeded array length.
    ArrayOutOfBounds { index: u64, len: u64 },
    /// `ref.cast` failed at runtime (Wasm trap: cast failure).
    CastFailure {
        actual: String,
        target: String,
    },
    /// Attempted to use a packed instruction on an unpacked field or vice versa.
    PackedMismatch {
        type_id: GcTypeId,
        op: &'static str,
    },
    /// Operand stack underflow in `GcExecutor`.
    StackUnderflow {
        op: &'static str,
        expected: usize,
        actual: usize,
    },
    /// Operand stack value had an unexpected type.
    StackTypeMismatch {
        op: &'static str,
        expected: &'static str,
        actual: &'static str,
    },
    /// Allocation size exceeded configured heap limit.
    HeapLimitExceeded { requested: usize, limit: usize },
}

impl fmt::Display for GcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownType(id) => write!(f, "unknown GC type {}", id.0),
            Self::CannotSubtypeFinal {
                sub_type,
                super_type,
            } => write!(
                f,
                "type {} cannot subtype final type {}",
                sub_type.0, super_type.0
            ),
            Self::TooManySupertypes { sub_type, count } => write!(
                f,
                "type {} declares {count} supertypes (WasmGC allows at most 1)",
                sub_type.0
            ),
            Self::InvalidSupertypeCycle {
                sub_type,
                super_type,
            } => write!(
                f,
                "type {} cannot declare supertype {} (cycle or forward reference)",
                sub_type.0, super_type.0
            ),
            Self::IncompatibleSubtype {
                sub_type,
                super_type,
                reason,
            } => write!(
                f,
                "type {} is not a valid subtype of {}: {reason}",
                sub_type.0, super_type.0
            ),
            Self::NotAStructType(id) => write!(f, "type {} is not a struct type", id.0),
            Self::NotAnArrayType(id) => write!(f, "type {} is not an array type", id.0),
            Self::FieldOutOfBounds {
                type_id,
                field_index,
                field_count,
            } => write!(
                f,
                "field {field_index} out of bounds for struct {} ({field_count} fields)",
                type_id.0
            ),
            Self::ImmutableField { type_id, index } => {
                write!(f, "field/element {index} of type {} is immutable", type_id.0)
            }
            Self::FieldTypeMismatch {
                type_id,
                index,
                expected,
                actual,
            } => write!(
                f,
                "type mismatch at field/element {index} of type {}: expected {expected}, got {actual}",
                type_id.0
            ),
            Self::NullReference { op } => write!(f, "null reference trap in {op}"),
            Self::InvalidHeapRef(id) => {
                write!(f, "invalid or collected GC heap reference #{} (gen {})", id.index, id.generation)
            }
            Self::ArrayOutOfBounds { index, len } => {
                write!(f, "array index/range {index} out of bounds for length {len}")
            }
            Self::CastFailure { actual, target } => {
                write!(f, "ref.cast failure: cannot cast {actual} to {target}")
            }
            Self::PackedMismatch { type_id, op } => {
                write!(f, "packed/unpacked mismatch in {op} for type {}", type_id.0)
            }
            Self::StackUnderflow {
                op,
                expected,
                actual,
            } => write!(
                f,
                "GC stack underflow in {op}: expected {expected}, found {actual}"
            ),
            Self::StackTypeMismatch {
                op,
                expected,
                actual,
            } => write!(
                f,
                "GC stack type mismatch in {op}: expected {expected}, found {actual}"
            ),
            Self::HeapLimitExceeded { requested, limit } => write!(
                f,
                "GC heap limit exceeded: requested {requested} > limit {limit}"
            ),
        }
    }
}

impl std::error::Error for GcError {}

/// Unique index of a concrete defined type in `GcTypeRegistry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GcTypeId(pub u32);

/// Unique identifier for a recursive type group (`rec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecGroupId(pub u32);

/// Generational handle to a GC-managed object on `GcHeap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GcHeapId {
    pub index: u32,
    pub generation: u32,
}

/// WebAssembly GC heap type hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeapType {
    /// Top of the internal GC hierarchy (`any`).
    Any,
    /// Comparable references (`eq <: any`).
    Eq,
    /// Unboxed 31-bit integers (`i31 <: eq`).
    I31,
    /// Abstract supertype of all structs (`struct <: eq`).
    Struct,
    /// Abstract supertype of all arrays (`array <: eq`).
    Array,
    /// Bottom type of the internal hierarchy (`none`).
    None,
    /// Top of the function reference hierarchy (`func`).
    Func,
    /// Bottom of the function reference hierarchy (`nofunc`).
    NoFunc,
    /// Top of the external reference hierarchy (`extern`).
    Extern,
    /// Bottom of the external reference hierarchy (`noextern`).
    NoExtern,
    /// Concrete defined struct, array, or function type.
    Concrete(GcTypeId),
}

impl fmt::Display for HeapType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Any => f.write_str("any"),
            Self::Eq => f.write_str("eq"),
            Self::I31 => f.write_str("i31"),
            Self::Struct => f.write_str("struct"),
            Self::Array => f.write_str("array"),
            Self::None => f.write_str("none"),
            Self::Func => f.write_str("func"),
            Self::NoFunc => f.write_str("nofunc"),
            Self::Extern => f.write_str("extern"),
            Self::NoExtern => f.write_str("noextern"),
            Self::Concrete(id) => write!(f, "type({})", id.0),
        }
    }
}

/// Value type in WasmGC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GcValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref { nullable: bool, heap_type: HeapType },
}

impl GcValType {
    /// Convenience constructor for a nullable reference type `(ref null ht)`.
    pub const fn ref_null(heap_type: HeapType) -> Self {
        Self::Ref {
            nullable: true,
            heap_type,
        }
    }

    /// Convenience constructor for a non-null reference type `(ref ht)`.
    pub const fn ref_non_null(heap_type: HeapType) -> Self {
        Self::Ref {
            nullable: false,
            heap_type,
        }
    }

    /// Returns `true` if this type has a default value (numeric or nullable ref).
    pub const fn is_defaultable(self) -> bool {
        match self {
            Self::I32 | Self::I64 | Self::F32 | Self::F64 | Self::V128 => true,
            Self::Ref { nullable, .. } => nullable,
        }
    }
}

impl fmt::Display for GcValType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I32 => f.write_str("i32"),
            Self::I64 => f.write_str("i64"),
            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),
            Self::V128 => f.write_str("v128"),
            Self::Ref {
                nullable: true,
                heap_type,
            } => write!(f, "(ref null {heap_type})"),
            Self::Ref {
                nullable: false,
                heap_type,
            } => write!(f, "(ref {heap_type})"),
        }
    }
}

/// Storage type for struct fields and array elements (supports packed `i8`/`i16`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageType {
    /// Unpacked value type.
    Val(GcValType),
    /// Packed 8-bit integer (`i8`), accessed via `_s`/`_u` variants.
    PackedI8,
    /// Packed 16-bit integer (`i16`), accessed via `_s`/`_u` variants.
    PackedI16,
}

impl StorageType {
    /// Returns `true` if this storage type is packed (`i8` or `i16`).
    pub const fn is_packed(self) -> bool {
        matches!(self, Self::PackedI8 | Self::PackedI16)
    }

    /// Returns the unpacked value type produced when reading this storage slot.
    pub const fn unpacked(self) -> GcValType {
        match self {
            Self::Val(v) => v,
            Self::PackedI8 | Self::PackedI16 => GcValType::I32,
        }
    }

    /// Returns `true` if this storage type has a default zero/null value.
    pub const fn is_defaultable(self) -> bool {
        match self {
            Self::Val(v) => v.is_defaultable(),
            Self::PackedI8 | Self::PackedI16 => true,
        }
    }
}

impl fmt::Display for StorageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Val(v) => write!(f, "{v}"),
            Self::PackedI8 => f.write_str("i8"),
            Self::PackedI16 => f.write_str("i16"),
        }
    }
}

/// A struct field or array element descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FieldType {
    pub storage: StorageType,
    pub mutable: bool,
}

impl FieldType {
    /// Creates an immutable field with the given storage type.
    pub const fn immutable(storage: StorageType) -> Self {
        Self {
            storage,
            mutable: false,
        }
    }

    /// Creates a mutable field with the given storage type.
    pub const fn mutable(storage: StorageType) -> Self {
        Self {
            storage,
            mutable: true,
        }
    }
}

/// WasmGC struct composite type definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StructType {
    pub fields: Vec<FieldType>,
}

impl StructType {
    /// Creates a new `StructType` from its field descriptors.
    pub fn new(fields: Vec<FieldType>) -> Self {
        Self { fields }
    }
}

/// WasmGC array composite type definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArrayType {
    pub element: FieldType,
}

impl ArrayType {
    /// Creates a new `ArrayType` with the given element descriptor.
    pub const fn new(element: FieldType) -> Self {
        Self { element }
    }
}

/// WasmGC function signature composite type definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FuncSigType {
    pub params: Vec<GcValType>,
    pub results: Vec<GcValType>,
}

/// Composite type inside a `SubType`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CompositeType {
    Struct(StructType),
    Array(ArrayType),
    Func(FuncSigType),
}

/// A `sub` or `sub final` type definition inside a recursive group (`rec`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubType {
    pub is_final: bool,
    pub super_types: Vec<GcTypeId>,
    pub composite: CompositeType,
}

impl SubType {
    /// Creates a final (`sub final`) type with no supertype.
    pub fn final_type(composite: CompositeType) -> Self {
        Self {
            is_final: true,
            super_types: Vec::new(),
            composite,
        }
    }

    /// Creates a non-final (`sub`) type with optional supertype.
    pub fn extensible(super_type: Option<GcTypeId>, composite: CompositeType) -> Self {
        Self {
            is_final: false,
            super_types: super_type.into_iter().collect(),
            composite,
        }
    }

    /// Creates a final (`sub final`) type extending `super_type`.
    pub fn final_subtype(super_type: GcTypeId, composite: CompositeType) -> Self {
        Self {
            is_final: true,
            super_types: vec![super_type],
            composite,
        }
    }
}

/// A recursive type group (`rec`) registered in `GcTypeRegistry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecGroup {
    pub id: RecGroupId,
    pub types: Vec<GcTypeId>,
}

/// Registry for WasmGC `rec` groups, `sub` / `sub final` definitions, and subtype checking.
#[derive(Debug, Clone, Default)]
pub struct GcTypeRegistry {
    types: Vec<SubType>,
    rec_groups: Vec<RecGroup>,
    type_to_rec_group: HashMap<GcTypeId, RecGroupId>,
}

impl GcTypeRegistry {
    /// Creates an empty WasmGC type registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of defined concrete types.
    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// Returns `true` if no types are defined.
    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    /// Looks up a defined `SubType` by ID.
    pub fn get(&self, id: GcTypeId) -> Option<&SubType> {
        self.types.get(id.0 as usize)
    }

    /// Returns the `RecGroupId` containing `id`.
    pub fn rec_group_of(&self, id: GcTypeId) -> Option<RecGroupId> {
        self.type_to_rec_group.get(&id).copied()
    }

    /// Returns all registered `RecGroup`s.
    pub fn rec_groups(&self) -> &[RecGroup] {
        &self.rec_groups
    }

    /// Defines a singleton `rec` group containing a single `SubType` and returns its `GcTypeId`.
    pub fn define_type(&mut self, sub: SubType) -> Result<GcTypeId, GcError> {
        let base = GcTypeId(self.types.len() as u32);
        self.define_rec_group(vec![sub])?;
        Ok(base)
    }

    /// Defines a recursive group (`rec`) of mutually-referencing types and validates all
    /// declared subtype relationships according to the WasmGC specification.
    pub fn define_rec_group(
        &mut self,
        subtypes: Vec<SubType>,
    ) -> Result<(RecGroupId, Vec<GcTypeId>), GcError> {
        let start_idx = self.types.len();
        let group_id = RecGroupId(self.rec_groups.len() as u32);
        let mut ids = Vec::with_capacity(subtypes.len());

        // Tentatively insert types so mutually recursive references within the rec group resolve.
        for (offset, sub) in subtypes.iter().enumerate() {
            let id = GcTypeId((start_idx + offset) as u32);
            ids.push(id);
            self.types.push(sub.clone());
            self.type_to_rec_group.insert(id, group_id);
        }

        // Validate every subtype in the new group. Roll back on any error.
        if let Err(err) = self.validate_range(start_idx, self.types.len()) {
            self.types.truncate(start_idx);
            for id in &ids {
                self.type_to_rec_group.remove(id);
            }
            return Err(err);
        }

        self.rec_groups.push(RecGroup {
            id: group_id,
            types: ids.clone(),
        });
        Ok((group_id, ids))
    }

    fn validate_range(&self, start: usize, end: usize) -> Result<(), GcError> {
        for idx in start..end {
            let id = GcTypeId(idx as u32);
            let sub = &self.types[idx];
            if sub.super_types.len() > 1 {
                return Err(GcError::TooManySupertypes {
                    sub_type: id,
                    count: sub.super_types.len(),
                });
            }
            if let Some(&sup_id) = sub.super_types.first() {
                if sup_id.0 as usize >= idx {
                    return Err(GcError::InvalidSupertypeCycle {
                        sub_type: id,
                        super_type: sup_id,
                    });
                }
                let sup = self.get(sup_id).ok_or(GcError::UnknownType(sup_id))?;
                if sup.is_final {
                    return Err(GcError::CannotSubtypeFinal {
                        sub_type: id,
                        super_type: sup_id,
                    });
                }
                self.validate_composite_subtype(id, &sub.composite, sup_id, &sup.composite)?;
            }
        }
        Ok(())
    }

    fn validate_composite_subtype(
        &self,
        sub_id: GcTypeId,
        sub: &CompositeType,
        sup_id: GcTypeId,
        sup: &CompositeType,
    ) -> Result<(), GcError> {
        match (sub, sup) {
            (CompositeType::Struct(sub_s), CompositeType::Struct(sup_s)) => {
                if sub_s.fields.len() < sup_s.fields.len() {
                    return Err(GcError::IncompatibleSubtype {
                        sub_type: sub_id,
                        super_type: sup_id,
                        reason: format!(
                            "struct has {} fields, fewer than supertype's {} fields",
                            sub_s.fields.len(),
                            sup_s.fields.len()
                        ),
                    });
                }
                for (i, (sub_f, sup_f)) in
                    sub_s.fields.iter().zip(sup_s.fields.iter()).enumerate()
                {
                    if !self.is_field_subtype(*sub_f, *sup_f) {
                        return Err(GcError::IncompatibleSubtype {
                            sub_type: sub_id,
                            super_type: sup_id,
                            reason: format!(
                                "field {i} ({}, mut={}) is not a subtype of ({}, mut={})",
                                sub_f.storage, sub_f.mutable, sup_f.storage, sup_f.mutable
                            ),
                        });
                    }
                }
                Ok(())
            }
            (CompositeType::Array(sub_a), CompositeType::Array(sup_a)) => {
                if !self.is_field_subtype(sub_a.element, sup_a.element) {
                    return Err(GcError::IncompatibleSubtype {
                        sub_type: sub_id,
                        super_type: sup_id,
                        reason: format!(
                            "array element ({}, mut={}) is not a subtype of ({}, mut={})",
                            sub_a.element.storage,
                            sub_a.element.mutable,
                            sup_a.element.storage,
                            sup_a.element.mutable
                        ),
                    });
                }
                Ok(())
            }
            (CompositeType::Func(sub_f), CompositeType::Func(sup_f)) => {
                if sub_f.params.len() != sup_f.params.len()
                    || sub_f.results.len() != sup_f.results.len()
                {
                    return Err(GcError::IncompatibleSubtype {
                        sub_type: sub_id,
                        super_type: sup_id,
                        reason: "function arity mismatch".to_string(),
                    });
                }
                // Parameters are contravariant: sup_param <: sub_param.
                for (i, (&sp, &bp)) in sup_f.params.iter().zip(sub_f.params.iter()).enumerate() {
                    if !self.is_val_subtype(sp, bp) {
                        return Err(GcError::IncompatibleSubtype {
                            sub_type: sub_id,
                            super_type: sup_id,
                            reason: format!(
                                "parameter {i} fails contravariance: supertype {sp} is not subtype of {bp}"
                            ),
                        });
                    }
                }
                // Results are covariant: sub_result <: sup_result.
                for (i, (&sr, &br)) in sub_f.results.iter().zip(sup_f.results.iter()).enumerate() {
                    if !self.is_val_subtype(sr, br) {
                        return Err(GcError::IncompatibleSubtype {
                            sub_type: sub_id,
                            super_type: sup_id,
                            reason: format!(
                                "result {i} fails covariance: subtype {sr} is not subtype of {br}"
                            ),
                        });
                    }
                }
                Ok(())
            }
            _ => Err(GcError::IncompatibleSubtype {
                sub_type: sub_id,
                super_type: sup_id,
                reason: "composite type kind mismatch (struct/array/func)".to_string(),
            }),
        }
    }

    /// Checks field subtyping: immutable fields are covariant; mutable fields are invariant.
    pub fn is_field_subtype(&self, sub: FieldType, sup: FieldType) -> bool {
        if sub.mutable != sup.mutable {
            return false;
        }
        if sub.mutable {
            self.is_storage_subtype(sub.storage, sup.storage)
                && self.is_storage_subtype(sup.storage, sub.storage)
        } else {
            self.is_storage_subtype(sub.storage, sup.storage)
        }
    }

    /// Checks storage type subtyping.
    pub fn is_storage_subtype(&self, sub: StorageType, sup: StorageType) -> bool {
        match (sub, sup) {
            (StorageType::PackedI8, StorageType::PackedI8)
            | (StorageType::PackedI16, StorageType::PackedI16) => true,
            (StorageType::Val(a), StorageType::Val(b)) => self.is_val_subtype(a, b),
            _ => false,
        }
    }

    /// Checks value type subtyping (`sub <: sup`).
    pub fn is_val_subtype(&self, sub: GcValType, sup: GcValType) -> bool {
        match (sub, sup) {
            (GcValType::I32, GcValType::I32)
            | (GcValType::I64, GcValType::I64)
            | (GcValType::F32, GcValType::F32)
            | (GcValType::F64, GcValType::F64)
            | (GcValType::V128, GcValType::V128) => true,
            (
                GcValType::Ref {
                    nullable: n1,
                    heap_type: h1,
                },
                GcValType::Ref {
                    nullable: n2,
                    heap_type: h2,
                },
            ) => (!n1 || n2) && self.is_heap_subtype(h1, h2),
            _ => false,
        }
    }

    /// Checks concrete type inheritance (`sub <: sup`) along the declared supertype chain.
    pub fn is_subtype_of(&self, sub: GcTypeId, sup: GcTypeId) -> bool {
        let mut cur = sub;
        loop {
            if cur == sup {
                return true;
            }
            match self.get(cur).and_then(|t| t.super_types.first().copied()) {
                Some(parent) => cur = parent,
                None => return false,
            }
        }
    }

    /// Returns the inheritance depth of a concrete type (0 for root types).
    pub fn type_depth(&self, id: GcTypeId) -> usize {
        let mut depth = 0usize;
        let mut cur = id;
        while let Some(parent) = self.get(cur).and_then(|t| t.super_types.first().copied()) {
            depth += 1;
            cur = parent;
        }
        depth
    }

    /// Checks heap type subtyping across both abstract and concrete WasmGC hierarchies.
    pub fn is_heap_subtype(&self, sub: HeapType, sup: HeapType) -> bool {
        if sub == sup {
            return true;
        }
        match (sub, sup) {
            // Internal hierarchy: none <: {i31, struct, array, concrete struct/array} <: eq <: any
            (HeapType::Eq | HeapType::I31 | HeapType::Struct | HeapType::Array | HeapType::None, HeapType::Any) => true,
            (HeapType::I31 | HeapType::Struct | HeapType::Array | HeapType::None, HeapType::Eq) => true,
            (HeapType::None, HeapType::I31 | HeapType::Struct | HeapType::Array) => true,
            (HeapType::None, HeapType::Concrete(id)) => matches!(
                self.get(id).map(|t| &t.composite),
                Some(CompositeType::Struct(_) | CompositeType::Array(_))
            ),
            (HeapType::Concrete(id), HeapType::Any | HeapType::Eq) => matches!(
                self.get(id).map(|t| &t.composite),
                Some(CompositeType::Struct(_) | CompositeType::Array(_))
            ),
            (HeapType::Concrete(id), HeapType::Struct) => {
                matches!(self.get(id).map(|t| &t.composite), Some(CompositeType::Struct(_)))
            }
            (HeapType::Concrete(id), HeapType::Array) => {
                matches!(self.get(id).map(|t| &t.composite), Some(CompositeType::Array(_)))
            }

            // Function hierarchy: nofunc <: concrete func <: func
            (HeapType::NoFunc, HeapType::Func) => true,
            (HeapType::NoFunc, HeapType::Concrete(id)) => {
                matches!(self.get(id).map(|t| &t.composite), Some(CompositeType::Func(_)))
            }
            (HeapType::Concrete(id), HeapType::Func) => {
                matches!(self.get(id).map(|t| &t.composite), Some(CompositeType::Func(_)))
            }

            // External hierarchy: noextern <: extern
            (HeapType::NoExtern, HeapType::Extern) => true,

            // Concrete <: Concrete
            (HeapType::Concrete(a), HeapType::Concrete(b)) => self.is_subtype_of(a, b),

            _ => false,
        }
    }

    /// Returns the struct type definition if `id` is a struct.
    pub fn get_struct(&self, id: GcTypeId) -> Result<&StructType, GcError> {
        let sub = self.get(id).ok_or(GcError::UnknownType(id))?;
        match &sub.composite {
            CompositeType::Struct(s) => Ok(s),
            _ => Err(GcError::NotAStructType(id)),
        }
    }

    /// Returns the array type definition if `id` is an array.
    pub fn get_array(&self, id: GcTypeId) -> Result<&ArrayType, GcError> {
        let sub = self.get(id).ok_or(GcError::UnknownType(id))?;
        match &sub.composite {
            CompositeType::Array(a) => Ok(a),
            _ => Err(GcError::NotAnArrayType(id)),
        }
    }
}

/// Unboxed 31-bit integer reference (`i31ref`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct I31Ref {
    bits: u32,
}

impl I31Ref {
    /// Mask retaining the lower 31 bits.
    pub const MASK: u32 = 0x7FFF_FFFF;

    /// Wraps an `i32` into an `I31Ref` by masking to 31 bits (`ref.i31`).
    pub const fn new(val: i32) -> Self {
        Self {
            bits: (val as u32) & Self::MASK,
        }
    }

    /// Extracts the signed 31-bit value sign-extended to `i32` (`i31.get_s`).
    pub const fn get_s(self) -> i32 {
        ((self.bits << 1) as i32) >> 1
    }

    /// Extracts the unsigned 31-bit value zero-extended to `u32` (`i31.get_u`).
    pub const fn get_u(self) -> u32 {
        self.bits
    }
}

/// Runtime reference value in WasmGC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GcRef {
    /// Null reference annotated with its static bottom/target heap type.
    Null(HeapType),
    /// Unboxed 31-bit integer reference (`i31`).
    I31(I31Ref),
    /// Reference to a GC-heap-allocated struct or array.
    Object(GcHeapId),
    /// Function reference with its concrete `GcTypeId` and function index.
    Func { type_id: GcTypeId, func_idx: u32 },
    /// External host reference.
    Extern(u64),
    /// Externalized internal reference (`extern.convert_any`).
    Externalized(Option<GcHeapId>),
}

impl GcRef {
    /// Returns `true` if this reference is null.
    pub const fn is_null(self) -> bool {
        matches!(self, Self::Null(_))
    }
}

/// Runtime value stored in WasmGC structs, arrays, and the `GcExecutor` stack.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GcVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    V128(V128),
    Ref(GcRef),
}

impl GcVal {
    /// Human-readable type name for diagnostics.
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::I32(_) => "i32",
            Self::I64(_) => "i64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::V128(_) => "v128",
            Self::Ref(_) => "ref",
        }
    }

    /// Returns the default zero/null value for a `GcValType`, or `None` if non-nullable ref.
    pub const fn default_for(ty: GcValType) -> Option<Self> {
        match ty {
            GcValType::I32 => Some(Self::I32(0)),
            GcValType::I64 => Some(Self::I64(0)),
            GcValType::F32 => Some(Self::F32(0.0)),
            GcValType::F64 => Some(Self::F64(0.0)),
            GcValType::V128 => Some(Self::V128(V128::ZERO)),
            GcValType::Ref {
                nullable: true,
                heap_type,
            } => Some(Self::Ref(GcRef::Null(heap_type))),
            GcValType::Ref {
                nullable: false, ..
            } => None,
        }
    }

    /// Returns the default value for a `StorageType`.
    pub const fn default_for_storage(storage: StorageType) -> Option<Self> {
        match storage {
            StorageType::Val(v) => Self::default_for(v),
            StorageType::PackedI8 | StorageType::PackedI16 => Some(Self::I32(0)),
        }
    }
}

/// A heap-allocated WasmGC object (struct or array).
#[derive(Debug, Clone, PartialEq)]
pub enum GcObject {
    Struct {
        type_id: GcTypeId,
        fields: Vec<GcVal>,
    },
    Array {
        type_id: GcTypeId,
        elements: Vec<GcVal>,
    },
}

impl GcObject {
    /// Returns the concrete `GcTypeId` of this heap object.
    pub const fn type_id(&self) -> GcTypeId {
        match self {
            Self::Struct { type_id, .. } | Self::Array { type_id, .. } => *type_id,
        }
    }

    /// Approximate byte footprint of this object for GC accounting.
    pub fn byte_size(&self) -> usize {
        match self {
            Self::Struct { fields, .. } => 24 + fields.len() * 24,
            Self::Array { elements, .. } => 24 + elements.len() * 24,
        }
    }
}

#[derive(Debug, Clone)]
struct GcSlot {
    generation: u32,
    marked: bool,
    object: Option<GcObject>,
}

/// Statistics returned by a mark-and-sweep GC cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GcCollectionStats {
    /// Number of reachable objects marked live.
    pub marked: usize,
    /// Number of unreachable objects swept and reclaimed.
    pub swept: usize,
    /// Total live objects remaining after collection.
    pub live_after: usize,
    /// Estimated bytes reclaimed during this cycle.
    pub bytes_reclaimed: usize,
}

/// Generational typed heap with mark-and-sweep garbage collection for WasmGC.
#[derive(Debug, Clone)]
pub struct GcHeap {
    slots: Vec<GcSlot>,
    free_list: Vec<u32>,
    roots: Vec<GcRef>,
    live_objects: usize,
    total_allocations: u64,
    total_collections: u64,
    total_reclaimed: u64,
    heap_bytes: usize,
    max_heap_bytes: usize,
}

impl Default for GcHeap {
    fn default() -> Self {
        Self::new(64 * 1024 * 1024)
    }
}

impl GcHeap {
    /// Creates a new `GcHeap` with the given maximum estimated byte capacity.
    pub fn new(max_heap_bytes: usize) -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
            roots: Vec::new(),
            live_objects: 0,
            total_allocations: 0,
            total_collections: 0,
            total_reclaimed: 0,
            heap_bytes: 0,
            max_heap_bytes,
        }
    }

    /// Number of currently live heap objects.
    pub fn live_objects(&self) -> usize {
        self.live_objects
    }

    /// Total objects allocated over the lifetime of this heap.
    pub fn total_allocations(&self) -> u64 {
        self.total_allocations
    }

    /// Total GC cycles completed.
    pub fn total_collections(&self) -> u64 {
        self.total_collections
    }

    /// Total objects reclaimed across all GC cycles.
    pub fn total_reclaimed(&self) -> u64 {
        self.total_reclaimed
    }

    /// Current estimated live heap bytes.
    pub fn heap_bytes(&self) -> usize {
        self.heap_bytes
    }

    /// Registers a persistent GC root.
    pub fn add_root(&mut self, r: GcRef) {
        self.roots.push(r);
    }

    /// Removes the first matching persistent GC root.
    pub fn remove_root(&mut self, r: GcRef) -> bool {
        if let Some(pos) = self.roots.iter().position(|&x| x == r) {
            self.roots.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Clears all persistent GC roots.
    pub fn clear_roots(&mut self) {
        self.roots.clear();
    }

    /// Returns `true` if `id` points to a currently live object.
    pub fn is_live(&self, id: GcHeapId) -> bool {
        self.slots
            .get(id.index as usize)
            .is_some_and(|s| s.generation == id.generation && s.object.is_some())
    }

    /// Borrows a live object by `GcHeapId`.
    pub fn get_object(&self, id: GcHeapId) -> Result<&GcObject, GcError> {
        let slot = self
            .slots
            .get(id.index as usize)
            .ok_or(GcError::InvalidHeapRef(id))?;
        if slot.generation != id.generation {
            return Err(GcError::InvalidHeapRef(id));
        }
        slot.object.as_ref().ok_or(GcError::InvalidHeapRef(id))
    }

    fn get_object_mut(&mut self, id: GcHeapId) -> Result<&mut GcObject, GcError> {
        let slot = self
            .slots
            .get_mut(id.index as usize)
            .ok_or(GcError::InvalidHeapRef(id))?;
        if slot.generation != id.generation {
            return Err(GcError::InvalidHeapRef(id));
        }
        slot.object.as_mut().ok_or(GcError::InvalidHeapRef(id))
    }

    fn alloc_raw(&mut self, obj: GcObject) -> Result<GcHeapId, GcError> {
        let sz = obj.byte_size();
        if self.heap_bytes.saturating_add(sz) > self.max_heap_bytes {
            return Err(GcError::HeapLimitExceeded {
                requested: self.heap_bytes.saturating_add(sz),
                limit: self.max_heap_bytes,
            });
        }
        self.heap_bytes += sz;
        self.live_objects += 1;
        self.total_allocations += 1;

        if let Some(idx) = self.free_list.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.generation = slot.generation.wrapping_add(1);
            slot.marked = false;
            slot.object = Some(obj);
            Ok(GcHeapId {
                index: idx,
                generation: slot.generation,
            })
        } else {
            let idx = self.slots.len() as u32;
            self.slots.push(GcSlot {
                generation: 1,
                marked: false,
                object: Some(obj),
            });
            Ok(GcHeapId {
                index: idx,
                generation: 1,
            })
        }
    }

    /// Validates that `val` is assignable to `storage` under `registry`.
    pub fn check_val_for_storage(
        &self,
        registry: &GcTypeRegistry,
        val: GcVal,
        storage: StorageType,
        type_id: GcTypeId,
        index: u32,
    ) -> Result<GcVal, GcError> {
        match (storage, val) {
            (StorageType::PackedI8, GcVal::I32(v)) => Ok(GcVal::I32((v as u8) as i32)),
            (StorageType::PackedI16, GcVal::I32(v)) => Ok(GcVal::I32((v as u16) as i32)),
            (StorageType::Val(GcValType::I32), GcVal::I32(v)) => Ok(GcVal::I32(v)),
            (StorageType::Val(GcValType::I64), GcVal::I64(v)) => Ok(GcVal::I64(v)),
            (StorageType::Val(GcValType::F32), GcVal::F32(v)) => Ok(GcVal::F32(v)),
            (StorageType::Val(GcValType::F64), GcVal::F64(v)) => Ok(GcVal::F64(v)),
            (StorageType::Val(GcValType::V128), GcVal::V128(v)) => Ok(GcVal::V128(v)),
            (
                StorageType::Val(GcValType::Ref {
                    nullable,
                    heap_type,
                }),
                GcVal::Ref(r),
            ) => {
                if self.ref_matches_type(registry, r, nullable, heap_type)? {
                    Ok(GcVal::Ref(r))
                } else {
                    Err(GcError::FieldTypeMismatch {
                        type_id,
                        index,
                        expected: format!(
                            "{}",
                            GcValType::Ref {
                                nullable,
                                heap_type
                            }
                        ),
                        actual: self.describe_ref(r),
                    })
                }
            }
            _ => Err(GcError::FieldTypeMismatch {
                type_id,
                index,
                expected: format!("{storage}"),
                actual: val.type_name().to_string(),
            }),
        }
    }

    /// Returns a human-readable description of a runtime `GcRef`.
    pub fn describe_ref(&self, r: GcRef) -> String {
        match r {
            GcRef::Null(ht) => format!("null({ht})"),
            GcRef::I31(v) => format!("i31({})", v.get_s()),
            GcRef::Object(id) => match self.get_object(id) {
                Ok(obj) => format!("object(type({}))", obj.type_id().0),
                Err(_) => format!("dangling(#{})", id.index),
            },
            GcRef::Func { type_id, func_idx } => {
                format!("func(type({}), #{func_idx})", type_id.0)
            }
            GcRef::Extern(h) => format!("extern({h})"),
            GcRef::Externalized(_) => "externalized(any)".to_string(),
        }
    }

    /// Evaluates whether runtime reference `r` matches `(ref [null] heap_type)` (`ref.test`).
    pub fn ref_matches_type(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        nullable: bool,
        target: HeapType,
    ) -> Result<bool, GcError> {
        match r {
            GcRef::Null(null_ht) => {
                if !nullable {
                    return Ok(false);
                }
                // Check hierarchy compatibility of the null reference.
                let compat = registry.is_heap_subtype(null_ht, target)
                    || registry.is_heap_subtype(target, null_ht)
                    || matches!(null_ht, HeapType::None | HeapType::NoFunc | HeapType::NoExtern);
                Ok(compat)
            }
            GcRef::I31(_) => Ok(registry.is_heap_subtype(HeapType::I31, target)),
            GcRef::Object(id) => {
                let obj = self.get_object(id)?;
                Ok(registry.is_heap_subtype(HeapType::Concrete(obj.type_id()), target))
            }
            GcRef::Func { type_id, .. } => {
                Ok(registry.is_heap_subtype(HeapType::Concrete(type_id), target))
            }
            GcRef::Extern(_) | GcRef::Externalized(_) => {
                Ok(registry.is_heap_subtype(HeapType::Extern, target))
            }
        }
    }

    /// Allocates a new struct instance (`struct.new`).
    pub fn alloc_struct(
        &mut self,
        registry: &GcTypeRegistry,
        type_id: GcTypeId,
        fields: Vec<GcVal>,
    ) -> Result<GcRef, GcError> {
        let st = registry.get_struct(type_id)?.clone();
        if fields.len() != st.fields.len() {
            return Err(GcError::FieldOutOfBounds {
                type_id,
                field_index: fields.len() as u32,
                field_count: st.fields.len(),
            });
        }
        let mut checked = Vec::with_capacity(fields.len());
        for (i, (val, ft)) in fields.into_iter().zip(st.fields.iter()).enumerate() {
            checked.push(self.check_val_for_storage(
                registry,
                val,
                ft.storage,
                type_id,
                i as u32,
            )?);
        }
        let id = self.alloc_raw(GcObject::Struct {
            type_id,
            fields: checked,
        })?;
        Ok(GcRef::Object(id))
    }

    /// Allocates a new struct with default zero/null field values (`struct.new_default`).
    pub fn alloc_struct_default(
        &mut self,
        registry: &GcTypeRegistry,
        type_id: GcTypeId,
    ) -> Result<GcRef, GcError> {
        let st = registry.get_struct(type_id)?.clone();
        let mut fields = Vec::with_capacity(st.fields.len());
        for (i, ft) in st.fields.iter().enumerate() {
            let def = GcVal::default_for_storage(ft.storage).ok_or_else(|| {
                GcError::FieldTypeMismatch {
                    type_id,
                    index: i as u32,
                    expected: "defaultable field".to_string(),
                    actual: format!("{}", ft.storage),
                }
            })?;
            fields.push(def);
        }
        let id = self.alloc_raw(GcObject::Struct { type_id, fields })?;
        Ok(GcRef::Object(id))
    }

    /// Reads an unpacked struct field (`struct.get`).
    pub fn struct_get(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        field_idx: u32,
    ) -> Result<GcVal, GcError> {
        let (obj_type, val, ft) = self.struct_field_access(registry, r, expected_type, field_idx, "struct.get")?;
        if ft.storage.is_packed() {
            return Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "struct.get",
            });
        }
        Ok(val)
    }

    /// Reads a packed struct field with sign extension (`struct.get_s`).
    pub fn struct_get_s(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        field_idx: u32,
    ) -> Result<i32, GcError> {
        let (obj_type, val, ft) =
            self.struct_field_access(registry, r, expected_type, field_idx, "struct.get_s")?;
        let raw = match val {
            GcVal::I32(v) => v,
            _ => {
                return Err(GcError::PackedMismatch {
                    type_id: obj_type,
                    op: "struct.get_s",
                });
            }
        };
        match ft.storage {
            StorageType::PackedI8 => Ok((raw as i8) as i32),
            StorageType::PackedI16 => Ok((raw as i16) as i32),
            StorageType::Val(_) => Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "struct.get_s",
            }),
        }
    }

    /// Reads a packed struct field with zero extension (`struct.get_u`).
    pub fn struct_get_u(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        field_idx: u32,
    ) -> Result<i32, GcError> {
        let (obj_type, val, ft) =
            self.struct_field_access(registry, r, expected_type, field_idx, "struct.get_u")?;
        let raw = match val {
            GcVal::I32(v) => v,
            _ => {
                return Err(GcError::PackedMismatch {
                    type_id: obj_type,
                    op: "struct.get_u",
                });
            }
        };
        match ft.storage {
            StorageType::PackedI8 => Ok((raw as u8) as i32),
            StorageType::PackedI16 => Ok((raw as u16) as i32),
            StorageType::Val(_) => Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "struct.get_u",
            }),
        }
    }

    fn struct_field_access(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        field_idx: u32,
        op: &'static str,
    ) -> Result<(GcTypeId, GcVal, FieldType), GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", expected_type.0),
                });
            }
        };
        let obj = self.get_object(id)?;
        let (obj_type, fields) = match obj {
            GcObject::Struct { type_id, fields } => (*type_id, fields),
            GcObject::Array { type_id, .. } => return Err(GcError::NotAStructType(*type_id)),
        };
        if !registry.is_subtype_of(obj_type, expected_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", obj_type.0),
                target: format!("type({})", expected_type.0),
            });
        }
        let st = registry.get_struct(obj_type)?;
        let ft = *st
            .fields
            .get(field_idx as usize)
            .ok_or(GcError::FieldOutOfBounds {
                type_id: obj_type,
                field_index: field_idx,
                field_count: st.fields.len(),
            })?;
        Ok((obj_type, fields[field_idx as usize], ft))
    }

    /// Mutates a mutable struct field (`struct.set`).
    pub fn struct_set(
        &mut self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        field_idx: u32,
        val: GcVal,
    ) -> Result<(), GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "struct.set" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", expected_type.0),
                });
            }
        };
        let obj_type = match self.get_object(id)? {
            GcObject::Struct { type_id, .. } => *type_id,
            GcObject::Array { type_id, .. } => return Err(GcError::NotAStructType(*type_id)),
        };
        if !registry.is_subtype_of(obj_type, expected_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", obj_type.0),
                target: format!("type({})", expected_type.0),
            });
        }
        let st = registry.get_struct(obj_type)?;
        let ft = *st
            .fields
            .get(field_idx as usize)
            .ok_or(GcError::FieldOutOfBounds {
                type_id: obj_type,
                field_index: field_idx,
                field_count: st.fields.len(),
            })?;
        if !ft.mutable {
            return Err(GcError::ImmutableField {
                type_id: obj_type,
                index: field_idx,
            });
        }
        let checked = self.check_val_for_storage(registry, val, ft.storage, obj_type, field_idx)?;
        if let GcObject::Struct { fields, .. } = self.get_object_mut(id)? {
            fields[field_idx as usize] = checked;
        }
        Ok(())
    }

    /// Allocates a new array of `len` elements initialized to `init` (`array.new`).
    pub fn alloc_array(
        &mut self,
        registry: &GcTypeRegistry,
        type_id: GcTypeId,
        init: GcVal,
        len: u32,
    ) -> Result<GcRef, GcError> {
        let at = *registry.get_array(type_id)?;
        let checked = self.check_val_for_storage(registry, init, at.element.storage, type_id, 0)?;
        let elements = vec![checked; len as usize];
        let id = self.alloc_raw(GcObject::Array { type_id, elements })?;
        Ok(GcRef::Object(id))
    }

    /// Allocates a new array of `len` default-initialized elements (`array.new_default`).
    pub fn alloc_array_default(
        &mut self,
        registry: &GcTypeRegistry,
        type_id: GcTypeId,
        len: u32,
    ) -> Result<GcRef, GcError> {
        let at = *registry.get_array(type_id)?;
        let def = GcVal::default_for_storage(at.element.storage).ok_or_else(|| {
            GcError::FieldTypeMismatch {
                type_id,
                index: 0,
                expected: "defaultable element".to_string(),
                actual: format!("{}", at.element.storage),
            }
        })?;
        let elements = vec![def; len as usize];
        let id = self.alloc_raw(GcObject::Array { type_id, elements })?;
        Ok(GcRef::Object(id))
    }

    /// Allocates a new array from an explicit list of elements (`array.new_fixed`).
    pub fn alloc_array_fixed(
        &mut self,
        registry: &GcTypeRegistry,
        type_id: GcTypeId,
        elements: Vec<GcVal>,
    ) -> Result<GcRef, GcError> {
        let at = *registry.get_array(type_id)?;
        let mut checked = Vec::with_capacity(elements.len());
        for (i, val) in elements.into_iter().enumerate() {
            checked.push(self.check_val_for_storage(
                registry,
                val,
                at.element.storage,
                type_id,
                i as u32,
            )?);
        }
        let id = self.alloc_raw(GcObject::Array {
            type_id,
            elements: checked,
        })?;
        Ok(GcRef::Object(id))
    }

    /// Returns the length of a WasmGC array (`array.len`).
    pub fn array_len(&self, r: GcRef) -> Result<u32, GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "array.len" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: "array".to_string(),
                });
            }
        };
        match self.get_object(id)? {
            GcObject::Array { elements, .. } => Ok(elements.len() as u32),
            GcObject::Struct { type_id, .. } => Err(GcError::NotAnArrayType(*type_id)),
        }
    }

    /// Reads an unpacked array element (`array.get`).
    pub fn array_get(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        index: u32,
    ) -> Result<GcVal, GcError> {
        let (obj_type, val, ft) =
            self.array_elem_access(registry, r, expected_type, index, "array.get")?;
        if ft.storage.is_packed() {
            return Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "array.get",
            });
        }
        Ok(val)
    }

    /// Reads a packed array element with sign extension (`array.get_s`).
    pub fn array_get_s(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        index: u32,
    ) -> Result<i32, GcError> {
        let (obj_type, val, ft) =
            self.array_elem_access(registry, r, expected_type, index, "array.get_s")?;
        let raw = match val {
            GcVal::I32(v) => v,
            _ => {
                return Err(GcError::PackedMismatch {
                    type_id: obj_type,
                    op: "array.get_s",
                });
            }
        };
        match ft.storage {
            StorageType::PackedI8 => Ok((raw as i8) as i32),
            StorageType::PackedI16 => Ok((raw as i16) as i32),
            StorageType::Val(_) => Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "array.get_s",
            }),
        }
    }

    /// Reads a packed array element with zero extension (`array.get_u`).
    pub fn array_get_u(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        index: u32,
    ) -> Result<i32, GcError> {
        let (obj_type, val, ft) =
            self.array_elem_access(registry, r, expected_type, index, "array.get_u")?;
        let raw = match val {
            GcVal::I32(v) => v,
            _ => {
                return Err(GcError::PackedMismatch {
                    type_id: obj_type,
                    op: "array.get_u",
                });
            }
        };
        match ft.storage {
            StorageType::PackedI8 => Ok((raw as u8) as i32),
            StorageType::PackedI16 => Ok((raw as u16) as i32),
            StorageType::Val(_) => Err(GcError::PackedMismatch {
                type_id: obj_type,
                op: "array.get_u",
            }),
        }
    }

    fn array_elem_access(
        &self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        index: u32,
        op: &'static str,
    ) -> Result<(GcTypeId, GcVal, FieldType), GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", expected_type.0),
                });
            }
        };
        let (obj_type, elements) = match self.get_object(id)? {
            GcObject::Array { type_id, elements } => (*type_id, elements),
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };
        if !registry.is_subtype_of(obj_type, expected_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", obj_type.0),
                target: format!("type({})", expected_type.0),
            });
        }
        let val = *elements.get(index as usize).ok_or(GcError::ArrayOutOfBounds {
            index: index as u64,
            len: elements.len() as u64,
        })?;
        let at = *registry.get_array(obj_type)?;
        Ok((obj_type, val, at.element))
    }

    /// Writes a mutable array element (`array.set`).
    pub fn array_set(
        &mut self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        index: u32,
        val: GcVal,
    ) -> Result<(), GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "array.set" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", expected_type.0),
                });
            }
        };
        let (obj_type, len) = match self.get_object(id)? {
            GcObject::Array { type_id, elements } => (*type_id, elements.len()),
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };
        if !registry.is_subtype_of(obj_type, expected_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", obj_type.0),
                target: format!("type({})", expected_type.0),
            });
        }
        if (index as usize) >= len {
            return Err(GcError::ArrayOutOfBounds {
                index: index as u64,
                len: len as u64,
            });
        }
        let at = *registry.get_array(obj_type)?;
        if !at.element.mutable {
            return Err(GcError::ImmutableField {
                type_id: obj_type,
                index,
            });
        }
        let checked =
            self.check_val_for_storage(registry, val, at.element.storage, obj_type, index)?;
        if let GcObject::Array { elements, .. } = self.get_object_mut(id)? {
            elements[index as usize] = checked;
        }
        Ok(())
    }

    /// Fills a range `[offset .. offset + count)` of a mutable array with `val` (`array.fill`).
    pub fn array_fill(
        &mut self,
        registry: &GcTypeRegistry,
        r: GcRef,
        expected_type: GcTypeId,
        offset: u32,
        val: GcVal,
        count: u32,
    ) -> Result<(), GcError> {
        let id = match r {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "array.fill" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", expected_type.0),
                });
            }
        };
        let (obj_type, len) = match self.get_object(id)? {
            GcObject::Array { type_id, elements } => (*type_id, elements.len() as u64),
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };
        if !registry.is_subtype_of(obj_type, expected_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", obj_type.0),
                target: format!("type({})", expected_type.0),
            });
        }
        let at = *registry.get_array(obj_type)?;
        if !at.element.mutable {
            return Err(GcError::ImmutableField {
                type_id: obj_type,
                index: offset,
            });
        }
        let end = (offset as u64) + (count as u64);
        if end > len {
            return Err(GcError::ArrayOutOfBounds { index: end, len });
        }
        let checked =
            self.check_val_for_storage(registry, val, at.element.storage, obj_type, offset)?;
        if let GcObject::Array { elements, .. } = self.get_object_mut(id)? {
            for slot in &mut elements[offset as usize..end as usize] {
                *slot = checked;
            }
        }
        Ok(())
    }

    /// Copies `count` elements from `src[src_offset..]` to `dst[dst_offset..]` (`array.copy`).
    /// Safely handles overlapping regions when `dst == src`.
    #[allow(clippy::too_many_arguments)]
    pub fn array_copy(
        &mut self,
        registry: &GcTypeRegistry,
        dst_ref: GcRef,
        dst_type: GcTypeId,
        dst_offset: u32,
        src_ref: GcRef,
        src_type: GcTypeId,
        src_offset: u32,
        count: u32,
    ) -> Result<(), GcError> {
        let dst_id = match dst_ref {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "array.copy(dst)" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", dst_type.0),
                });
            }
        };
        let src_id = match src_ref {
            GcRef::Null(_) => return Err(GcError::NullReference { op: "array.copy(src)" }),
            GcRef::Object(id) => id,
            other => {
                return Err(GcError::CastFailure {
                    actual: self.describe_ref(other),
                    target: format!("type({})", src_type.0),
                });
            }
        };

        let (actual_dst_ty, dst_len) = match self.get_object(dst_id)? {
            GcObject::Array { type_id, elements } => (*type_id, elements.len() as u64),
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };
        let (actual_src_ty, src_len) = match self.get_object(src_id)? {
            GcObject::Array { type_id, elements } => (*type_id, elements.len() as u64),
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };

        if !registry.is_subtype_of(actual_dst_ty, dst_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", actual_dst_ty.0),
                target: format!("type({})", dst_type.0),
            });
        }
        if !registry.is_subtype_of(actual_src_ty, src_type) {
            return Err(GcError::CastFailure {
                actual: format!("type({})", actual_src_ty.0),
                target: format!("type({})", src_type.0),
            });
        }

        let dst_at = *registry.get_array(actual_dst_ty)?;
        let src_at = *registry.get_array(actual_src_ty)?;
        if !dst_at.element.mutable {
            return Err(GcError::ImmutableField {
                type_id: actual_dst_ty,
                index: dst_offset,
            });
        }
        if !registry.is_storage_subtype(src_at.element.storage, dst_at.element.storage) {
            return Err(GcError::FieldTypeMismatch {
                type_id: actual_dst_ty,
                index: dst_offset,
                expected: format!("{}", dst_at.element.storage),
                actual: format!("{}", src_at.element.storage),
            });
        }

        let dst_end = (dst_offset as u64) + (count as u64);
        if dst_end > dst_len {
            return Err(GcError::ArrayOutOfBounds {
                index: dst_end,
                len: dst_len,
            });
        }
        let src_end = (src_offset as u64) + (count as u64);
        if src_end > src_len {
            return Err(GcError::ArrayOutOfBounds {
                index: src_end,
                len: src_len,
            });
        }

        // Snapshot source slice so overlapping same-array copies have exact memmove semantics.
        let snapshot: Vec<GcVal> = match self.get_object(src_id)? {
            GcObject::Array { elements, .. } => {
                elements[src_offset as usize..src_end as usize].to_vec()
            }
            GcObject::Struct { type_id, .. } => return Err(GcError::NotAnArrayType(*type_id)),
        };
        if let GcObject::Array { elements, .. } = self.get_object_mut(dst_id)? {
            elements[dst_offset as usize..dst_end as usize].copy_from_slice(&snapshot);
        }
        Ok(())
    }

    /// Performs a full mark-and-sweep garbage collection tracing from persistent roots
    /// plus `extra_roots` (e.g., operand stack and active call frames).
    /// Handles cyclic object graphs without recursion.
    pub fn collect(&mut self, extra_roots: &[GcRef]) -> GcCollectionStats {
        for slot in &mut self.slots {
            slot.marked = false;
        }

        let mut worklist: VecDeque<GcHeapId> = VecDeque::new();
        let enqueue = |r: GcRef, wl: &mut VecDeque<GcHeapId>| match r {
            GcRef::Object(id) => wl.push_back(id),
            GcRef::Externalized(Some(id)) => wl.push_back(id),
            _ => {}
        };

        for &r in &self.roots {
            enqueue(r, &mut worklist);
        }
        for &r in extra_roots {
            enqueue(r, &mut worklist);
        }

        let mut marked = 0usize;
        while let Some(id) = worklist.pop_front() {
            let Some(slot) = self.slots.get_mut(id.index as usize) else {
                continue;
            };
            if slot.generation != id.generation || slot.marked {
                continue;
            }
            let Some(obj) = slot.object.as_ref() else {
                continue;
            };
            slot.marked = true;
            marked += 1;

            match obj {
                GcObject::Struct { fields, .. } => {
                    for &v in fields {
                        if let GcVal::Ref(r) = v {
                            enqueue(r, &mut worklist);
                        }
                    }
                }
                GcObject::Array { elements, .. } => {
                    for &v in elements {
                        if let GcVal::Ref(r) = v {
                            enqueue(r, &mut worklist);
                        }
                    }
                }
            }
        }

        let mut swept = 0usize;
        let mut bytes_reclaimed = 0usize;
        for (idx, slot) in self.slots.iter_mut().enumerate() {
            if !slot.marked
                && let Some(obj) = slot.object.take()
            {
                let sz = obj.byte_size();
                bytes_reclaimed += sz;
                self.heap_bytes = self.heap_bytes.saturating_sub(sz);
                self.live_objects = self.live_objects.saturating_sub(1);
                self.free_list.push(idx as u32);
                swept += 1;
            }
            slot.marked = false;
        }

        self.total_collections += 1;
        self.total_reclaimed += swept as u64;

        GcCollectionStats {
            marked,
            swept,
            live_after: self.live_objects,
            bytes_reclaimed,
        }
    }
}

/// WasmGC instruction set for `GcExecutor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcOp {
    StructNew(GcTypeId),
    StructNewDefault(GcTypeId),
    StructGet(GcTypeId, u32),
    StructGetS(GcTypeId, u32),
    StructGetU(GcTypeId, u32),
    StructSet(GcTypeId, u32),
    ArrayNew(GcTypeId),
    ArrayNewDefault(GcTypeId),
    ArrayNewFixed(GcTypeId, u32),
    ArrayLen,
    ArrayGet(GcTypeId),
    ArrayGetS(GcTypeId),
    ArrayGetU(GcTypeId),
    ArraySet(GcTypeId),
    ArrayFill(GcTypeId),
    ArrayCopy {
        dst_type: GcTypeId,
        src_type: GcTypeId,
    },
    RefNull(HeapType),
    RefIsNull,
    RefEq,
    RefAsNonNull,
    RefI31,
    I31GetS,
    I31GetU,
    RefTest {
        nullable: bool,
        heap_type: HeapType,
    },
    RefCast {
        nullable: bool,
        heap_type: HeapType,
    },
    AnyConvertExtern,
    ExternConvertAny,
}

/// Stack-based WasmGC execution engine combining a `GcTypeRegistry` and `GcHeap`.
#[derive(Debug, Clone)]
pub struct GcExecutor {
    pub registry: GcTypeRegistry,
    pub heap: GcHeap,
    stack: Vec<GcVal>,
    ops_executed: u64,
}

impl Default for GcExecutor {
    fn default() -> Self {
        Self::new(GcTypeRegistry::new(), GcHeap::default())
    }
}

impl GcExecutor {
    /// Creates a new `GcExecutor` with the given registry and heap.
    pub fn new(registry: GcTypeRegistry, heap: GcHeap) -> Self {
        Self {
            registry,
            heap,
            stack: Vec::new(),
            ops_executed: 0,
        }
    }

    /// Total GC instructions executed.
    pub fn ops_executed(&self) -> u64 {
        self.ops_executed
    }

    /// Pushes a value onto the GC operand stack.
    pub fn push(&mut self, val: GcVal) {
        self.stack.push(val);
    }

    /// Pops the top value from the GC operand stack.
    pub fn pop(&mut self) -> Option<GcVal> {
        self.stack.pop()
    }

    /// Returns a slice of the current operand stack.
    pub fn stack(&self) -> &[GcVal] {
        &self.stack
    }

    /// Runs a mark-sweep GC cycle treating all live references currently on the operand stack
    /// as roots in addition to the heap's persistent roots.
    pub fn collect_garbage(&mut self) -> GcCollectionStats {
        let stack_roots: Vec<GcRef> = self
            .stack
            .iter()
            .filter_map(|v| match *v {
                GcVal::Ref(r) => Some(r),
                _ => None,
            })
            .collect();
        self.heap.collect(&stack_roots)
    }

    fn pop_val(&mut self, op: &'static str) -> Result<GcVal, GcError> {
        self.stack.pop().ok_or(GcError::StackUnderflow {
            op,
            expected: 1,
            actual: 0,
        })
    }

    fn pop_i32(&mut self, op: &'static str) -> Result<i32, GcError> {
        match self.pop_val(op)? {
            GcVal::I32(v) => Ok(v),
            other => Err(GcError::StackTypeMismatch {
                op,
                expected: "i32",
                actual: other.type_name(),
            }),
        }
    }

    fn pop_ref(&mut self, op: &'static str) -> Result<GcRef, GcError> {
        match self.pop_val(op)? {
            GcVal::Ref(r) => Ok(r),
            other => Err(GcError::StackTypeMismatch {
                op,
                expected: "ref",
                actual: other.type_name(),
            }),
        }
    }

    /// Executes a single `GcOp` on the operand stack.
    pub fn execute(&mut self, op: GcOp) -> Result<(), GcError> {
        self.ops_executed += 1;
        match op {
            GcOp::StructNew(type_id) => {
                let field_count = self.registry.get_struct(type_id)?.fields.len();
                if self.stack.len() < field_count {
                    return Err(GcError::StackUnderflow {
                        op: "struct.new",
                        expected: field_count,
                        actual: self.stack.len(),
                    });
                }
                let start = self.stack.len() - field_count;
                let fields: Vec<GcVal> = self.stack.drain(start..).collect();
                let r = self.heap.alloc_struct(&self.registry, type_id, fields)?;
                self.push(GcVal::Ref(r));
            }
            GcOp::StructNewDefault(type_id) => {
                let r = self.heap.alloc_struct_default(&self.registry, type_id)?;
                self.push(GcVal::Ref(r));
            }
            GcOp::StructGet(type_id, field_idx) => {
                let r = self.pop_ref("struct.get")?;
                let v = self.heap.struct_get(&self.registry, r, type_id, field_idx)?;
                self.push(v);
            }
            GcOp::StructGetS(type_id, field_idx) => {
                let r = self.pop_ref("struct.get_s")?;
                let v = self.heap.struct_get_s(&self.registry, r, type_id, field_idx)?;
                self.push(GcVal::I32(v));
            }
            GcOp::StructGetU(type_id, field_idx) => {
                let r = self.pop_ref("struct.get_u")?;
                let v = self.heap.struct_get_u(&self.registry, r, type_id, field_idx)?;
                self.push(GcVal::I32(v));
            }
            GcOp::StructSet(type_id, field_idx) => {
                let val = self.pop_val("struct.set")?;
                let r = self.pop_ref("struct.set")?;
                self.heap
                    .struct_set(&self.registry, r, type_id, field_idx, val)?;
            }
            GcOp::ArrayNew(type_id) => {
                let len = self.pop_i32("array.new")? as u32;
                let init = self.pop_val("array.new")?;
                let r = self.heap.alloc_array(&self.registry, type_id, init, len)?;
                self.push(GcVal::Ref(r));
            }
            GcOp::ArrayNewDefault(type_id) => {
                let len = self.pop_i32("array.new_default")? as u32;
                let r = self.heap.alloc_array_default(&self.registry, type_id, len)?;
                self.push(GcVal::Ref(r));
            }
            GcOp::ArrayNewFixed(type_id, count) => {
                let n = count as usize;
                if self.stack.len() < n {
                    return Err(GcError::StackUnderflow {
                        op: "array.new_fixed",
                        expected: n,
                        actual: self.stack.len(),
                    });
                }
                let start = self.stack.len() - n;
                let elems: Vec<GcVal> = self.stack.drain(start..).collect();
                let r = self.heap.alloc_array_fixed(&self.registry, type_id, elems)?;
                self.push(GcVal::Ref(r));
            }
            GcOp::ArrayLen => {
                let r = self.pop_ref("array.len")?;
                let len = self.heap.array_len(r)?;
                self.push(GcVal::I32(len as i32));
            }
            GcOp::ArrayGet(type_id) => {
                let idx = self.pop_i32("array.get")? as u32;
                let r = self.pop_ref("array.get")?;
                let v = self.heap.array_get(&self.registry, r, type_id, idx)?;
                self.push(v);
            }
            GcOp::ArrayGetS(type_id) => {
                let idx = self.pop_i32("array.get_s")? as u32;
                let r = self.pop_ref("array.get_s")?;
                let v = self.heap.array_get_s(&self.registry, r, type_id, idx)?;
                self.push(GcVal::I32(v));
            }
            GcOp::ArrayGetU(type_id) => {
                let idx = self.pop_i32("array.get_u")? as u32;
                let r = self.pop_ref("array.get_u")?;
                let v = self.heap.array_get_u(&self.registry, r, type_id, idx)?;
                self.push(GcVal::I32(v));
            }
            GcOp::ArraySet(type_id) => {
                let val = self.pop_val("array.set")?;
                let idx = self.pop_i32("array.set")? as u32;
                let r = self.pop_ref("array.set")?;
                self.heap.array_set(&self.registry, r, type_id, idx, val)?;
            }
            GcOp::ArrayFill(type_id) => {
                let count = self.pop_i32("array.fill")? as u32;
                let val = self.pop_val("array.fill")?;
                let offset = self.pop_i32("array.fill")? as u32;
                let r = self.pop_ref("array.fill")?;
                self.heap
                    .array_fill(&self.registry, r, type_id, offset, val, count)?;
            }
            GcOp::ArrayCopy { dst_type, src_type } => {
                let count = self.pop_i32("array.copy")? as u32;
                let src_offset = self.pop_i32("array.copy")? as u32;
                let src_ref = self.pop_ref("array.copy")?;
                let dst_offset = self.pop_i32("array.copy")? as u32;
                let dst_ref = self.pop_ref("array.copy")?;
                self.heap.array_copy(
                    &self.registry,
                    dst_ref,
                    dst_type,
                    dst_offset,
                    src_ref,
                    src_type,
                    src_offset,
                    count,
                )?;
            }
            GcOp::RefNull(ht) => {
                self.push(GcVal::Ref(GcRef::Null(ht)));
            }
            GcOp::RefIsNull => {
                let r = self.pop_ref("ref.is_null")?;
                self.push(GcVal::I32(i32::from(r.is_null())));
            }
            GcOp::RefEq => {
                let b = self.pop_ref("ref.eq")?;
                let a = self.pop_ref("ref.eq")?;
                let eq = match (a, b) {
                    (GcRef::Null(_), GcRef::Null(_)) => true,
                    (GcRef::I31(x), GcRef::I31(y)) => x == y,
                    (GcRef::Object(x), GcRef::Object(y)) => x == y,
                    _ => false,
                };
                self.push(GcVal::I32(i32::from(eq)));
            }
            GcOp::RefAsNonNull => {
                let r = self.pop_ref("ref.as_non_null")?;
                if r.is_null() {
                    return Err(GcError::NullReference {
                        op: "ref.as_non_null",
                    });
                }
                self.push(GcVal::Ref(r));
            }
            GcOp::RefI31 => {
                let v = self.pop_i32("ref.i31")?;
                self.push(GcVal::Ref(GcRef::I31(I31Ref::new(v))));
            }
            GcOp::I31GetS => match self.pop_ref("i31.get_s")? {
                GcRef::Null(_) => return Err(GcError::NullReference { op: "i31.get_s" }),
                GcRef::I31(i31) => self.push(GcVal::I32(i31.get_s())),
                other => {
                    return Err(GcError::CastFailure {
                        actual: self.heap.describe_ref(other),
                        target: "i31".to_string(),
                    });
                }
            },
            GcOp::I31GetU => match self.pop_ref("i31.get_u")? {
                GcRef::Null(_) => return Err(GcError::NullReference { op: "i31.get_u" }),
                GcRef::I31(i31) => self.push(GcVal::I32(i31.get_u() as i32)),
                other => {
                    return Err(GcError::CastFailure {
                        actual: self.heap.describe_ref(other),
                        target: "i31".to_string(),
                    });
                }
            },
            GcOp::RefTest {
                nullable,
                heap_type,
            } => {
                let r = self.pop_ref("ref.test")?;
                let ok = self
                    .heap
                    .ref_matches_type(&self.registry, r, nullable, heap_type)?;
                self.push(GcVal::I32(i32::from(ok)));
            }
            GcOp::RefCast {
                nullable,
                heap_type,
            } => {
                let r = self.pop_ref("ref.cast")?;
                let ok = self
                    .heap
                    .ref_matches_type(&self.registry, r, nullable, heap_type)?;
                if !ok {
                    return Err(GcError::CastFailure {
                        actual: self.heap.describe_ref(r),
                        target: format!(
                            "{}",
                            GcValType::Ref {
                                nullable,
                                heap_type
                            }
                        ),
                    });
                }
                self.push(GcVal::Ref(r));
            }
            GcOp::ExternConvertAny => {
                let r = self.pop_ref("extern.convert_any")?;
                let ext = match r {
                    GcRef::Null(_) => GcRef::Null(HeapType::Extern),
                    GcRef::Object(id) => GcRef::Externalized(Some(id)),
                    _ => GcRef::Externalized(None),
                };
                self.push(GcVal::Ref(ext));
            }
            GcOp::AnyConvertExtern => {
                let r = self.pop_ref("any.convert_extern")?;
                let any = match r {
                    GcRef::Null(_) => GcRef::Null(HeapType::Any),
                    GcRef::Externalized(Some(id)) => GcRef::Object(id),
                    GcRef::Externalized(None) => GcRef::Null(HeapType::Any),
                    GcRef::Extern(h) => GcRef::I31(I31Ref::new(h as i32)),
                    other => other,
                };
                self.push(GcVal::Ref(any));
            }
        }
        Ok(())
    }
}

// ============================================================================
// Section 3: Multi-Memory & O(1)-Stack Tail Calls
// ============================================================================

/// Standard WebAssembly linear memory page size (64 KiB).
pub const WASM_PAGE_SIZE: usize = 65_536;

/// Maximum number of indexed linear memories in a single `MultiMemorySpace`.
pub const MAX_MULTI_MEMORIES: usize = 256;

/// Index of a linear memory inside `MultiMemorySpace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryId(pub u32);

/// Error produced by multi-memory operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiMemError {
    /// Referenced memory index does not exist.
    UnknownMemory(MemoryId),
    /// Exceeded maximum number of memories allowed in a module instance.
    TooManyMemories { limit: usize },
    /// Initial pages exceeded declared maximum pages.
    InvalidLimits { initial: u32, max: u32 },
    /// Access offset + length exceeded linear memory bounds or overflowed `u64`.
    OutOfBounds {
        memory: MemoryId,
        offset: u64,
        len: u64,
        memory_bytes: u64,
    },
    /// Data segment source slice out of bounds during `memory.init`.
    DataSegmentOutOfBounds {
        src_offset: u64,
        len: u64,
        segment_len: u64,
    },
}

impl fmt::Display for MultiMemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownMemory(id) => write!(f, "unknown linear memory index {}", id.0),
            Self::TooManyMemories { limit } => {
                write!(f, "exceeded maximum linear memories ({limit})")
            }
            Self::InvalidLimits { initial, max } => {
                write!(f, "invalid memory limits: initial {initial} > max {max}")
            }
            Self::OutOfBounds {
                memory,
                offset,
                len,
                memory_bytes,
            } => write!(
                f,
                "out of bounds memory access on mem {}: offset {offset} + {len} > {memory_bytes}",
                memory.0
            ),
            Self::DataSegmentOutOfBounds {
                src_offset,
                len,
                segment_len,
            } => write!(
                f,
                "data segment out of bounds: offset {src_offset} + {len} > {segment_len}"
            ),
        }
    }
}

impl std::error::Error for MultiMemError {}

/// Single indexed linear memory inside `MultiMemorySpace`.
#[derive(Debug, Clone)]
pub struct IndexedMemory {
    pub id: MemoryId,
    data: Vec<u8>,
    max_pages: u32,
    is_shared: bool,
    is_memory64: bool,
}

impl IndexedMemory {
    /// Current size in 64 KiB pages.
    pub fn page_count(&self) -> u32 {
        (self.data.len() / WASM_PAGE_SIZE) as u32
    }

    /// Current size in bytes.
    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    /// Maximum allowed pages.
    pub const fn max_pages(&self) -> u32 {
        self.max_pages
    }

    /// Whether this memory is shared (threads proposal).
    pub const fn is_shared(&self) -> bool {
        self.is_shared
    }

    /// Whether this memory uses 64-bit addressing (`memory64`).
    pub const fn is_memory64(&self) -> bool {
        self.is_memory64
    }

    /// Immutable view of the underlying bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Mutable view of the underlying bytes.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }
}

/// Manages multiple indexed WebAssembly linear memories (`multi-memory` proposal).
#[derive(Debug, Clone, Default)]
pub struct MultiMemorySpace {
    memories: Vec<IndexedMemory>,
}

impl MultiMemorySpace {
    /// Creates an empty multi-memory space.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of registered linear memories.
    pub fn memory_count(&self) -> usize {
        self.memories.len()
    }

    /// Adds a new 32-bit linear memory with `initial_pages` and optional `max_pages`.
    pub fn add_memory(
        &mut self,
        initial_pages: u32,
        max_pages: Option<u32>,
        is_shared: bool,
    ) -> Result<MemoryId, MultiMemError> {
        self.add_memory_with_kind(initial_pages, max_pages, is_shared, false)
    }

    /// Adds a new 64-bit linear memory (`memory64`).
    pub fn add_memory64(
        &mut self,
        initial_pages: u32,
        max_pages: Option<u32>,
        is_shared: bool,
    ) -> Result<MemoryId, MultiMemError> {
        self.add_memory_with_kind(initial_pages, max_pages, is_shared, true)
    }

    fn add_memory_with_kind(
        &mut self,
        initial_pages: u32,
        max_pages: Option<u32>,
        is_shared: bool,
        is_memory64: bool,
    ) -> Result<MemoryId, MultiMemError> {
        if self.memories.len() >= MAX_MULTI_MEMORIES {
            return Err(MultiMemError::TooManyMemories {
                limit: MAX_MULTI_MEMORIES,
            });
        }
        let max_p = max_pages.unwrap_or(65_536);
        if initial_pages > max_p {
            return Err(MultiMemError::InvalidLimits {
                initial: initial_pages,
                max: max_p,
            });
        }
        let id = MemoryId(self.memories.len() as u32);
        let byte_len = (initial_pages as usize) * WASM_PAGE_SIZE;
        self.memories.push(IndexedMemory {
            id,
            data: vec![0u8; byte_len],
            max_pages: max_p,
            is_shared,
            is_memory64,
        });
        Ok(id)
    }

    /// Borrows an indexed memory.
    pub fn get(&self, mem: MemoryId) -> Result<&IndexedMemory, MultiMemError> {
        self.memories
            .get(mem.0 as usize)
            .ok_or(MultiMemError::UnknownMemory(mem))
    }

    /// Mutably borrows an indexed memory.
    pub fn get_mut(&mut self, mem: MemoryId) -> Result<&mut IndexedMemory, MultiMemError> {
        self.memories
            .get_mut(mem.0 as usize)
            .ok_or(MultiMemError::UnknownMemory(mem))
    }

    /// Returns the page count of `mem` (`memory.size`).
    pub fn memory_size(&self, mem: MemoryId) -> Result<u32, MultiMemError> {
        Ok(self.get(mem)?.page_count())
    }

    /// Returns the byte length of `mem`.
    pub fn memory_byte_len(&self, mem: MemoryId) -> Result<u64, MultiMemError> {
        Ok(self.get(mem)?.byte_len() as u64)
    }

    /// Grows `mem` by `delta_pages` (`memory.grow`), returning previous page count or `-1` on failure.
    pub fn memory_grow(&mut self, mem: MemoryId, delta_pages: u32) -> Result<i32, MultiMemError> {
        let m = self.get_mut(mem)?;
        let old_pages = m.page_count();
        let Some(new_pages) = old_pages.checked_add(delta_pages) else {
            return Ok(-1);
        };
        if new_pages > m.max_pages {
            return Ok(-1);
        }
        let Some(new_bytes) = (new_pages as usize).checked_mul(WASM_PAGE_SIZE) else {
            return Ok(-1);
        };
        m.data.resize(new_bytes, 0);
        Ok(old_pages as i32)
    }

    /// Validates that `[offset .. offset + len)` lies within `mem` (including `len == 0` check).
    pub fn check_bounds(
        &self,
        mem: MemoryId,
        offset: u64,
        len: u64,
    ) -> Result<(usize, usize), MultiMemError> {
        let mem_bytes = self.get(mem)?.byte_len() as u64;
        let end = offset.checked_add(len).ok_or(MultiMemError::OutOfBounds {
            memory: mem,
            offset,
            len,
            memory_bytes: mem_bytes,
        })?;
        if end > mem_bytes {
            return Err(MultiMemError::OutOfBounds {
                memory: mem,
                offset,
                len,
                memory_bytes: mem_bytes,
            });
        }
        Ok((offset as usize, end as usize))
    }

    /// Reads a slice of `len` bytes from `mem` at `offset`.
    pub fn load_bytes(
        &self,
        mem: MemoryId,
        offset: u64,
        len: usize,
    ) -> Result<&[u8], MultiMemError> {
        let (start, end) = self.check_bounds(mem, offset, len as u64)?;
        Ok(&self.get(mem)?.data[start..end])
    }

    /// Writes `bytes` into `mem` at `offset`.
    pub fn store_bytes(
        &mut self,
        mem: MemoryId,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), MultiMemError> {
        let (start, end) = self.check_bounds(mem, offset, bytes.len() as u64)?;
        self.get_mut(mem)?.data[start..end].copy_from_slice(bytes);
        Ok(())
    }

    /// Loads a little-endian `i32` from `mem` at `offset`.
    pub fn load_i32(&self, mem: MemoryId, offset: u64) -> Result<i32, MultiMemError> {
        let b = self.load_bytes(mem, offset, 4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Stores a little-endian `i32` into `mem` at `offset`.
    pub fn store_i32(&mut self, mem: MemoryId, offset: u64, val: i32) -> Result<(), MultiMemError> {
        self.store_bytes(mem, offset, &val.to_le_bytes())
    }

    /// Loads a little-endian `i64` from `mem` at `offset`.
    pub fn load_i64(&self, mem: MemoryId, offset: u64) -> Result<i64, MultiMemError> {
        let b = self.load_bytes(mem, offset, 8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    /// Stores a little-endian `i64` into `mem` at `offset`.
    pub fn store_i64(&mut self, mem: MemoryId, offset: u64, val: i64) -> Result<(), MultiMemError> {
        self.store_bytes(mem, offset, &val.to_le_bytes())
    }

    /// Loads a 128-bit `V128` from `mem` at `offset`.
    pub fn load_v128(&self, mem: MemoryId, offset: u64) -> Result<V128, MultiMemError> {
        let b = self.load_bytes(mem, offset, 16)?;
        let mut arr = [0u8; 16];
        arr.copy_from_slice(b);
        Ok(V128::from_bytes(arr))
    }

    /// Stores a 128-bit `V128` into `mem` at `offset`.
    pub fn store_v128(
        &mut self,
        mem: MemoryId,
        offset: u64,
        val: V128,
    ) -> Result<(), MultiMemError> {
        self.store_bytes(mem, offset, val.as_bytes())
    }

    /// Fills `len` bytes in `mem` starting at `dst` with `val` (`memory.fill`).
    pub fn memory_fill(
        &mut self,
        mem: MemoryId,
        dst: u64,
        val: u8,
        len: u64,
    ) -> Result<(), MultiMemError> {
        let (start, end) = self.check_bounds(mem, dst, len)?;
        self.get_mut(mem)?.data[start..end].fill(val);
        Ok(())
    }

    /// Initializes `mem[dst..dst+len]` from passive `data_segment[src..src+len]` (`memory.init`).
    pub fn memory_init(
        &mut self,
        mem: MemoryId,
        dst: u64,
        data_segment: &[u8],
        src_offset: u64,
        len: u64,
    ) -> Result<(), MultiMemError> {
        let (dst_start, dst_end) = self.check_bounds(mem, dst, len)?;
        let src_end =
            src_offset
                .checked_add(len)
                .ok_or(MultiMemError::DataSegmentOutOfBounds {
                    src_offset,
                    len,
                    segment_len: data_segment.len() as u64,
                })?;
        if src_end > data_segment.len() as u64 {
            return Err(MultiMemError::DataSegmentOutOfBounds {
                src_offset,
                len,
                segment_len: data_segment.len() as u64,
            });
        }
        let slice = &data_segment[src_offset as usize..src_end as usize];
        self.get_mut(mem)?.data[dst_start..dst_end].copy_from_slice(slice);
        Ok(())
    }
}

/// Descriptor for a cross-memory or intra-memory `memory.copy` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyTransfer {
    pub dst_mem: MemoryId,
    pub dst_offset: u64,
    pub src_mem: MemoryId,
    pub src_offset: u64,
    pub len: u64,
}

/// Cross-memory `memory.copy` engine with exact bounds checking, overlap-safe memmove
/// semantics, batch pre-validation, and transfer telemetry.
#[derive(Debug, Clone, Default)]
pub struct MemoryCopyCross {
    total_copies: u64,
    cross_memory_copies: u64,
    total_bytes_copied: u64,
}

impl MemoryCopyCross {
    /// Creates a new `MemoryCopyCross` engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total `memory.copy` operations executed.
    pub const fn total_copies(&self) -> u64 {
        self.total_copies
    }

    /// Number of copies where `dst_mem != src_mem`.
    pub const fn cross_memory_copies(&self) -> u64 {
        self.cross_memory_copies
    }

    /// Total bytes transferred across all copies.
    pub const fn total_bytes_copied(&self) -> u64 {
        self.total_bytes_copied
    }

    /// Executes `memory.copy dst_mem src_mem` with full checked bounds on both memories.
    /// Per the Wasm spec, even `len == 0` traps if `dst_offset > dst.len()` or `src_offset > src.len()`.
    pub fn copy(
        &mut self,
        space: &mut MultiMemorySpace,
        transfer: CopyTransfer,
    ) -> Result<(), MultiMemError> {
        let (src_start, src_end) =
            space.check_bounds(transfer.src_mem, transfer.src_offset, transfer.len)?;
        let (dst_start, dst_end) =
            space.check_bounds(transfer.dst_mem, transfer.dst_offset, transfer.len)?;

        if transfer.len > 0 {
            if transfer.dst_mem == transfer.src_mem {
                let m = space.get_mut(transfer.dst_mem)?;
                m.data.copy_within(src_start..src_end, dst_start);
            } else {
                let src_idx = transfer.src_mem.0 as usize;
                let dst_idx = transfer.dst_mem.0 as usize;
                if src_idx < dst_idx {
                    let (left, right) = space.memories.split_at_mut(dst_idx);
                    let src_slice = &left[src_idx].data[src_start..src_end];
                    right[0].data[dst_start..dst_end].copy_from_slice(src_slice);
                } else {
                    let (left, right) = space.memories.split_at_mut(src_idx);
                    let src_slice = &right[0].data[src_start..src_end];
                    left[dst_idx].data[dst_start..dst_end].copy_from_slice(src_slice);
                }
                self.cross_memory_copies += 1;
            }
        } else if transfer.dst_mem != transfer.src_mem {
            self.cross_memory_copies += 1;
        }

        self.total_copies += 1;
        self.total_bytes_copied = self.total_bytes_copied.saturating_add(transfer.len);
        Ok(())
    }

    /// Convenience wrapper taking individual transfer parameters.
    pub fn copy_direct(
        &mut self,
        space: &mut MultiMemorySpace,
        dst_mem: MemoryId,
        dst_offset: u64,
        src_mem: MemoryId,
        src_offset: u64,
        len: u64,
    ) -> Result<(), MultiMemError> {
        self.copy(
            space,
            CopyTransfer {
                dst_mem,
                dst_offset,
                src_mem,
                src_offset,
                len,
            },
        )
    }

    /// Pre-validates all transfers in `batch` and executes them only if every transfer
    /// is strictly within bounds. Returns total bytes copied.
    pub fn copy_batch(
        &mut self,
        space: &mut MultiMemorySpace,
        batch: &[CopyTransfer],
    ) -> Result<u64, MultiMemError> {
        for t in batch {
            space.check_bounds(t.src_mem, t.src_offset, t.len)?;
            space.check_bounds(t.dst_mem, t.dst_offset, t.len)?;
        }
        let mut bytes = 0u64;
        for &t in batch {
            self.copy(space, t)?;
            bytes = bytes.saturating_add(t.len);
        }
        Ok(bytes)
    }
}

/// Error produced by the WebAssembly tail-call trampoline dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailCallError {
    /// Function index does not exist.
    UnknownFunction(u32),
    /// Indirect table index does not exist.
    UnknownTable(u32),
    /// Indirect call table slot out of bounds or uninitialized (null funcref).
    UndefinedTableElement { table_idx: u32, slot: u32 },
    /// Indirect call target signature did not match expected type index.
    IndirectCallTypeMismatch {
        expected_type: u32,
        actual_type: u32,
    },
    /// Argument count did not match callee parameter count.
    ArityMismatch {
        func_idx: u32,
        expected: usize,
        actual: usize,
    },
    /// Local index out of range.
    InvalidLocal { func_idx: u32, local_idx: u32 },
    /// Non-tail call stack exceeded `max_call_depth`.
    CallStackExhausted { limit: usize },
    /// Operand stack underflow.
    StackUnderflow { func_idx: u32, pc: usize },
    /// Integer division or remainder by zero.
    IntegerDivideByZero,
    /// Step budget exceeded (infinite loop guard).
    StepBudgetExceeded { budget: u64 },
}

impl fmt::Display for TailCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFunction(id) => write!(f, "unknown function index {id}"),
            Self::UnknownTable(id) => write!(f, "unknown indirect table index {id}"),
            Self::UndefinedTableElement { table_idx, slot } => {
                write!(f, "undefined element at table {table_idx} slot {slot}")
            }
            Self::IndirectCallTypeMismatch {
                expected_type,
                actual_type,
            } => write!(
                f,
                "indirect call type mismatch: expected type {expected_type}, got {actual_type}"
            ),
            Self::ArityMismatch {
                func_idx,
                expected,
                actual,
            } => write!(
                f,
                "function {func_idx} arity mismatch: expected {expected}, got {actual}"
            ),
            Self::InvalidLocal {
                func_idx,
                local_idx,
            } => write!(f, "invalid local {local_idx} in function {func_idx}"),
            Self::CallStackExhausted { limit } => {
                write!(f, "call stack exhausted (max depth {limit})")
            }
            Self::StackUnderflow { func_idx, pc } => {
                write!(f, "operand stack underflow in func {func_idx} at pc {pc}")
            }
            Self::IntegerDivideByZero => f.write_str("integer divide by zero"),
            Self::StepBudgetExceeded { budget } => {
                write!(f, "execution step budget exceeded ({budget} steps)")
            }
        }
    }
}

impl std::error::Error for TailCallError {}

/// Bytecode instruction set for `TailCallDispatcher`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailOp {
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    I64Const(i64),
    I64Add,
    I64Sub,
    I64Mul,
    I64DivS,
    I64RemS,
    I64And,
    I64Or,
    I64Xor,
    I64Eqz,
    I64Eq,
    I64Ne,
    I64LtS,
    I64GtS,
    I64LeS,
    I64GeS,
    Drop,
    Select,
    Jump(usize),
    BranchIfZero(usize),
    BranchIfNonZero(usize),
    /// Regular non-tail `call`: pushes a new `TailCallFrame`.
    Call {
        func_idx: u32,
    },
    /// Tail call `return_call`: replaces the current `TailCallFrame` in O(1) stack space!
    ReturnCall {
        func_idx: u32,
    },
    /// Indirect tail call `return_call_indirect`: pops table index, validates type, replaces frame in O(1) stack space!
    ReturnCallIndirect {
        table_idx: u32,
        type_idx: u32,
    },
    /// Returns `arity` values from the current frame.
    Return,
}

/// Function definition executable by `TailCallDispatcher`.
#[derive(Debug, Clone)]
pub struct TailFunc {
    pub type_idx: u32,
    pub param_count: usize,
    pub extra_locals: usize,
    pub result_count: usize,
    pub body: Vec<TailOp>,
}

/// Activation frame on the `TailCallDispatcher` call stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailCallFrame {
    pub func_idx: u32,
    pub locals: Vec<i64>,
    pub pc: usize,
    pub stack_base: usize,
    pub result_count: usize,
}

/// Indirect function table for `return_call_indirect`.
#[derive(Debug, Clone, Default)]
pub struct TailCallTable {
    entries: Vec<Option<u32>>,
}

impl TailCallTable {
    /// Creates a table with the given optional function indices.
    pub fn new(entries: Vec<Option<u32>>) -> Self {
        Self { entries }
    }

    /// Reads the function index at `slot`.
    pub fn get(&self, slot: u32) -> Option<u32> {
        self.entries.get(slot as usize).copied().flatten()
    }

    /// Sets a table slot.
    pub fn set(&mut self, slot: u32, func: Option<u32>) {
        if let Some(entry) = self.entries.get_mut(slot as usize) {
            *entry = func;
        }
    }

    /// Number of slots in the table.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the table has zero slots.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Execution telemetry for `TailCallDispatcher`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TailCallStats {
    /// Maximum simultaneous `TailCallFrame` depth reached during execution.
    pub peak_stack_depth: usize,
    /// Total `return_call` and `return_call_indirect` trampoline transitions.
    pub total_tail_calls: u64,
    /// Total non-tail `call` transitions.
    pub total_normal_calls: u64,
    /// Total bytecode steps executed.
    pub total_steps: u64,
}

/// O(1)-stack-space WebAssembly Tail Call (`return_call` / `return_call_indirect`) trampoline VM.
#[derive(Debug, Clone)]
pub struct TailCallDispatcher {
    funcs: Vec<TailFunc>,
    tables: Vec<TailCallTable>,
    max_call_depth: usize,
    step_budget: Option<u64>,
    stats: TailCallStats,
}

impl Default for TailCallDispatcher {
    fn default() -> Self {
        Self::new(256)
    }
}

impl TailCallDispatcher {
    /// Creates a dispatcher with the given `max_call_depth` for non-tail calls.
    pub fn new(max_call_depth: usize) -> Self {
        Self {
            funcs: Vec::new(),
            tables: Vec::new(),
            max_call_depth,
            step_budget: None,
            stats: TailCallStats::default(),
        }
    }

    /// Configures an optional maximum step budget to guard against infinite loops.
    pub fn set_step_budget(&mut self, budget: Option<u64>) {
        self.step_budget = budget;
    }

    /// Returns telemetry from the most recent invocation.
    pub const fn stats(&self) -> TailCallStats {
        self.stats
    }

    /// Registers a function and returns its function index.
    pub fn register_func(&mut self, func: TailFunc) -> u32 {
        let idx = self.funcs.len() as u32;
        self.funcs.push(func);
        idx
    }

    /// Registers an indirect call table and returns its table index.
    pub fn register_table(&mut self, table: TailCallTable) -> u32 {
        let idx = self.tables.len() as u32;
        self.tables.push(table);
        idx
    }

    /// Invokes `func_idx` with `args` using an iterative trampoline loop.
    /// `return_call` and `return_call_indirect` reuse the top `TailCallFrame` in place,
    /// guaranteeing O(1) call-stack space regardless of tail-recursion depth.
    pub fn invoke(&mut self, func_idx: u32, args: &[i64]) -> Result<Vec<i64>, TailCallError> {
        self.stats = TailCallStats::default();

        let entry = self
            .funcs
            .get(func_idx as usize)
            .ok_or(TailCallError::UnknownFunction(func_idx))?;
        if args.len() != entry.param_count {
            return Err(TailCallError::ArityMismatch {
                func_idx,
                expected: entry.param_count,
                actual: args.len(),
            });
        }

        let mut init_locals = Vec::with_capacity(entry.param_count + entry.extra_locals);
        init_locals.extend_from_slice(args);
        init_locals.resize(entry.param_count + entry.extra_locals, 0);

        let mut frames = vec![TailCallFrame {
            func_idx,
            locals: init_locals,
            pc: 0,
            stack_base: 0,
            result_count: entry.result_count,
        }];
        self.stats.peak_stack_depth = 1;
        let mut operands: Vec<i64> = Vec::with_capacity(64);

        while let Some(frame) = frames.last_mut() {
            if let Some(budget) = self.step_budget
                && self.stats.total_steps >= budget
            {
                return Err(TailCallError::StepBudgetExceeded { budget });
            }

            let cur_func_idx = frame.func_idx;
            let cur_pc = frame.pc;
            let body_len = self.funcs[cur_func_idx as usize].body.len();
            if cur_pc >= body_len {
                // Implicit return at end of function body.
                let finished = frames.pop().unwrap();
                let res_start = operands
                    .len()
                    .checked_sub(finished.result_count)
                    .ok_or(TailCallError::StackUnderflow {
                        func_idx: finished.func_idx,
                        pc: cur_pc,
                    })?;
                if frames.is_empty() {
                    return Ok(operands.drain(res_start..).collect());
                }
                let results: Vec<i64> = operands.drain(res_start..).collect();
                operands.truncate(finished.stack_base);
                operands.extend(results);
                continue;
            }

            let op = self.funcs[cur_func_idx as usize].body[cur_pc];
            frame.pc += 1;
            self.stats.total_steps += 1;

            let pop1 = |ops: &mut Vec<i64>| -> Result<i64, TailCallError> {
                ops.pop().ok_or(TailCallError::StackUnderflow {
                    func_idx: cur_func_idx,
                    pc: cur_pc,
                })
            };
            let pop2 = |ops: &mut Vec<i64>| -> Result<(i64, i64), TailCallError> {
                let b = pop1(ops)?;
                let a = pop1(ops)?;
                Ok((a, b))
            };

            match op {
                TailOp::LocalGet(idx) => {
                    let v = *frame
                        .locals
                        .get(idx as usize)
                        .ok_or(TailCallError::InvalidLocal {
                            func_idx: cur_func_idx,
                            local_idx: idx,
                        })?;
                    operands.push(v);
                }
                TailOp::LocalSet(idx) => {
                    let v = pop1(&mut operands)?;
                    let slot = frame
                        .locals
                        .get_mut(idx as usize)
                        .ok_or(TailCallError::InvalidLocal {
                            func_idx: cur_func_idx,
                            local_idx: idx,
                        })?;
                    *slot = v;
                }
                TailOp::LocalTee(idx) => {
                    let v = *operands.last().ok_or(TailCallError::StackUnderflow {
                        func_idx: cur_func_idx,
                        pc: cur_pc,
                    })?;
                    let slot = frame
                        .locals
                        .get_mut(idx as usize)
                        .ok_or(TailCallError::InvalidLocal {
                            func_idx: cur_func_idx,
                            local_idx: idx,
                        })?;
                    *slot = v;
                }
                TailOp::I64Const(c) => operands.push(c),
                TailOp::I64Add => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a.wrapping_add(b));
                }
                TailOp::I64Sub => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a.wrapping_sub(b));
                }
                TailOp::I64Mul => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a.wrapping_mul(b));
                }
                TailOp::I64DivS => {
                    let (a, b) = pop2(&mut operands)?;
                    if b == 0 {
                        return Err(TailCallError::IntegerDivideByZero);
                    }
                    operands.push(a.wrapping_div(b));
                }
                TailOp::I64RemS => {
                    let (a, b) = pop2(&mut operands)?;
                    if b == 0 {
                        return Err(TailCallError::IntegerDivideByZero);
                    }
                    operands.push(a.wrapping_rem(b));
                }
                TailOp::I64And => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a & b);
                }
                TailOp::I64Or => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a | b);
                }
                TailOp::I64Xor => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(a ^ b);
                }
                TailOp::I64Eqz => {
                    let a = pop1(&mut operands)?;
                    operands.push(i64::from(a == 0));
                }
                TailOp::I64Eq => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a == b));
                }
                TailOp::I64Ne => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a != b));
                }
                TailOp::I64LtS => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a < b));
                }
                TailOp::I64GtS => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a > b));
                }
                TailOp::I64LeS => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a <= b));
                }
                TailOp::I64GeS => {
                    let (a, b) = pop2(&mut operands)?;
                    operands.push(i64::from(a >= b));
                }
                TailOp::Drop => {
                    pop1(&mut operands)?;
                }
                TailOp::Select => {
                    let cond = pop1(&mut operands)?;
                    let val2 = pop1(&mut operands)?;
                    let val1 = pop1(&mut operands)?;
                    operands.push(if cond != 0 { val1 } else { val2 });
                }
                TailOp::Jump(target) => {
                    frame.pc = target;
                }
                TailOp::BranchIfZero(target) => {
                    let cond = pop1(&mut operands)?;
                    if cond == 0 {
                        frame.pc = target;
                    }
                }
                TailOp::BranchIfNonZero(target) => {
                    let cond = pop1(&mut operands)?;
                    if cond != 0 {
                        frame.pc = target;
                    }
                }
                TailOp::Call { func_idx: target } => {
                    if frames.len() >= self.max_call_depth {
                        return Err(TailCallError::CallStackExhausted {
                            limit: self.max_call_depth,
                        });
                    }
                    let callee = self
                        .funcs
                        .get(target as usize)
                        .ok_or(TailCallError::UnknownFunction(target))?;
                    let param_count = callee.param_count;
                    let total_locals = param_count + callee.extra_locals;
                    let res_count = callee.result_count;
                    let arg_start = operands.len().checked_sub(param_count).ok_or(
                        TailCallError::StackUnderflow {
                            func_idx: cur_func_idx,
                            pc: cur_pc,
                        },
                    )?;
                    let mut locals = Vec::with_capacity(total_locals);
                    locals.extend(operands.drain(arg_start..));
                    locals.resize(total_locals, 0);
                    let stack_base = operands.len();
                    frames.push(TailCallFrame {
                        func_idx: target,
                        locals,
                        pc: 0,
                        stack_base,
                        result_count: res_count,
                    });
                    self.stats.total_normal_calls += 1;
                    if frames.len() > self.stats.peak_stack_depth {
                        self.stats.peak_stack_depth = frames.len();
                    }
                }
                TailOp::ReturnCall { func_idx: target } => {
                    let callee = self
                        .funcs
                        .get(target as usize)
                        .ok_or(TailCallError::UnknownFunction(target))?;
                    let param_count = callee.param_count;
                    let total_locals = param_count + callee.extra_locals;
                    let res_count = callee.result_count;
                    let arg_start = operands.len().checked_sub(param_count).ok_or(
                        TailCallError::StackUnderflow {
                            func_idx: cur_func_idx,
                            pc: cur_pc,
                        },
                    )?;
                    // Reuse current frame's locals vector and stack base in-place (O(1) stack space).
                    let stack_base = frame.stack_base;
                    let mut new_locals = Vec::with_capacity(total_locals);
                    new_locals.extend(operands.drain(arg_start..));
                    new_locals.resize(total_locals, 0);
                    operands.truncate(stack_base);

                    frame.func_idx = target;
                    frame.locals = new_locals;
                    frame.pc = 0;
                    frame.result_count = res_count;
                    self.stats.total_tail_calls += 1;
                }
                TailOp::ReturnCallIndirect {
                    table_idx,
                    type_idx,
                } => {
                    let slot = pop1(&mut operands)? as u32;
                    let table = self
                        .tables
                        .get(table_idx as usize)
                        .ok_or(TailCallError::UnknownTable(table_idx))?;
                    let target = table.get(slot).ok_or(TailCallError::UndefinedTableElement {
                        table_idx,
                        slot,
                    })?;
                    let callee = self
                        .funcs
                        .get(target as usize)
                        .ok_or(TailCallError::UnknownFunction(target))?;
                    if callee.type_idx != type_idx {
                        return Err(TailCallError::IndirectCallTypeMismatch {
                            expected_type: type_idx,
                            actual_type: callee.type_idx,
                        });
                    }
                    let param_count = callee.param_count;
                    let total_locals = param_count + callee.extra_locals;
                    let res_count = callee.result_count;
                    let arg_start = operands.len().checked_sub(param_count).ok_or(
                        TailCallError::StackUnderflow {
                            func_idx: cur_func_idx,
                            pc: cur_pc,
                        },
                    )?;
                    let stack_base = frame.stack_base;
                    let mut new_locals = Vec::with_capacity(total_locals);
                    new_locals.extend(operands.drain(arg_start..));
                    new_locals.resize(total_locals, 0);
                    operands.truncate(stack_base);

                    frame.func_idx = target;
                    frame.locals = new_locals;
                    frame.pc = 0;
                    frame.result_count = res_count;
                    self.stats.total_tail_calls += 1;
                }
                TailOp::Return => {
                    let finished = frames.pop().unwrap();
                    let res_start = operands
                        .len()
                        .checked_sub(finished.result_count)
                        .ok_or(TailCallError::StackUnderflow {
                            func_idx: finished.func_idx,
                            pc: cur_pc,
                        })?;
                    if frames.is_empty() {
                        return Ok(operands.drain(res_start..).collect());
                    }
                    let results: Vec<i64> = operands.drain(res_start..).collect();
                    operands.truncate(finished.stack_base);
                    operands.extend(results);
                }
            }
        }
        Ok(Vec::new())
    }
}

// ============================================================================
// Section 4: WebAssembly Component Model Canonical ABI
// ============================================================================

/// Maximum number of core values passed directly in flat parameter position.
pub const MAX_FLAT_PARAMS: usize = 16;

/// Maximum number of core values returned directly in flat result position.
pub const MAX_FLAT_RESULTS: usize = 1;

/// Bit 31 marker used by `Latin1OrUtf16` string encoding to indicate UTF-16.
pub const LATIN1_UTF16_TAG: u32 = 1 << 31;

/// String encoding option in the Component Model Canonical ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StringEncoding {
    /// UTF-8 encoded bytes (align 1, byte length).
    Utf8,
    /// UTF-16LE encoded code units (align 2, code-unit length).
    Utf16,
    /// Compact Latin-1 (bit 31 = 0, align 1) or UTF-16LE (bit 31 = 1, align 2).
    Latin1OrUtf16,
}

/// Unique identifier for a Component Model resource type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceTypeId(pub u32);

/// Index handle in a Component Model `ResourceTable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceHandle(pub u32);

/// Core WebAssembly scalar type used in flattened Canonical ABI signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreValType {
    I32,
    I64,
    F32,
    F64,
}

impl CoreValType {
    /// Canonical ABI `join(a, b)` for unifying variant case flat types.
    pub const fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::I32, Self::I32) => Self::I32,
            (Self::F32, Self::F32) => Self::F32,
            (Self::I32, Self::F32) | (Self::F32, Self::I32) => Self::I32,
            (Self::F64, Self::F64) => Self::F64,
            _ => Self::I64,
        }
    }
}

/// Core WebAssembly scalar value used in flattened Canonical ABI lowering/lifting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CoreVal {
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
}

impl CoreVal {
    /// Returns the `CoreValType` of this value.
    pub const fn val_type(self) -> CoreValType {
        match self {
            Self::I32(_) => CoreValType::I32,
            Self::I64(_) => CoreValType::I64,
            Self::F32(_) => CoreValType::F32,
            Self::F64(_) => CoreValType::F64,
        }
    }

    /// Coerces this `CoreVal` to a wider joined `CoreValType` per Canonical ABI variant rules.
    pub fn coerce_to(self, target: CoreValType) -> Self {
        match (self, target) {
            (v, t) if v.val_type() == t => v,
            (Self::F32(f), CoreValType::I32) => Self::I32(f.to_bits() as i32),
            (Self::I32(i), CoreValType::I64) => Self::I64((i as u32) as i64),
            (Self::F32(f), CoreValType::I64) => Self::I64(f.to_bits() as i64),
            (Self::F64(f), CoreValType::I64) => Self::I64(f.to_bits() as i64),
            _ => self,
        }
    }

    /// Reinterprets a joined `CoreVal` back to the narrower `target` type during lift.
    pub fn uncoerce_to(self, target: CoreValType) -> Result<Self, CanonAbiError> {
        match (self, target) {
            (v, t) if v.val_type() == t => Ok(v),
            (Self::I32(i), CoreValType::F32) => Ok(Self::F32(f32::from_bits(i as u32))),
            (Self::I64(i), CoreValType::I32) => Ok(Self::I32(i as i32)),
            (Self::I64(i), CoreValType::F32) => Ok(Self::F32(f32::from_bits(i as u32))),
            (Self::I64(i), CoreValType::F64) => Ok(Self::F64(f64::from_bits(i as u64))),
            _ => Err(CanonAbiError::FlatTypeMismatch {
                expected: target,
                actual: self.val_type(),
            }),
        }
    }
}

/// Error produced by Component Model Canonical ABI validation, lowering, or lifting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonAbiError {
    /// Linear memory pointer was not aligned to the required alignment.
    UnalignedPointer { ptr: u32, align: u32 },
    /// Linear memory read or write exceeded memory bounds.
    MemoryOutOfBounds {
        ptr: u64,
        len: u64,
        memory_len: u64,
    },
    /// `cabi_realloc` could not allocate the requested size.
    AllocationFailed { size: u32, align: u32 },
    /// Value did not conform to the expected `CanonType`.
    TypeMismatch {
        expected: String,
        actual: String,
    },
    /// Invalid UTF-8 byte sequence encountered when lifting a string.
    InvalidUtf8 { detail: String },
    /// Invalid UTF-16 (unpaired surrogate) encountered when lifting a string.
    InvalidUtf16 { code_unit: u16, index: usize },
    /// Invalid Unicode scalar value encountered when lifting a `char`.
    InvalidChar { code_point: u32 },
    /// Variant, enum, option, or result discriminant exceeded valid case count.
    InvalidDiscriminant { discriminant: u32, max_cases: usize },
    /// Record or tuple field count or name did not match the declared schema.
    FieldMismatch {
        expected: String,
        actual: String,
    },
    /// Flat core value slice had the wrong length.
    FlatArityMismatch { expected: usize, actual: usize },
    /// Flat core value had the wrong `CoreValType`.
    FlatTypeMismatch {
        expected: CoreValType,
        actual: CoreValType,
    },
    /// Resource handle was not found in `ResourceTable`.
    UnknownResourceHandle(ResourceHandle),
    /// Resource handle belonged to a different `ResourceTypeId`.
    ResourceTypeMismatch {
        handle: ResourceHandle,
        expected: ResourceTypeId,
        actual: ResourceTypeId,
    },
    /// Attempted to drop or transfer an `own<T>` resource while active borrows exist.
    ResourceHasActiveBorrows {
        handle: ResourceHandle,
        lend_count: u32,
    },
    /// Attempted to lower a `borrow<T>` handle as `own<T>`.
    CannotTransferBorrow(ResourceHandle),
    /// Flags type had more than 64 flags (unsupported by u64 bitmask).
    TooManyFlags { count: usize },
}

impl fmt::Display for CanonAbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnalignedPointer { ptr, align } => {
                write!(f, "unaligned Canonical ABI pointer 0x{ptr:x} (align {align})")
            }
            Self::MemoryOutOfBounds {
                ptr,
                len,
                memory_len,
            } => write!(
                f,
                "Canonical ABI memory out of bounds: {ptr} + {len} > {memory_len}"
            ),
            Self::AllocationFailed { size, align } => {
                write!(f, "cabi_realloc failed for size={size}, align={align}")
            }
            Self::TypeMismatch { expected, actual } => {
                write!(f, "Canonical ABI type mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidUtf8 { detail } => write!(f, "invalid UTF-8 string: {detail}"),
            Self::InvalidUtf16 { code_unit, index } => write!(
                f,
                "invalid UTF-16 unpaired surrogate 0x{code_unit:04x} at code unit {index}"
            ),
            Self::InvalidChar { code_point } => {
                write!(f, "invalid Unicode scalar value 0x{code_point:x}")
            }
            Self::InvalidDiscriminant {
                discriminant,
                max_cases,
            } => write!(
                f,
                "invalid discriminant {discriminant} (max cases {max_cases})"
            ),
            Self::FieldMismatch { expected, actual } => {
                write!(f, "record/tuple field mismatch: expected {expected}, got {actual}")
            }
            Self::FlatArityMismatch { expected, actual } => {
                write!(f, "flat ABI arity mismatch: expected {expected}, got {actual}")
            }
            Self::FlatTypeMismatch { expected, actual } => {
                write!(f, "flat ABI type mismatch: expected {expected:?}, got {actual:?}")
            }
            Self::UnknownResourceHandle(h) => write!(f, "unknown resource handle {}", h.0),
            Self::ResourceTypeMismatch {
                handle,
                expected,
                actual,
            } => write!(
                f,
                "resource handle {} has type {}, expected {}",
                handle.0, actual.0, expected.0
            ),
            Self::ResourceHasActiveBorrows { handle, lend_count } => write!(
                f,
                "cannot drop/transfer owned resource {} with {lend_count} active borrow(s)",
                handle.0
            ),
            Self::CannotTransferBorrow(h) => {
                write!(f, "cannot lower borrowed resource handle {} as own", h.0)
            }
            Self::TooManyFlags { count } => {
                write!(f, "flags count {count} exceeds 64-bit representation")
            }
        }
    }
}

impl std::error::Error for CanonAbiError {}

/// Component Model interface type (WIT / Canonical ABI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonType {
    Bool,
    S8,
    U8,
    S16,
    U16,
    S32,
    U32,
    S64,
    U64,
    F32,
    F64,
    Char,
    String,
    List(Box<CanonType>),
    Record(Vec<(String, CanonType)>),
    Tuple(Vec<CanonType>),
    Variant(Vec<(String, Option<CanonType>)>),
    Enum(Vec<String>),
    Option(Box<CanonType>),
    Result {
        ok: Option<Box<CanonType>>,
        err: Option<Box<CanonType>>,
    },
    Flags(Vec<String>),
    Own(ResourceTypeId),
    Borrow(ResourceTypeId),
}

/// Aligns `offset` upward to the next multiple of `align` (must be power of two >= 1).
pub const fn align_to(offset: u32, align: u32) -> u32 {
    if align <= 1 {
        return offset;
    }
    let rem = offset % align;
    if rem == 0 {
        offset
    } else {
        offset + (align - rem)
    }
}

impl CanonType {
    /// Byte size of a variant/enum discriminant for `num_cases` cases.
    pub const fn discriminant_size(num_cases: usize) -> u32 {
        if num_cases <= 256 {
            1
        } else if num_cases <= 65_536 {
            2
        } else {
            4
        }
    }

    /// Byte size of a `flags` bitset with `num_flags` named flags.
    pub const fn flags_byte_size(num_flags: usize) -> u32 {
        if num_flags == 0 {
            0
        } else if num_flags <= 8 {
            1
        } else if num_flags <= 16 {
            2
        } else {
            (((num_flags - 1) / 32) + 1) as u32 * 4
        }
    }

    /// Alignment in bytes of a `flags` bitset with `num_flags` named flags.
    pub const fn flags_align(num_flags: usize) -> u32 {
        if num_flags <= 8 {
            1
        } else if num_flags <= 16 {
            2
        } else {
            4
        }
    }

    /// Canonical ABI memory alignment in bytes.
    pub fn align_of(&self) -> u32 {
        match self {
            Self::Bool | Self::S8 | Self::U8 => 1,
            Self::S16 | Self::U16 => 2,
            Self::S32
            | Self::U32
            | Self::F32
            | Self::Char
            | Self::String
            | Self::List(_)
            | Self::Own(_)
            | Self::Borrow(_) => 4,
            Self::S64 | Self::U64 | Self::F64 => 8,
            Self::Record(fields) => fields
                .iter()
                .map(|(_, ty)| ty.align_of())
                .max()
                .unwrap_or(1),
            Self::Tuple(fields) => fields.iter().map(Self::align_of).max().unwrap_or(1),
            Self::Variant(cases) => {
                let disc_align = Self::discriminant_size(cases.len());
                let payload_align = cases
                    .iter()
                    .filter_map(|(_, payload)| payload.as_ref().map(Self::align_of))
                    .max()
                    .unwrap_or(1);
                disc_align.max(payload_align)
            }
            Self::Enum(cases) => Self::discriminant_size(cases.len()),
            Self::Option(inner) => 1u32.max(inner.align_of()),
            Self::Result { ok, err } => {
                let ok_a = ok.as_ref().map_or(1, |t| t.align_of());
                let err_a = err.as_ref().map_or(1, |t| t.align_of());
                1u32.max(ok_a).max(err_a)
            }
            Self::Flags(names) => Self::flags_align(names.len()),
        }
    }

    /// Canonical ABI memory size in bytes.
    pub fn size_of(&self) -> u32 {
        match self {
            Self::Bool | Self::S8 | Self::U8 => 1,
            Self::S16 | Self::U16 => 2,
            Self::S32 | Self::U32 | Self::F32 | Self::Char | Self::Own(_) | Self::Borrow(_) => 4,
            Self::S64 | Self::U64 | Self::F64 | Self::String | Self::List(_) => 8,
            Self::Record(fields) => {
                let mut offset = 0u32;
                let mut max_align = 1u32;
                for (_, ty) in fields {
                    let a = ty.align_of();
                    max_align = max_align.max(a);
                    offset = align_to(offset, a) + ty.size_of();
                }
                align_to(offset, max_align)
            }
            Self::Tuple(fields) => {
                let mut offset = 0u32;
                let mut max_align = 1u32;
                for ty in fields {
                    let a = ty.align_of();
                    max_align = max_align.max(a);
                    offset = align_to(offset, a) + ty.size_of();
                }
                align_to(offset, max_align)
            }
            Self::Variant(cases) => {
                let disc_sz = Self::discriminant_size(cases.len());
                let max_payload_align = cases
                    .iter()
                    .filter_map(|(_, p)| p.as_ref().map(Self::align_of))
                    .max()
                    .unwrap_or(1);
                let payload_offset = align_to(disc_sz, max_payload_align);
                let max_payload_size = cases
                    .iter()
                    .filter_map(|(_, p)| p.as_ref().map(Self::size_of))
                    .max()
                    .unwrap_or(0);
                let total_align = disc_sz.max(max_payload_align);
                align_to(payload_offset + max_payload_size, total_align)
            }
            Self::Enum(cases) => Self::discriminant_size(cases.len()),
            Self::Option(inner) => {
                let payload_offset = align_to(1, inner.align_of());
                align_to(payload_offset + inner.size_of(), inner.align_of().max(1))
            }
            Self::Result { ok, err } => {
                let ok_a = ok.as_ref().map_or(1, |t| t.align_of());
                let err_a = err.as_ref().map_or(1, |t| t.align_of());
                let max_a = ok_a.max(err_a).max(1);
                let payload_offset = align_to(1, max_a);
                let ok_s = ok.as_ref().map_or(0, |t| t.size_of());
                let err_s = err.as_ref().map_or(0, |t| t.size_of());
                align_to(payload_offset + ok_s.max(err_s), max_a)
            }
            Self::Flags(names) => Self::flags_byte_size(names.len()),
        }
    }

    /// Computes the byte offset of each field in a `Record`.
    pub fn record_field_offsets(fields: &[(String, Self)]) -> Vec<u32> {
        let mut offsets = Vec::with_capacity(fields.len());
        let mut cur = 0u32;
        for (_, ty) in fields {
            cur = align_to(cur, ty.align_of());
            offsets.push(cur);
            cur += ty.size_of();
        }
        offsets
    }

    /// Computes the byte offset of each element in a `Tuple`.
    pub fn tuple_field_offsets(fields: &[Self]) -> Vec<u32> {
        let mut offsets = Vec::with_capacity(fields.len());
        let mut cur = 0u32;
        for ty in fields {
            cur = align_to(cur, ty.align_of());
            offsets.push(cur);
            cur += ty.size_of();
        }
        offsets
    }

    /// Computes the byte offset of the payload in a `Variant`.
    pub fn variant_payload_offset(cases: &[(String, Option<Self>)]) -> u32 {
        let disc_sz = Self::discriminant_size(cases.len());
        let max_payload_align = cases
            .iter()
            .filter_map(|(_, p)| p.as_ref().map(Self::align_of))
            .max()
            .unwrap_or(1);
        align_to(disc_sz, max_payload_align)
    }

    /// Computes the flattened core WebAssembly value types for this `CanonType`.
    pub fn flat_types(&self) -> Vec<CoreValType> {
        match self {
            Self::Bool
            | Self::S8
            | Self::U8
            | Self::S16
            | Self::U16
            | Self::S32
            | Self::U32
            | Self::Char
            | Self::Enum(_)
            | Self::Own(_)
            | Self::Borrow(_) => vec![CoreValType::I32],
            Self::S64 | Self::U64 => vec![CoreValType::I64],
            Self::F32 => vec![CoreValType::F32],
            Self::F64 => vec![CoreValType::F64],
            Self::String | Self::List(_) => vec![CoreValType::I32, CoreValType::I32],
            Self::Record(fields) => fields.iter().flat_map(|(_, t)| t.flat_types()).collect(),
            Self::Tuple(fields) => fields.iter().flat_map(Self::flat_types).collect(),
            Self::Variant(cases) => {
                let mut payload_flat: Vec<CoreValType> = Vec::new();
                for (_, payload) in cases {
                    if let Some(ty) = payload {
                        for (i, ft) in ty.flat_types().into_iter().enumerate() {
                            if i < payload_flat.len() {
                                payload_flat[i] = payload_flat[i].join(ft);
                            } else {
                                payload_flat.push(ft);
                            }
                        }
                    }
                }
                let mut out = Vec::with_capacity(1 + payload_flat.len());
                out.push(CoreValType::I32);
                out.extend(payload_flat);
                out
            }
            Self::Option(inner) => {
                let mut out = vec![CoreValType::I32];
                out.extend(inner.flat_types());
                out
            }
            Self::Result { ok, err } => {
                let mut payload_flat: Vec<CoreValType> = Vec::new();
                for ty in [ok, err].into_iter().flatten() {
                    for (i, ft) in ty.flat_types().into_iter().enumerate() {
                        if i < payload_flat.len() {
                            payload_flat[i] = payload_flat[i].join(ft);
                        } else {
                            payload_flat.push(ft);
                        }
                    }
                }
                let mut out = Vec::with_capacity(1 + payload_flat.len());
                out.push(CoreValType::I32);
                out.extend(payload_flat);
                out
            }
            Self::Flags(names) => {
                if names.is_empty() {
                    Vec::new()
                } else {
                    let words = ((names.len() - 1) / 32) + 1;
                    vec![CoreValType::I32; words]
                }
            }
        }
    }
}

/// Component Model interface value.
#[derive(Debug, Clone, PartialEq)]
pub enum CanonVal {
    Bool(bool),
    S8(i8),
    U8(u8),
    S16(i16),
    U16(u16),
    S32(i32),
    U32(u32),
    S64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    Char(char),
    String(String),
    List(Vec<CanonVal>),
    Record(Vec<(String, CanonVal)>),
    Tuple(Vec<CanonVal>),
    Variant {
        case_index: u32,
        payload: Option<Box<CanonVal>>,
    },
    Enum(u32),
    Option(Option<Box<CanonVal>>),
    Result(Result<Option<Box<CanonVal>>, Option<Box<CanonVal>>>),
    Flags(u64),
    Own(ResourceHandle),
    Borrow(ResourceHandle),
}

impl CanonVal {
    /// Human-readable kind name for error reporting.
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "bool",
            Self::S8(_) => "s8",
            Self::U8(_) => "u8",
            Self::S16(_) => "s16",
            Self::U16(_) => "u16",
            Self::S32(_) => "s32",
            Self::U32(_) => "u32",
            Self::S64(_) => "s64",
            Self::U64(_) => "u64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::Char(_) => "char",
            Self::String(_) => "string",
            Self::List(_) => "list",
            Self::Record(_) => "record",
            Self::Tuple(_) => "tuple",
            Self::Variant { .. } => "variant",
            Self::Enum(_) => "enum",
            Self::Option(_) => "option",
            Self::Result(_) => "result",
            Self::Flags(_) => "flags",
            Self::Own(_) => "own",
            Self::Borrow(_) => "borrow",
        }
    }
}

/// Safe linear memory view with a bump `cabi_realloc` allocator for Canonical ABI marshaling.
#[derive(Debug, Clone)]
pub struct LinearMemoryView {
    data: Vec<u8>,
    heap_cursor: u32,
    max_bytes: usize,
    alloc_count: u64,
}

impl LinearMemoryView {
    /// Creates a new `LinearMemoryView` initialized to `initial_bytes` zeroed bytes,
    /// with bump allocations starting at `heap_base` (aligned to 8).
    pub fn new(initial_bytes: usize, max_bytes: usize, heap_base: u32) -> Self {
        let cap = initial_bytes.min(max_bytes);
        Self {
            data: vec![0u8; cap],
            heap_cursor: align_to(heap_base.max(8), 8),
            max_bytes,
            alloc_count: 0,
        }
    }

    /// Current byte length of linear memory.
    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    /// Number of allocations served by `cabi_realloc`.
    pub const fn alloc_count(&self) -> u64 {
        self.alloc_count
    }

    /// Immutable slice of the underlying memory bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Mutable slice of the underlying memory bytes.
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Component Model `cabi_realloc(old_ptr, old_size, align, new_size)`.
    pub fn cabi_realloc(
        &mut self,
        old_ptr: u32,
        old_size: u32,
        align: u32,
        new_size: u32,
    ) -> Result<u32, CanonAbiError> {
        let align = align.max(1);
        if !align.is_power_of_two() {
            return Err(CanonAbiError::AllocationFailed {
                size: new_size,
                align,
            });
        }
        if new_size == 0 {
            return Ok(align);
        }
        let aligned = align_to(self.heap_cursor, align);
        let Some(end) = aligned.checked_add(new_size) else {
            return Err(CanonAbiError::AllocationFailed {
                size: new_size,
                align,
            });
        };
        if (end as usize) > self.max_bytes {
            return Err(CanonAbiError::AllocationFailed {
                size: new_size,
                align,
            });
        }
        if (end as usize) > self.data.len() {
            let new_len = align_to(end, WASM_PAGE_SIZE as u32) as usize;
            self.data.resize(new_len.min(self.max_bytes), 0);
        }
        if old_ptr != 0 && old_size > 0 {
            let copy_len = old_size.min(new_size) as usize;
            let old_end = (old_ptr as usize).saturating_add(copy_len);
            if old_end <= self.data.len() {
                self.data
                    .copy_within(old_ptr as usize..old_end, aligned as usize);
            }
        }
        self.heap_cursor = end;
        self.alloc_count += 1;
        Ok(aligned)
    }

    fn check_access(&self, ptr: u32, len: u32, align: u32) -> Result<(usize, usize), CanonAbiError> {
        if align > 1 && !ptr.is_multiple_of(align) {
            return Err(CanonAbiError::UnalignedPointer { ptr, align });
        }
        let end = (ptr as u64) + (len as u64);
        if end > self.data.len() as u64 {
            return Err(CanonAbiError::MemoryOutOfBounds {
                ptr: ptr as u64,
                len: len as u64,
                memory_len: self.data.len() as u64,
            });
        }
        Ok((ptr as usize, end as usize))
    }

    /// Reads raw bytes at `ptr` with alignment check.
    pub fn read_bytes(&self, ptr: u32, len: u32, align: u32) -> Result<&[u8], CanonAbiError> {
        let (s, e) = self.check_access(ptr, len, align)?;
        Ok(&self.data[s..e])
    }

    /// Writes raw bytes at `ptr` with alignment check.
    pub fn write_bytes(&mut self, ptr: u32, bytes: &[u8], align: u32) -> Result<(), CanonAbiError> {
        let (s, e) = self.check_access(ptr, bytes.len() as u32, align)?;
        self.data[s..e].copy_from_slice(bytes);
        Ok(())
    }

    pub fn read_u8(&self, ptr: u32) -> Result<u8, CanonAbiError> {
        Ok(self.read_bytes(ptr, 1, 1)?[0])
    }

    pub fn write_u8(&mut self, ptr: u32, val: u8) -> Result<(), CanonAbiError> {
        self.write_bytes(ptr, &[val], 1)
    }

    pub fn read_u16(&self, ptr: u32) -> Result<u16, CanonAbiError> {
        let b = self.read_bytes(ptr, 2, 2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn write_u16(&mut self, ptr: u32, val: u16) -> Result<(), CanonAbiError> {
        self.write_bytes(ptr, &val.to_le_bytes(), 2)
    }

    pub fn read_u32(&self, ptr: u32) -> Result<u32, CanonAbiError> {
        let b = self.read_bytes(ptr, 4, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn write_u32(&mut self, ptr: u32, val: u32) -> Result<(), CanonAbiError> {
        self.write_bytes(ptr, &val.to_le_bytes(), 4)
    }

    pub fn read_u64(&self, ptr: u32) -> Result<u64, CanonAbiError> {
        let b = self.read_bytes(ptr, 8, 8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn write_u64(&mut self, ptr: u32, val: u64) -> Result<(), CanonAbiError> {
        self.write_bytes(ptr, &val.to_le_bytes(), 8)
    }

    pub fn read_f32(&self, ptr: u32) -> Result<f32, CanonAbiError> {
        let bits = self.read_u32(ptr)?;
        let f = f32::from_bits(bits);
        Ok(if f.is_nan() { CANONICAL_NAN_F32 } else { f })
    }

    pub fn write_f32(&mut self, ptr: u32, val: f32) -> Result<(), CanonAbiError> {
        let v = if val.is_nan() { CANONICAL_NAN_F32 } else { val };
        self.write_u32(ptr, v.to_bits())
    }

    pub fn read_f64(&self, ptr: u32) -> Result<f64, CanonAbiError> {
        let bits = self.read_u64(ptr)?;
        let f = f64::from_bits(bits);
        Ok(if f.is_nan() { CANONICAL_NAN_F64 } else { f })
    }

    pub fn write_f64(&mut self, ptr: u32, val: f64) -> Result<(), CanonAbiError> {
        let v = if val.is_nan() { CANONICAL_NAN_F64 } else { val };
        self.write_u64(ptr, v.to_bits())
    }

    /// Allocates and encodes a string into linear memory according to `encoding`,
    /// returning `(ptr, tagged_code_unit_len)`.
    pub fn alloc_and_write_string(
        &mut self,
        s: &str,
        encoding: StringEncoding,
    ) -> Result<(u32, u32), CanonAbiError> {
        match encoding {
            StringEncoding::Utf8 => {
                let bytes = s.as_bytes();
                let len = bytes.len() as u32;
                let ptr = self.cabi_realloc(0, 0, 1, len)?;
                if len > 0 {
                    self.write_bytes(ptr, bytes, 1)?;
                }
                Ok((ptr, len))
            }
            StringEncoding::Utf16 => {
                let units: Vec<u16> = s.encode_utf16().collect();
                let byte_len = (units.len() * 2) as u32;
                let ptr = self.cabi_realloc(0, 0, 2, byte_len)?;
                for (i, u) in units.iter().enumerate() {
                    self.write_u16(ptr + (i as u32) * 2, *u)?;
                }
                Ok((ptr, units.len() as u32))
            }
            StringEncoding::Latin1OrUtf16 => {
                if s.chars().all(|c| (c as u32) <= 0xFF) {
                    let bytes: Vec<u8> = s.chars().map(|c| c as u8).collect();
                    let len = bytes.len() as u32;
                    let ptr = self.cabi_realloc(0, 0, 1, len)?;
                    if len > 0 {
                        self.write_bytes(ptr, &bytes, 1)?;
                    }
                    Ok((ptr, len))
                } else {
                    let units: Vec<u16> = s.encode_utf16().collect();
                    let byte_len = (units.len() * 2) as u32;
                    let ptr = self.cabi_realloc(0, 0, 2, byte_len)?;
                    for (i, u) in units.iter().enumerate() {
                        self.write_u16(ptr + (i as u32) * 2, *u)?;
                    }
                    Ok((ptr, (units.len() as u32) | LATIN1_UTF16_TAG))
                }
            }
        }
    }

    /// Reads and validates a string from linear memory according to `encoding`.
    pub fn read_string(
        &self,
        ptr: u32,
        tagged_len: u32,
        encoding: StringEncoding,
    ) -> Result<String, CanonAbiError> {
        match encoding {
            StringEncoding::Utf8 => {
                let bytes = self.read_bytes(ptr, tagged_len, 1)?;
                std::str::from_utf8(bytes)
                    .map(|s| s.to_string())
                    .map_err(|e| CanonAbiError::InvalidUtf8 {
                        detail: e.to_string(),
                    })
            }
            StringEncoding::Utf16 => self.read_utf16_string(ptr, tagged_len),
            StringEncoding::Latin1OrUtf16 => {
                if (tagged_len & LATIN1_UTF16_TAG) != 0 {
                    let code_units = tagged_len & !LATIN1_UTF16_TAG;
                    self.read_utf16_string(ptr, code_units)
                } else {
                    let bytes = self.read_bytes(ptr, tagged_len, 1)?;
                    Ok(bytes.iter().map(|&b| b as char).collect())
                }
            }
        }
    }

    fn read_utf16_string(&self, ptr: u32, code_units: u32) -> Result<String, CanonAbiError> {
        let byte_len = code_units
            .checked_mul(2)
            .ok_or(CanonAbiError::MemoryOutOfBounds {
                ptr: ptr as u64,
                len: (code_units as u64) * 2,
                memory_len: self.data.len() as u64,
            })?;
        let raw = self.read_bytes(ptr, byte_len, 2)?;
        let mut units = Vec::with_capacity(code_units as usize);
        for chunk in raw.as_chunks::<2>().0 {
            units.push(u16::from_le_bytes(*chunk));
        }
        let mut out = String::with_capacity(units.len());
        for (idx, decoded) in char::decode_utf16(units.iter().copied()).enumerate() {
            match decoded {
                Ok(c) => out.push(c),
                Err(e) => {
                    return Err(CanonAbiError::InvalidUtf16 {
                        code_unit: e.unpaired_surrogate(),
                        index: idx,
                    });
                }
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResourceEntry {
    ty: ResourceTypeId,
    rep: u32,
    is_own: bool,
    lend_count: u32,
}

/// Component Model resource handle table enforcing ownership, borrowing, and lend-count rules.
#[derive(Debug, Clone, Default)]
pub struct ResourceTable {
    entries: BTreeMap<u32, ResourceEntry>,
    next_handle: u32,
}

impl ResourceTable {
    /// Creates a new empty `ResourceTable` (handle 0 is reserved).
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            next_handle: 1,
        }
    }

    /// Number of currently live handles in the table.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no handles are currently live.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inserts a new `own<T>` resource handle with underlying `rep`.
    pub fn new_own(&mut self, ty: ResourceTypeId, rep: u32) -> ResourceHandle {
        let id = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        self.entries.insert(
            id,
            ResourceEntry {
                ty,
                rep,
                is_own: true,
                lend_count: 0,
            },
        );
        ResourceHandle(id)
    }

    /// Inserts a new `borrow<T>` resource handle with underlying `rep`.
    pub fn new_borrow(&mut self, ty: ResourceTypeId, rep: u32) -> ResourceHandle {
        let id = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        self.entries.insert(
            id,
            ResourceEntry {
                ty,
                rep,
                is_own: false,
                lend_count: 0,
            },
        );
        ResourceHandle(id)
    }

    /// Looks up the representation `rep` of a live handle, checking its `ResourceTypeId`.
    pub fn get_rep(
        &self,
        handle: ResourceHandle,
        expected_ty: ResourceTypeId,
    ) -> Result<u32, CanonAbiError> {
        let entry = self
            .entries
            .get(&handle.0)
            .ok_or(CanonAbiError::UnknownResourceHandle(handle))?;
        if entry.ty != expected_ty {
            return Err(CanonAbiError::ResourceTypeMismatch {
                handle,
                expected: expected_ty,
                actual: entry.ty,
            });
        }
        Ok(entry.rep)
    }

    /// Lends an `own<T>` handle for a borrow scope, incrementing its `lend_count`.
    pub fn lend_own(
        &mut self,
        handle: ResourceHandle,
        expected_ty: ResourceTypeId,
    ) -> Result<u32, CanonAbiError> {
        let entry = self
            .entries
            .get_mut(&handle.0)
            .ok_or(CanonAbiError::UnknownResourceHandle(handle))?;
        if entry.ty != expected_ty {
            return Err(CanonAbiError::ResourceTypeMismatch {
                handle,
                expected: expected_ty,
                actual: entry.ty,
            });
        }
        entry.lend_count += 1;
        Ok(entry.rep)
    }

    /// Ends a borrow scope on `handle`, decrementing its `lend_count`.
    pub fn end_borrow(&mut self, handle: ResourceHandle) -> Result<(), CanonAbiError> {
        let entry = self
            .entries
            .get_mut(&handle.0)
            .ok_or(CanonAbiError::UnknownResourceHandle(handle))?;
        entry.lend_count = entry.lend_count.saturating_sub(1);
        Ok(())
    }

    /// Transfers/drops an `own<T>` handle, trapping if it is a borrow or has active borrows.
    pub fn take_own(
        &mut self,
        handle: ResourceHandle,
        expected_ty: ResourceTypeId,
    ) -> Result<u32, CanonAbiError> {
        let entry = *self
            .entries
            .get(&handle.0)
            .ok_or(CanonAbiError::UnknownResourceHandle(handle))?;
        if entry.ty != expected_ty {
            return Err(CanonAbiError::ResourceTypeMismatch {
                handle,
                expected: expected_ty,
                actual: entry.ty,
            });
        }
        if !entry.is_own {
            return Err(CanonAbiError::CannotTransferBorrow(handle));
        }
        if entry.lend_count > 0 {
            return Err(CanonAbiError::ResourceHasActiveBorrows {
                handle,
                lend_count: entry.lend_count,
            });
        }
        self.entries.remove(&handle.0);
        Ok(entry.rep)
    }

    /// Returns the active `lend_count` of a handle.
    pub fn lend_count(&self, handle: ResourceHandle) -> Option<u32> {
        self.entries.get(&handle.0).map(|e| e.lend_count)
    }
}

/// Component Model Canonical ABI lowering, lifting, validation, and resource engine.
#[derive(Debug, Clone)]
pub struct CanonAbiEngine {
    pub string_encoding: StringEncoding,
    pub resources: ResourceTable,
    pub lower_ops: u64,
    pub lift_ops: u64,
}

impl Default for CanonAbiEngine {
    fn default() -> Self {
        Self::new(StringEncoding::Utf8)
    }
}

impl CanonAbiEngine {
    /// Creates a new Canonical ABI engine with the specified `StringEncoding`.
    pub fn new(string_encoding: StringEncoding) -> Self {
        Self {
            string_encoding,
            resources: ResourceTable::new(),
            lower_ops: 0,
            lift_ops: 0,
        }
    }

    /// Validates that `val` matches `ty` recursively.
    pub fn validate_val(&self, ty: &CanonType, val: &CanonVal) -> Result<(), CanonAbiError> {
        match (ty, val) {
            (CanonType::Bool, CanonVal::Bool(_))
            | (CanonType::S8, CanonVal::S8(_))
            | (CanonType::U8, CanonVal::U8(_))
            | (CanonType::S16, CanonVal::S16(_))
            | (CanonType::U16, CanonVal::U16(_))
            | (CanonType::S32, CanonVal::S32(_))
            | (CanonType::U32, CanonVal::U32(_))
            | (CanonType::S64, CanonVal::S64(_))
            | (CanonType::U64, CanonVal::U64(_))
            | (CanonType::F32, CanonVal::F32(_))
            | (CanonType::F64, CanonVal::F64(_))
            | (CanonType::Char, CanonVal::Char(_))
            | (CanonType::String, CanonVal::String(_)) => Ok(()),

            (CanonType::List(elem_ty), CanonVal::List(elems)) => {
                for e in elems {
                    self.validate_val(elem_ty, e)?;
                }
                Ok(())
            }
            (CanonType::Record(schema), CanonVal::Record(fields)) => {
                if schema.len() != fields.len() {
                    return Err(CanonAbiError::FieldMismatch {
                        expected: format!("{} fields", schema.len()),
                        actual: format!("{} fields", fields.len()),
                    });
                }
                for ((exp_name, exp_ty), (act_name, act_val)) in schema.iter().zip(fields.iter()) {
                    if exp_name != act_name {
                        return Err(CanonAbiError::FieldMismatch {
                            expected: exp_name.clone(),
                            actual: act_name.clone(),
                        });
                    }
                    self.validate_val(exp_ty, act_val)?;
                }
                Ok(())
            }
            (CanonType::Tuple(schema), CanonVal::Tuple(elems)) => {
                if schema.len() != elems.len() {
                    return Err(CanonAbiError::FieldMismatch {
                        expected: format!("{} tuple elements", schema.len()),
                        actual: format!("{} tuple elements", elems.len()),
                    });
                }
                for (exp_ty, act_val) in schema.iter().zip(elems.iter()) {
                    self.validate_val(exp_ty, act_val)?;
                }
                Ok(())
            }
            (CanonType::Variant(cases), CanonVal::Variant { case_index, payload }) => {
                let (_, expected_payload) = cases.get(*case_index as usize).ok_or(
                    CanonAbiError::InvalidDiscriminant {
                        discriminant: *case_index,
                        max_cases: cases.len(),
                    },
                )?;
                match (expected_payload, payload) {
                    (Some(pt), Some(pv)) => self.validate_val(pt, pv),
                    (None, None) => Ok(()),
                    (Some(_), None) => Err(CanonAbiError::TypeMismatch {
                        expected: "variant payload".to_string(),
                        actual: "none".to_string(),
                    }),
                    (None, Some(pv)) => Err(CanonAbiError::TypeMismatch {
                        expected: "unit variant case".to_string(),
                        actual: pv.kind_name().to_string(),
                    }),
                }
            }
            (CanonType::Enum(cases), CanonVal::Enum(disc)) => {
                if (*disc as usize) < cases.len() {
                    Ok(())
                } else {
                    Err(CanonAbiError::InvalidDiscriminant {
                        discriminant: *disc,
                        max_cases: cases.len(),
                    })
                }
            }
            (CanonType::Option(inner), CanonVal::Option(opt)) => {
                if let Some(v) = opt {
                    self.validate_val(inner, v)?;
                }
                Ok(())
            }
            (CanonType::Result { ok, err }, CanonVal::Result(res)) => match res {
                Ok(val_opt) => match (ok, val_opt) {
                    (Some(t), Some(v)) => self.validate_val(t, v),
                    (None, None) => Ok(()),
                    _ => Err(CanonAbiError::TypeMismatch {
                        expected: "matching result::ok payload".to_string(),
                        actual: "mismatched ok payload".to_string(),
                    }),
                },
                Err(val_opt) => match (err, val_opt) {
                    (Some(t), Some(v)) => self.validate_val(t, v),
                    (None, None) => Ok(()),
                    _ => Err(CanonAbiError::TypeMismatch {
                        expected: "matching result::err payload".to_string(),
                        actual: "mismatched err payload".to_string(),
                    }),
                },
            },
            (CanonType::Flags(names), CanonVal::Flags(_)) => {
                if names.len() > 64 {
                    return Err(CanonAbiError::TooManyFlags { count: names.len() });
                }
                Ok(())
            }
            (CanonType::Own(ty_id), CanonVal::Own(h)) => {
                self.resources.get_rep(*h, *ty_id)?;
                Ok(())
            }
            (CanonType::Borrow(ty_id), CanonVal::Borrow(h)) => {
                self.resources.get_rep(*h, *ty_id)?;
                Ok(())
            }
            _ => Err(CanonAbiError::TypeMismatch {
                expected: format!("{ty:?}"),
                actual: val.kind_name().to_string(),
            }),
        }
    }

    /// Allocates space via `cabi_realloc` and lowers `val` into `mem`, returning its pointer.
    pub fn lower_and_alloc(
        &mut self,
        ty: &CanonType,
        val: &CanonVal,
        mem: &mut LinearMemoryView,
    ) -> Result<u32, CanonAbiError> {
        self.validate_val(ty, val)?;
        let size = ty.size_of();
        let align = ty.align_of();
        let ptr = mem.cabi_realloc(0, 0, align, size)?;
        self.lower_to_memory(ty, val, mem, ptr)?;
        Ok(ptr)
    }

    /// Lowers a Component Model `CanonVal` into linear memory at `ptr`.
    pub fn lower_to_memory(
        &mut self,
        ty: &CanonType,
        val: &CanonVal,
        mem: &mut LinearMemoryView,
        ptr: u32,
    ) -> Result<(), CanonAbiError> {
        self.lower_ops += 1;
        let align = ty.align_of();
        if align > 1 && !ptr.is_multiple_of(align) {
            return Err(CanonAbiError::UnalignedPointer { ptr, align });
        }
        match (ty, val) {
            (CanonType::Bool, CanonVal::Bool(b)) => mem.write_u8(ptr, u8::from(*b)),
            (CanonType::S8, CanonVal::S8(v)) => mem.write_u8(ptr, *v as u8),
            (CanonType::U8, CanonVal::U8(v)) => mem.write_u8(ptr, *v),
            (CanonType::S16, CanonVal::S16(v)) => mem.write_u16(ptr, *v as u16),
            (CanonType::U16, CanonVal::U16(v)) => mem.write_u16(ptr, *v),
            (CanonType::S32, CanonVal::S32(v)) => mem.write_u32(ptr, *v as u32),
            (CanonType::U32, CanonVal::U32(v)) => mem.write_u32(ptr, *v),
            (CanonType::S64, CanonVal::S64(v)) => mem.write_u64(ptr, *v as u64),
            (CanonType::U64, CanonVal::U64(v)) => mem.write_u64(ptr, *v),
            (CanonType::F32, CanonVal::F32(v)) => mem.write_f32(ptr, *v),
            (CanonType::F64, CanonVal::F64(v)) => mem.write_f64(ptr, *v),
            (CanonType::Char, CanonVal::Char(c)) => mem.write_u32(ptr, *c as u32),
            (CanonType::String, CanonVal::String(s)) => {
                let (data_ptr, len) = mem.alloc_and_write_string(s, self.string_encoding)?;
                mem.write_u32(ptr, data_ptr)?;
                mem.write_u32(ptr + 4, len)
            }
            (CanonType::List(elem_ty), CanonVal::List(elems)) => {
                let elem_size = elem_ty.size_of();
                let elem_align = elem_ty.align_of();
                let total_bytes = elem_size.checked_mul(elems.len() as u32).ok_or(
                    CanonAbiError::AllocationFailed {
                        size: u32::MAX,
                        align: elem_align,
                    },
                )?;
                let data_ptr = mem.cabi_realloc(0, 0, elem_align, total_bytes)?;
                for (i, e) in elems.iter().enumerate() {
                    self.lower_to_memory(elem_ty, e, mem, data_ptr + (i as u32) * elem_size)?;
                }
                mem.write_u32(ptr, data_ptr)?;
                mem.write_u32(ptr + 4, elems.len() as u32)
            }
            (CanonType::Record(schema), CanonVal::Record(fields)) => {
                let offsets = CanonType::record_field_offsets(schema);
                for (((_, f_ty), (_, f_val)), off) in schema.iter().zip(fields.iter()).zip(offsets)
                {
                    self.lower_to_memory(f_ty, f_val, mem, ptr + off)?;
                }
                Ok(())
            }
            (CanonType::Tuple(schema), CanonVal::Tuple(elems)) => {
                let offsets = CanonType::tuple_field_offsets(schema);
                for ((f_ty, f_val), off) in schema.iter().zip(elems.iter()).zip(offsets) {
                    self.lower_to_memory(f_ty, f_val, mem, ptr + off)?;
                }
                Ok(())
            }
            (CanonType::Variant(cases), CanonVal::Variant { case_index, payload }) => {
                let (_, case_ty) = cases.get(*case_index as usize).ok_or(
                    CanonAbiError::InvalidDiscriminant {
                        discriminant: *case_index,
                        max_cases: cases.len(),
                    },
                )?;
                self.write_discriminant(mem, ptr, *case_index, cases.len())?;
                if let (Some(ct), Some(cv)) = (case_ty, payload) {
                    let payload_off = CanonType::variant_payload_offset(cases);
                    self.lower_to_memory(ct, cv, mem, ptr + payload_off)?;
                }
                Ok(())
            }
            (CanonType::Enum(cases), CanonVal::Enum(disc)) => {
                if (*disc as usize) >= cases.len() {
                    return Err(CanonAbiError::InvalidDiscriminant {
                        discriminant: *disc,
                        max_cases: cases.len(),
                    });
                }
                self.write_discriminant(mem, ptr, *disc, cases.len())
            }
            (CanonType::Option(inner), CanonVal::Option(opt)) => match opt {
                None => mem.write_u8(ptr, 0),
                Some(v) => {
                    mem.write_u8(ptr, 1)?;
                    let off = align_to(1, inner.align_of());
                    self.lower_to_memory(inner, v, mem, ptr + off)
                }
            },
            (CanonType::Result { ok, err }, CanonVal::Result(res)) => {
                let max_a = ok
                    .as_ref()
                    .map_or(1, |t| t.align_of())
                    .max(err.as_ref().map_or(1, |t| t.align_of()))
                    .max(1);
                let payload_off = align_to(1, max_a);
                match res {
                    Ok(v_opt) => {
                        mem.write_u8(ptr, 0)?;
                        if let (Some(t), Some(v)) = (ok, v_opt) {
                            self.lower_to_memory(t, v, mem, ptr + payload_off)?;
                        }
                    }
                    Err(v_opt) => {
                        mem.write_u8(ptr, 1)?;
                        if let (Some(t), Some(v)) = (err, v_opt) {
                            self.lower_to_memory(t, v, mem, ptr + payload_off)?;
                        }
                    }
                }
                Ok(())
            }
            (CanonType::Flags(names), CanonVal::Flags(bits)) => {
                let n = names.len();
                if n > 64 {
                    return Err(CanonAbiError::TooManyFlags { count: n });
                }
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                let masked = *bits & mask;
                match CanonType::flags_byte_size(n) {
                    0 => Ok(()),
                    1 => mem.write_u8(ptr, masked as u8),
                    2 => mem.write_u16(ptr, masked as u16),
                    4 => mem.write_u32(ptr, masked as u32),
                    8 => {
                        mem.write_u32(ptr, masked as u32)?;
                        mem.write_u32(ptr + 4, (masked >> 32) as u32)
                    }
                    _ => Err(CanonAbiError::TooManyFlags { count: n }),
                }
            }
            (CanonType::Own(ty_id), CanonVal::Own(h)) => {
                let rep = self.resources.take_own(*h, *ty_id)?;
                mem.write_u32(ptr, rep)
            }
            (CanonType::Borrow(ty_id), CanonVal::Borrow(h)) => {
                let rep = self.resources.get_rep(*h, *ty_id)?;
                mem.write_u32(ptr, rep)
            }
            _ => Err(CanonAbiError::TypeMismatch {
                expected: format!("{ty:?}"),
                actual: val.kind_name().to_string(),
            }),
        }
    }

    /// Lifts a Component Model `CanonVal` from linear memory at `ptr`.
    pub fn lift_from_memory(
        &mut self,
        ty: &CanonType,
        mem: &LinearMemoryView,
        ptr: u32,
    ) -> Result<CanonVal, CanonAbiError> {
        self.lift_ops += 1;
        let align = ty.align_of();
        if align > 1 && !ptr.is_multiple_of(align) {
            return Err(CanonAbiError::UnalignedPointer { ptr, align });
        }
        match ty {
            CanonType::Bool => Ok(CanonVal::Bool(mem.read_u8(ptr)? != 0)),
            CanonType::S8 => Ok(CanonVal::S8(mem.read_u8(ptr)? as i8)),
            CanonType::U8 => Ok(CanonVal::U8(mem.read_u8(ptr)?)),
            CanonType::S16 => Ok(CanonVal::S16(mem.read_u16(ptr)? as i16)),
            CanonType::U16 => Ok(CanonVal::U16(mem.read_u16(ptr)?)),
            CanonType::S32 => Ok(CanonVal::S32(mem.read_u32(ptr)? as i32)),
            CanonType::U32 => Ok(CanonVal::U32(mem.read_u32(ptr)?)),
            CanonType::S64 => Ok(CanonVal::S64(mem.read_u64(ptr)? as i64)),
            CanonType::U64 => Ok(CanonVal::U64(mem.read_u64(ptr)?)),
            CanonType::F32 => Ok(CanonVal::F32(mem.read_f32(ptr)?)),
            CanonType::F64 => Ok(CanonVal::F64(mem.read_f64(ptr)?)),
            CanonType::Char => {
                let cp = mem.read_u32(ptr)?;
                let c = char::from_u32(cp).ok_or(CanonAbiError::InvalidChar { code_point: cp })?;
                Ok(CanonVal::Char(c))
            }
            CanonType::String => {
                let data_ptr = mem.read_u32(ptr)?;
                let len = mem.read_u32(ptr + 4)?;
                let s = mem.read_string(data_ptr, len, self.string_encoding)?;
                Ok(CanonVal::String(s))
            }
            CanonType::List(elem_ty) => {
                let data_ptr = mem.read_u32(ptr)?;
                let len = mem.read_u32(ptr + 4)?;
                let elem_size = elem_ty.size_of();
                let elem_align = elem_ty.align_of();
                if elem_align > 1 && !data_ptr.is_multiple_of(elem_align) {
                    return Err(CanonAbiError::UnalignedPointer {
                        ptr: data_ptr,
                        align: elem_align,
                    });
                }
                let total_bytes = (len as u64) * (elem_size as u64);
                if (data_ptr as u64) + total_bytes > mem.byte_len() as u64 {
                    return Err(CanonAbiError::MemoryOutOfBounds {
                        ptr: data_ptr as u64,
                        len: total_bytes,
                        memory_len: mem.byte_len() as u64,
                    });
                }
                let mut out = Vec::with_capacity(len as usize);
                for i in 0..len {
                    out.push(self.lift_from_memory(elem_ty, mem, data_ptr + i * elem_size)?);
                }
                Ok(CanonVal::List(out))
            }
            CanonType::Record(schema) => {
                let offsets = CanonType::record_field_offsets(schema);
                let mut out = Vec::with_capacity(schema.len());
                for ((name, f_ty), off) in schema.iter().zip(offsets) {
                    let val = self.lift_from_memory(f_ty, mem, ptr + off)?;
                    out.push((name.clone(), val));
                }
                Ok(CanonVal::Record(out))
            }
            CanonType::Tuple(schema) => {
                let offsets = CanonType::tuple_field_offsets(schema);
                let mut out = Vec::with_capacity(schema.len());
                for (f_ty, off) in schema.iter().zip(offsets) {
                    out.push(self.lift_from_memory(f_ty, mem, ptr + off)?);
                }
                Ok(CanonVal::Tuple(out))
            }
            CanonType::Variant(cases) => {
                let disc = self.read_discriminant(mem, ptr, cases.len())?;
                let (_, case_ty) = cases.get(disc as usize).ok_or(
                    CanonAbiError::InvalidDiscriminant {
                        discriminant: disc,
                        max_cases: cases.len(),
                    },
                )?;
                let payload = if let Some(ct) = case_ty {
                    let off = CanonType::variant_payload_offset(cases);
                    Some(Box::new(self.lift_from_memory(ct, mem, ptr + off)?))
                } else {
                    None
                };
                Ok(CanonVal::Variant {
                    case_index: disc,
                    payload,
                })
            }
            CanonType::Enum(cases) => {
                let disc = self.read_discriminant(mem, ptr, cases.len())?;
                if (disc as usize) >= cases.len() {
                    return Err(CanonAbiError::InvalidDiscriminant {
                        discriminant: disc,
                        max_cases: cases.len(),
                    });
                }
                Ok(CanonVal::Enum(disc))
            }
            CanonType::Option(inner) => match mem.read_u8(ptr)? {
                0 => Ok(CanonVal::Option(None)),
                1 => {
                    let off = align_to(1, inner.align_of());
                    let v = self.lift_from_memory(inner, mem, ptr + off)?;
                    Ok(CanonVal::Option(Some(Box::new(v))))
                }
                d => Err(CanonAbiError::InvalidDiscriminant {
                    discriminant: d as u32,
                    max_cases: 2,
                }),
            },
            CanonType::Result { ok, err } => {
                let max_a = ok
                    .as_ref()
                    .map_or(1, |t| t.align_of())
                    .max(err.as_ref().map_or(1, |t| t.align_of()))
                    .max(1);
                let off = align_to(1, max_a);
                match mem.read_u8(ptr)? {
                    0 => {
                        let v = if let Some(t) = ok {
                            Some(Box::new(self.lift_from_memory(t, mem, ptr + off)?))
                        } else {
                            None
                        };
                        Ok(CanonVal::Result(Ok(v)))
                    }
                    1 => {
                        let v = if let Some(t) = err {
                            Some(Box::new(self.lift_from_memory(t, mem, ptr + off)?))
                        } else {
                            None
                        };
                        Ok(CanonVal::Result(Err(v)))
                    }
                    d => Err(CanonAbiError::InvalidDiscriminant {
                        discriminant: d as u32,
                        max_cases: 2,
                    }),
                }
            }
            CanonType::Flags(names) => {
                let n = names.len();
                if n > 64 {
                    return Err(CanonAbiError::TooManyFlags { count: n });
                }
                let raw = match CanonType::flags_byte_size(n) {
                    0 => 0u64,
                    1 => mem.read_u8(ptr)? as u64,
                    2 => mem.read_u16(ptr)? as u64,
                    4 => mem.read_u32(ptr)? as u64,
                    8 => {
                        let lo = mem.read_u32(ptr)? as u64;
                        let hi = mem.read_u32(ptr + 4)? as u64;
                        lo | (hi << 32)
                    }
                    _ => return Err(CanonAbiError::TooManyFlags { count: n }),
                };
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                Ok(CanonVal::Flags(raw & mask))
            }
            CanonType::Own(ty_id) => {
                let rep = mem.read_u32(ptr)?;
                let handle = self.resources.new_own(*ty_id, rep);
                Ok(CanonVal::Own(handle))
            }
            CanonType::Borrow(ty_id) => {
                let rep = mem.read_u32(ptr)?;
                let handle = self.resources.new_borrow(*ty_id, rep);
                Ok(CanonVal::Borrow(handle))
            }
        }
    }

    /// Lowers a `CanonVal` to its flattened core WebAssembly values (`lower_flat`).
    pub fn lower_flat(
        &mut self,
        ty: &CanonType,
        val: &CanonVal,
        mem: &mut LinearMemoryView,
    ) -> Result<Vec<CoreVal>, CanonAbiError> {
        self.validate_val(ty, val)?;
        self.lower_flat_inner(ty, val, mem)
    }

    fn lower_flat_inner(
        &mut self,
        ty: &CanonType,
        val: &CanonVal,
        mem: &mut LinearMemoryView,
    ) -> Result<Vec<CoreVal>, CanonAbiError> {
        match (ty, val) {
            (CanonType::Bool, CanonVal::Bool(b)) => Ok(vec![CoreVal::I32(i32::from(*b))]),
            (CanonType::S8, CanonVal::S8(v)) => Ok(vec![CoreVal::I32(*v as i32)]),
            (CanonType::U8, CanonVal::U8(v)) => Ok(vec![CoreVal::I32(*v as i32)]),
            (CanonType::S16, CanonVal::S16(v)) => Ok(vec![CoreVal::I32(*v as i32)]),
            (CanonType::U16, CanonVal::U16(v)) => Ok(vec![CoreVal::I32(*v as i32)]),
            (CanonType::S32, CanonVal::S32(v)) => Ok(vec![CoreVal::I32(*v)]),
            (CanonType::U32, CanonVal::U32(v)) => Ok(vec![CoreVal::I32(*v as i32)]),
            (CanonType::S64, CanonVal::S64(v)) => Ok(vec![CoreVal::I64(*v)]),
            (CanonType::U64, CanonVal::U64(v)) => Ok(vec![CoreVal::I64(*v as i64)]),
            (CanonType::F32, CanonVal::F32(v)) => {
                Ok(vec![CoreVal::F32(if v.is_nan() { CANONICAL_NAN_F32 } else { *v })])
            }
            (CanonType::F64, CanonVal::F64(v)) => {
                Ok(vec![CoreVal::F64(if v.is_nan() { CANONICAL_NAN_F64 } else { *v })])
            }
            (CanonType::Char, CanonVal::Char(c)) => Ok(vec![CoreVal::I32(*c as i32)]),
            (CanonType::String, CanonVal::String(s)) => {
                let (p, len) = mem.alloc_and_write_string(s, self.string_encoding)?;
                Ok(vec![CoreVal::I32(p as i32), CoreVal::I32(len as i32)])
            }
            (CanonType::List(elem_ty), CanonVal::List(elems)) => {
                let elem_size = elem_ty.size_of();
                let elem_align = elem_ty.align_of();
                let total = elem_size * (elems.len() as u32);
                let data_ptr = mem.cabi_realloc(0, 0, elem_align, total)?;
                for (i, e) in elems.iter().enumerate() {
                    self.lower_to_memory(elem_ty, e, mem, data_ptr + (i as u32) * elem_size)?;
                }
                Ok(vec![
                    CoreVal::I32(data_ptr as i32),
                    CoreVal::I32(elems.len() as i32),
                ])
            }
            (CanonType::Record(schema), CanonVal::Record(fields)) => {
                let mut out = Vec::new();
                for ((_, f_ty), (_, f_val)) in schema.iter().zip(fields.iter()) {
                    out.extend(self.lower_flat_inner(f_ty, f_val, mem)?);
                }
                Ok(out)
            }
            (CanonType::Tuple(schema), CanonVal::Tuple(elems)) => {
                let mut out = Vec::new();
                for (f_ty, f_val) in schema.iter().zip(elems.iter()) {
                    out.extend(self.lower_flat_inner(f_ty, f_val, mem)?);
                }
                Ok(out)
            }
            (CanonType::Enum(_), CanonVal::Enum(d)) => Ok(vec![CoreVal::I32(*d as i32)]),
            (CanonType::Variant(cases), CanonVal::Variant { case_index, payload }) => {
                let flat_sig = ty.flat_types();
                let mut out = Vec::with_capacity(flat_sig.len());
                out.push(CoreVal::I32(*case_index as i32));
                if let (Some(ct), Some(cv)) = (&cases[*case_index as usize].1, payload) {
                    let case_flat = self.lower_flat_inner(ct, cv, mem)?;
                    for (i, cv_flat) in case_flat.into_iter().enumerate() {
                        out.push(cv_flat.coerce_to(flat_sig[1 + i]));
                    }
                }
                while out.len() < flat_sig.len() {
                    let pad = match flat_sig[out.len()] {
                        CoreValType::I32 => CoreVal::I32(0),
                        CoreValType::I64 => CoreVal::I64(0),
                        CoreValType::F32 => CoreVal::F32(0.0),
                        CoreValType::F64 => CoreVal::F64(0.0),
                    };
                    out.push(pad);
                }
                Ok(out)
            }
            (CanonType::Option(inner), CanonVal::Option(opt)) => {
                let flat_sig = ty.flat_types();
                let mut out = Vec::with_capacity(flat_sig.len());
                match opt {
                    None => {
                        out.push(CoreVal::I32(0));
                        for &ft in &flat_sig[1..] {
                            out.push(match ft {
                                CoreValType::I32 => CoreVal::I32(0),
                                CoreValType::I64 => CoreVal::I64(0),
                                CoreValType::F32 => CoreVal::F32(0.0),
                                CoreValType::F64 => CoreVal::F64(0.0),
                            });
                        }
                    }
                    Some(v) => {
                        out.push(CoreVal::I32(1));
                        out.extend(self.lower_flat_inner(inner, v, mem)?);
                    }
                }
                Ok(out)
            }
            (CanonType::Result { ok, err }, CanonVal::Result(res)) => {
                let flat_sig = ty.flat_types();
                let mut out = Vec::with_capacity(flat_sig.len());
                match res {
                    Ok(v_opt) => {
                        out.push(CoreVal::I32(0));
                        if let (Some(t), Some(v)) = (ok, v_opt) {
                            for (i, fv) in self.lower_flat_inner(t, v, mem)?.into_iter().enumerate()
                            {
                                out.push(fv.coerce_to(flat_sig[1 + i]));
                            }
                        }
                    }
                    Err(v_opt) => {
                        out.push(CoreVal::I32(1));
                        if let (Some(t), Some(v)) = (err, v_opt) {
                            for (i, fv) in self.lower_flat_inner(t, v, mem)?.into_iter().enumerate()
                            {
                                out.push(fv.coerce_to(flat_sig[1 + i]));
                            }
                        }
                    }
                }
                while out.len() < flat_sig.len() {
                    out.push(match flat_sig[out.len()] {
                        CoreValType::I32 => CoreVal::I32(0),
                        CoreValType::I64 => CoreVal::I64(0),
                        CoreValType::F32 => CoreVal::F32(0.0),
                        CoreValType::F64 => CoreVal::F64(0.0),
                    });
                }
                Ok(out)
            }
            (CanonType::Flags(names), CanonVal::Flags(bits)) => {
                let n = names.len();
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                let masked = *bits & mask;
                if n == 0 {
                    Ok(Vec::new())
                } else if n <= 32 {
                    Ok(vec![CoreVal::I32(masked as i32)])
                } else {
                    Ok(vec![
                        CoreVal::I32(masked as i32),
                        CoreVal::I32((masked >> 32) as i32),
                    ])
                }
            }
            (CanonType::Own(ty_id), CanonVal::Own(h)) => {
                let rep = self.resources.take_own(*h, *ty_id)?;
                Ok(vec![CoreVal::I32(rep as i32)])
            }
            (CanonType::Borrow(ty_id), CanonVal::Borrow(h)) => {
                let rep = self.resources.get_rep(*h, *ty_id)?;
                Ok(vec![CoreVal::I32(rep as i32)])
            }
            _ => Err(CanonAbiError::TypeMismatch {
                expected: format!("{ty:?}"),
                actual: val.kind_name().to_string(),
            }),
        }
    }

    /// Lifts a `CanonVal` from its flattened core WebAssembly values (`lift_flat`).
    pub fn lift_flat(
        &mut self,
        ty: &CanonType,
        flat: &[CoreVal],
        mem: &LinearMemoryView,
    ) -> Result<CanonVal, CanonAbiError> {
        let expected = ty.flat_types().len();
        if flat.len() != expected {
            return Err(CanonAbiError::FlatArityMismatch {
                expected,
                actual: flat.len(),
            });
        }
        let mut cursor = 0usize;
        self.lift_flat_cursor(ty, flat, &mut cursor, mem)
    }

    fn lift_flat_cursor(
        &mut self,
        ty: &CanonType,
        flat: &[CoreVal],
        cursor: &mut usize,
        mem: &LinearMemoryView,
    ) -> Result<CanonVal, CanonAbiError> {
        let take = |c: &mut usize, exp: CoreValType| -> Result<CoreVal, CanonAbiError> {
            let v = *flat.get(*c).ok_or(CanonAbiError::FlatArityMismatch {
                expected: *c + 1,
                actual: flat.len(),
            })?;
            *c += 1;
            v.uncoerce_to(exp)
        };
        let take_i32 = |c: &mut usize| -> Result<i32, CanonAbiError> {
            match take(c, CoreValType::I32)? {
                CoreVal::I32(v) => Ok(v),
                other => Err(CanonAbiError::FlatTypeMismatch {
                    expected: CoreValType::I32,
                    actual: other.val_type(),
                }),
            }
        };
        let take_i64 = |c: &mut usize| -> Result<i64, CanonAbiError> {
            match take(c, CoreValType::I64)? {
                CoreVal::I64(v) => Ok(v),
                other => Err(CanonAbiError::FlatTypeMismatch {
                    expected: CoreValType::I64,
                    actual: other.val_type(),
                }),
            }
        };

        match ty {
            CanonType::Bool => Ok(CanonVal::Bool(take_i32(cursor)? != 0)),
            CanonType::S8 => Ok(CanonVal::S8(take_i32(cursor)? as i8)),
            CanonType::U8 => Ok(CanonVal::U8(take_i32(cursor)? as u8)),
            CanonType::S16 => Ok(CanonVal::S16(take_i32(cursor)? as i16)),
            CanonType::U16 => Ok(CanonVal::U16(take_i32(cursor)? as u16)),
            CanonType::S32 => Ok(CanonVal::S32(take_i32(cursor)?)),
            CanonType::U32 => Ok(CanonVal::U32(take_i32(cursor)? as u32)),
            CanonType::S64 => Ok(CanonVal::S64(take_i64(cursor)?)),
            CanonType::U64 => Ok(CanonVal::U64(take_i64(cursor)? as u64)),
            CanonType::F32 => match take(cursor, CoreValType::F32)? {
                CoreVal::F32(f) => Ok(CanonVal::F32(if f.is_nan() { CANONICAL_NAN_F32 } else { f })),
                other => Err(CanonAbiError::FlatTypeMismatch {
                    expected: CoreValType::F32,
                    actual: other.val_type(),
                }),
            },
            CanonType::F64 => match take(cursor, CoreValType::F64)? {
                CoreVal::F64(f) => Ok(CanonVal::F64(if f.is_nan() { CANONICAL_NAN_F64 } else { f })),
                other => Err(CanonAbiError::FlatTypeMismatch {
                    expected: CoreValType::F64,
                    actual: other.val_type(),
                }),
            },
            CanonType::Char => {
                let cp = take_i32(cursor)? as u32;
                let c = char::from_u32(cp).ok_or(CanonAbiError::InvalidChar { code_point: cp })?;
                Ok(CanonVal::Char(c))
            }
            CanonType::String => {
                let p = take_i32(cursor)? as u32;
                let len = take_i32(cursor)? as u32;
                Ok(CanonVal::String(mem.read_string(
                    p,
                    len,
                    self.string_encoding,
                )?))
            }
            CanonType::List(elem_ty) => {
                let data_ptr = take_i32(cursor)? as u32;
                let len = take_i32(cursor)? as u32;
                let elem_size = elem_ty.size_of();
                let mut out = Vec::with_capacity(len as usize);
                for i in 0..len {
                    out.push(self.lift_from_memory(elem_ty, mem, data_ptr + i * elem_size)?);
                }
                Ok(CanonVal::List(out))
            }
            CanonType::Record(schema) => {
                let mut out = Vec::with_capacity(schema.len());
                for (name, f_ty) in schema {
                    let v = self.lift_flat_cursor(f_ty, flat, cursor, mem)?;
                    out.push((name.clone(), v));
                }
                Ok(CanonVal::Record(out))
            }
            CanonType::Tuple(schema) => {
                let mut out = Vec::with_capacity(schema.len());
                for f_ty in schema {
                    out.push(self.lift_flat_cursor(f_ty, flat, cursor, mem)?);
                }
                Ok(CanonVal::Tuple(out))
            }
            CanonType::Enum(cases) => {
                let d = take_i32(cursor)? as u32;
                if (d as usize) >= cases.len() {
                    return Err(CanonAbiError::InvalidDiscriminant {
                        discriminant: d,
                        max_cases: cases.len(),
                    });
                }
                Ok(CanonVal::Enum(d))
            }
            CanonType::Variant(cases) => {
                let total_flat = ty.flat_types().len();
                let start = *cursor;
                let disc = take_i32(cursor)? as u32;
                let (_, case_ty) = cases.get(disc as usize).ok_or(
                    CanonAbiError::InvalidDiscriminant {
                        discriminant: disc,
                        max_cases: cases.len(),
                    },
                )?;
                let payload = if let Some(ct) = case_ty {
                    Some(Box::new(self.lift_flat_cursor(ct, flat, cursor, mem)?))
                } else {
                    None
                };
                *cursor = start + total_flat;
                Ok(CanonVal::Variant {
                    case_index: disc,
                    payload,
                })
            }
            CanonType::Option(inner) => {
                let total_flat = ty.flat_types().len();
                let start = *cursor;
                let disc = take_i32(cursor)? as u32;
                let res = match disc {
                    0 => CanonVal::Option(None),
                    1 => CanonVal::Option(Some(Box::new(
                        self.lift_flat_cursor(inner, flat, cursor, mem)?,
                    ))),
                    d => {
                        return Err(CanonAbiError::InvalidDiscriminant {
                            discriminant: d,
                            max_cases: 2,
                        });
                    }
                };
                *cursor = start + total_flat;
                Ok(res)
            }
            CanonType::Result { ok, err } => {
                let total_flat = ty.flat_types().len();
                let start = *cursor;
                let disc = take_i32(cursor)? as u32;
                let res = match disc {
                    0 => {
                        let v = if let Some(t) = ok {
                            Some(Box::new(self.lift_flat_cursor(t, flat, cursor, mem)?))
                        } else {
                            None
                        };
                        CanonVal::Result(Ok(v))
                    }
                    1 => {
                        let v = if let Some(t) = err {
                            Some(Box::new(self.lift_flat_cursor(t, flat, cursor, mem)?))
                        } else {
                            None
                        };
                        CanonVal::Result(Err(v))
                    }
                    d => {
                        return Err(CanonAbiError::InvalidDiscriminant {
                            discriminant: d,
                            max_cases: 2,
                        });
                    }
                };
                *cursor = start + total_flat;
                Ok(res)
            }
            CanonType::Flags(names) => {
                let n = names.len();
                let raw = if n == 0 {
                    0u64
                } else if n <= 32 {
                    (take_i32(cursor)? as u32) as u64
                } else {
                    let lo = (take_i32(cursor)? as u32) as u64;
                    let hi = (take_i32(cursor)? as u32) as u64;
                    lo | (hi << 32)
                };
                let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
                Ok(CanonVal::Flags(raw & mask))
            }
            CanonType::Own(ty_id) => {
                let rep = take_i32(cursor)? as u32;
                Ok(CanonVal::Own(self.resources.new_own(*ty_id, rep)))
            }
            CanonType::Borrow(ty_id) => {
                let rep = take_i32(cursor)? as u32;
                Ok(CanonVal::Borrow(self.resources.new_borrow(*ty_id, rep)))
            }
        }
    }

    fn write_discriminant(
        &self,
        mem: &mut LinearMemoryView,
        ptr: u32,
        disc: u32,
        num_cases: usize,
    ) -> Result<(), CanonAbiError> {
        match CanonType::discriminant_size(num_cases) {
            1 => mem.write_u8(ptr, disc as u8),
            2 => mem.write_u16(ptr, disc as u16),
            _ => mem.write_u32(ptr, disc),
        }
    }

    fn read_discriminant(
        &self,
        mem: &LinearMemoryView,
        ptr: u32,
        num_cases: usize,
    ) -> Result<u32, CanonAbiError> {
        match CanonType::discriminant_size(num_cases) {
            1 => Ok(mem.read_u8(ptr)? as u32),
            2 => Ok(mem.read_u16(ptr)? as u32),
            _ => mem.read_u32(ptr),
        }
    }
}
