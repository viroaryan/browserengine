//! Sovereign Multi-Process Tab Isolation IPC Wire Protocol (`NIPC` v1).
//!
//! This module implements a deterministic, zero-`unsafe`, CRC-32 framed binary
//! wire protocol for communication between the privileged Browser process and
//! sandboxed Renderer processes, together with a double-buffered
//! [`TileRingBuffer`] for zero-copy-style tile handoff and a cross-thread
//! duplex [`IpcChannel`] transport that exercises the real wire encoding on
//! every message.
//!
//! # Wire Frame Format (`NIPC` v1)
//!
//! Every frame on the wire has a fixed 24-byte big-endian header followed by a
//! variable-length payload:
//!
//! | Offset | Size | Field        | Description                                  |
//! |--------|------|--------------|----------------------------------------------|
//! | 0      | 4    | `magic`      | ASCII `b"NIPC"`                              |
//! | 4      | 2    | `version`    | Protocol version (`1`)                       |
//! | 6      | 2    | `flags`      | [`FrameFlags`] bitmask                       |
//! | 8      | 4    | `msg_type`   | Message discriminant tag                     |
//! | 12     | 4    | `payload_len`| Payload length in bytes (<= `MAX_PAYLOAD`)   |
//! | 16     | 4    | `sequence_id`| Monotonic per-direction sequence number      |
//! | 20     | 4    | `crc32`      | IEEE 802.3 CRC-32 over header[0..20]+payload |
//! | 24     | N    | `payload`    | Binary-encoded message body                  |

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ============================================================================
// Wire Protocol Constants
// ============================================================================

/// 4-byte ASCII magic prefix for all Nirvana IPC frames.
pub const NIPC_MAGIC: [u8; 4] = *b"NIPC";

/// Current wire protocol version.
pub const NIPC_VERSION: u16 = 1;

/// Fixed frame header size in bytes.
pub const FRAME_HEADER_LEN: usize = 24;

/// Maximum permitted payload size per single IPC frame (16 MiB).
pub const MAX_FRAME_PAYLOAD_LEN: usize = 16 * 1024 * 1024;

/// Maximum number of elements allowed in any decoded vector to prevent
/// allocation bombs from corrupted or hostile frames.
pub const MAX_DECODED_COLLECTION_LEN: usize = 65_536;

/// Maximum single string length accepted during decoding (4 MiB).
pub const MAX_DECODED_STRING_LEN: usize = 4 * 1024 * 1024;

// Message type tags: 0x0001_xxxx = Browser -> Renderer, 0x0002_xxxx = Renderer -> Browser.
const TAG_B2R_NAVIGATE: u32 = 0x0001_0001;
const TAG_B2R_RESIZE_VIEWPORT: u32 = 0x0001_0002;
const TAG_B2R_INPUT_EVENT: u32 = 0x0001_0003;
const TAG_B2R_EVALUATE_JS: u32 = 0x0001_0004;
const TAG_B2R_SET_DARK_MODE: u32 = 0x0001_0005;
const TAG_B2R_FIND_IN_PAGE: u32 = 0x0001_0006;
const TAG_B2R_CLEAR_FIND: u32 = 0x0001_0007;
const TAG_B2R_PRINT_PDF: u32 = 0x0001_0008;
const TAG_B2R_PING: u32 = 0x0001_0009;
const TAG_B2R_HISTORY_TRAVERSE: u32 = 0x0001_000A;
const TAG_B2R_STOP_LOADING: u32 = 0x0001_000B;
const TAG_B2R_SHUTDOWN: u32 = 0x0001_000C;

const TAG_R2B_FRAME_READY: u32 = 0x0002_0001;
const TAG_R2B_TITLE_CHANGED: u32 = 0x0002_0002;
const TAG_R2B_LOAD_PROGRESS: u32 = 0x0002_0003;
const TAG_R2B_NAVIGATION_COMMITTED: u32 = 0x0002_0004;
const TAG_R2B_CONSOLE_LOG: u32 = 0x0002_0005;
const TAG_R2B_JS_RESULT: u32 = 0x0002_0006;
const TAG_R2B_DOWNLOAD_REQUESTED: u32 = 0x0002_0007;
const TAG_R2B_FIND_RESULTS: u32 = 0x0002_0008;
const TAG_R2B_PDF_READY: u32 = 0x0002_0009;
const TAG_R2B_PONG: u32 = 0x0002_000A;
const TAG_R2B_CRASH_DUMP: u32 = 0x0002_000B;

// ============================================================================
// IEEE 802.3 CRC-32 Implementation
// ============================================================================

/// Precomputed IEEE 802.3 CRC-32 lookup table (reflected polynomial `0xEDB8_8320`).
const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Incremental IEEE 802.3 CRC-32 hasher.
#[derive(Debug, Clone, Copy)]
pub struct Crc32Hasher {
    state: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    /// Creates a new CRC-32 hasher initialized to `0xFFFF_FFFF`.
    #[inline]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    /// Feeds a byte slice into the running checksum.
    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.state = crc;
    }

    /// Returns the finalized IEEE 802.3 CRC-32 digest.
    #[inline]
    pub const fn finalize(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

/// Computes the IEEE 802.3 CRC-32 checksum of `data`.
#[inline]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut hasher = Crc32Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

// ============================================================================
// Strongly-Typed Identifiers & Flags
// ============================================================================

/// Unique identifier for a browser tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TabId(pub u64);

impl fmt::Display for TabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tab({})", self.0)
    }
}

/// Unique identifier for a sandboxed renderer process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ProcessId(pub u64);

impl fmt::Display for ProcessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pid({})", self.0)
    }
}

/// Monotonic compositor frame identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FrameId(pub u64);

/// Correlation identifier for request/response commands (e.g. JS eval, Find, PrintPdf).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct RequestId(pub u64);

/// Frame header flag bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameFlags(pub u16);

impl FrameFlags {
    pub const NONE: Self = Self(0);
    pub const HIGH_PRIORITY: Self = Self(1 << 0);
    pub const REQUIRES_ACK: Self = Self(1 << 1);
    pub const END_OF_STREAM: Self = Self(1 << 2);
    pub const FRAGMENTED: Self = Self(1 << 3);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }
}

/// Keyboard modifier flags for input events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers(pub u16);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const SHIFT: Self = Self(1 << 0);
    pub const CTRL: Self = Self(1 << 1);
    pub const ALT: Self = Self(1 << 2);
    pub const META: Self = Self(1 << 3);
    pub const CAPS_LOCK: Self = Self(1 << 4);
    pub const NUM_LOCK: Self = Self(1 << 5);

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

// ============================================================================
// Errors
// ============================================================================

/// Errors produced by IPC wire framing, decoding, channels, or tile ring buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    BadMagic([u8; 4]),
    UnsupportedVersion(u16),
    ChecksumMismatch { expected: u32, actual: u32 },
    PayloadTooLarge { length: usize, limit: usize },
    TruncatedFrame { expected: usize, actual: usize },
    UnexpectedTrailingBytes(usize),
    InvalidMessageTag(u32),
    InvalidEnumVariant { kind: &'static str, value: u8 },
    InvalidUtf8,
    CollectionTooLarge { count: usize, limit: usize },
    WrongDirection { expected: &'static str, actual_tag: u32 },
    ChannelClosed,
    WouldBlock,
    TimedOut,
    ChannelFull { capacity: usize },
    TileOutOfBounds { tile_id: u32, max_tiles: usize },
    InvalidTileDimensions { width: u32, height: u32, stride: u32 },
    BufferSizeMismatch { expected: usize, actual: usize },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(m) => write!(f, "invalid NIPC magic header: {:02X?}", m),
            Self::UnsupportedVersion(v) => write!(f, "unsupported NIPC version: {}", v),
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "CRC-32 mismatch: expected 0x{:08X}, computed 0x{:08X}",
                    expected, actual
                )
            }
            Self::PayloadTooLarge { length, limit } => {
                write!(f, "payload length {} exceeds limit {}", length, limit)
            }
            Self::TruncatedFrame { expected, actual } => {
                write!(f, "truncated frame: needed {} bytes, have {}", expected, actual)
            }
            Self::UnexpectedTrailingBytes(n) => {
                write!(f, "unexpected {} trailing bytes in frame payload", n)
            }
            Self::InvalidMessageTag(t) => write!(f, "unknown IPC message tag 0x{:08X}", t),
            Self::InvalidEnumVariant { kind, value } => {
                write!(f, "invalid {} enum discriminant: {}", kind, value)
            }
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string in IPC payload"),
            Self::CollectionTooLarge { count, limit } => {
                write!(f, "decoded collection count {} exceeds limit {}", count, limit)
            }
            Self::WrongDirection { expected, actual_tag } => {
                write!(
                    f,
                    "wrong IPC direction: expected {}, got tag 0x{:08X}",
                    expected, actual_tag
                )
            }
            Self::ChannelClosed => write!(f, "IPC channel is closed"),
            Self::WouldBlock => write!(f, "IPC channel operation would block"),
            Self::TimedOut => write!(f, "IPC channel receive timed out"),
            Self::ChannelFull { capacity } => {
                write!(f, "IPC channel queue is full (capacity {})", capacity)
            }
            Self::TileOutOfBounds { tile_id, max_tiles } => {
                write!(f, "tile id {} out of bounds (max {})", tile_id, max_tiles)
            }
            Self::InvalidTileDimensions { width, height, stride } => {
                write!(
                    f,
                    "invalid tile dimensions {}x{} (stride {})",
                    width, height, stride
                )
            }
            Self::BufferSizeMismatch { expected, actual } => {
                write!(
                    f,
                    "tile pixel buffer size mismatch: expected {}, got {}",
                    expected, actual
                )
            }
        }
    }
}

impl std::error::Error for ProtocolError {}

// ============================================================================
// Binary Encoder & Decoder Primitives
// ============================================================================

/// Safe big-endian binary encoder with pre-allocated growth.
#[derive(Debug, Default)]
pub struct BinaryEncoder {
    buf: Vec<u8>,
}

impl BinaryEncoder {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_bits().to_be_bytes());
    }

    pub fn write_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        self.write_u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(v) => {
                self.write_bool(true);
                self.write_str(v);
            }
            None => self.write_bool(false),
        }
    }

    pub fn write_opt_u64(&mut self, v: Option<u64>) {
        match v {
            Some(n) => {
                self.write_bool(true);
                self.write_u64(n);
            }
            None => self.write_bool(false),
        }
    }
}

/// Bounds-checked big-endian binary decoder.
pub struct BinaryDecoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinaryDecoder<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], ProtocolError> {
        let end = self.pos.checked_add(n).ok_or(ProtocolError::TruncatedFrame {
            expected: usize::MAX,
            actual: self.data.len(),
        })?;
        if end > self.data.len() {
            return Err(ProtocolError::TruncatedFrame {
                expected: end,
                actual: self.data.len(),
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn read_u8(&mut self) -> Result<u8, ProtocolError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_bool(&mut self) -> Result<bool, ProtocolError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(ProtocolError::InvalidEnumVariant {
                kind: "bool",
                value: v,
            }),
        }
    }

    pub fn read_u16(&mut self) -> Result<u16, ProtocolError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn read_u32(&mut self) -> Result<u32, ProtocolError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_i32(&mut self) -> Result<i32, ProtocolError> {
        let b = self.take(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64(&mut self) -> Result<u64, ProtocolError> {
        let b = self.take(8)?;
        Ok(u64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    pub fn read_f32(&mut self) -> Result<f32, ProtocolError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub fn read_str(&mut self) -> Result<String, ProtocolError> {
        let len = self.read_u32()? as usize;
        if len > MAX_DECODED_STRING_LEN {
            return Err(ProtocolError::PayloadTooLarge {
                length: len,
                limit: MAX_DECODED_STRING_LEN,
            });
        }
        let bytes = self.take(len)?;
        let s = std::str::from_utf8(bytes).map_err(|_| ProtocolError::InvalidUtf8)?;
        Ok(s.to_string())
    }

    pub fn read_opt_str(&mut self) -> Result<Option<String>, ProtocolError> {
        if self.read_bool()? {
            Ok(Some(self.read_str()?))
        } else {
            Ok(None)
        }
    }

    pub fn read_opt_u64(&mut self) -> Result<Option<u64>, ProtocolError> {
        if self.read_bool()? {
            Ok(Some(self.read_u64()?))
        } else {
            Ok(None)
        }
    }

    pub fn read_count(&mut self) -> Result<usize, ProtocolError> {
        let count = self.read_u32()? as usize;
        if count > MAX_DECODED_COLLECTION_LEN {
            return Err(ProtocolError::CollectionTooLarge {
                count,
                limit: MAX_DECODED_COLLECTION_LEN,
            });
        }
        Ok(count)
    }

    pub fn finish(self) -> Result<(), ProtocolError> {
        let rem = self.remaining();
        if rem != 0 {
            Err(ProtocolError::UnexpectedTrailingBytes(rem))
        } else {
            Ok(())
        }
    }
}

// ============================================================================
// Domain Structures for IPC Payloads
// ============================================================================

/// Viewport geometry and DPR metrics sent from browser to renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportMetrics {
    pub width: u32,
    pub height: u32,
    pub device_scale_factor: f32,
    /// Top, right, bottom, left safe-area insets in CSS pixels.
    pub safe_area_insets: [f32; 4],
    pub zoom_level: f32,
}

impl Default for ViewportMetrics {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            device_scale_factor: 1.0,
            safe_area_insets: [0.0; 4],
            zoom_level: 1.0,
        }
    }
}

impl ViewportMetrics {
    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_u32(self.width);
        enc.write_u32(self.height);
        enc.write_f32(self.device_scale_factor);
        for inset in self.safe_area_insets {
            enc.write_f32(inset);
        }
        enc.write_f32(self.zoom_level);
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        let width = dec.read_u32()?;
        let height = dec.read_u32()?;
        let device_scale_factor = dec.read_f32()?;
        let safe_area_insets = [
            dec.read_f32()?,
            dec.read_f32()?,
            dec.read_f32()?,
            dec.read_f32()?,
        ];
        let zoom_level = dec.read_f32()?;
        Ok(Self {
            width,
            height,
            device_scale_factor,
            safe_area_insets,
            zoom_level,
        })
    }
}

/// Pointer/mouse button kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 0,
    Middle = 1,
    Right = 2,
    Back = 3,
    Forward = 4,
}

impl MouseButton {
    fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            0 => Ok(Self::Left),
            1 => Ok(Self::Middle),
            2 => Ok(Self::Right),
            3 => Ok(Self::Back),
            4 => Ok(Self::Forward),
            _ => Err(ProtocolError::InvalidEnumVariant {
                kind: "MouseButton",
                value: v,
            }),
        }
    }
}

/// User input event forwarded from the browser UI thread to a renderer process.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Tap {
        x: f32,
        y: f32,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    },
    PointerMove {
        x: f32,
        y: f32,
        buttons_mask: u8,
        modifiers: Modifiers,
    },
    PointerUp {
        x: f32,
        y: f32,
        button: MouseButton,
        modifiers: Modifiers,
    },
    Scroll {
        x: f32,
        y: f32,
        delta_x: f32,
        delta_y: f32,
        is_smooth: bool,
        modifiers: Modifiers,
    },
    KeyDown {
        key_code: u32,
        key_name: String,
        repeat: bool,
        modifiers: Modifiers,
    },
    KeyUp {
        key_code: u32,
        key_name: String,
        modifiers: Modifiers,
    },
    TextInput {
        text: String,
        is_composing: bool,
    },
    PinchZoom {
        center_x: f32,
        center_y: f32,
        scale_delta: f32,
    },
}

impl InputEvent {
    fn encode(&self, enc: &mut BinaryEncoder) {
        match self {
            Self::Tap {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                enc.write_u8(0);
                enc.write_f32(*x);
                enc.write_f32(*y);
                enc.write_u8(*button as u8);
                enc.write_u8(*click_count);
                enc.write_u16(modifiers.0);
            }
            Self::PointerMove {
                x,
                y,
                buttons_mask,
                modifiers,
            } => {
                enc.write_u8(1);
                enc.write_f32(*x);
                enc.write_f32(*y);
                enc.write_u8(*buttons_mask);
                enc.write_u16(modifiers.0);
            }
            Self::PointerUp {
                x,
                y,
                button,
                modifiers,
            } => {
                enc.write_u8(2);
                enc.write_f32(*x);
                enc.write_f32(*y);
                enc.write_u8(*button as u8);
                enc.write_u16(modifiers.0);
            }
            Self::Scroll {
                x,
                y,
                delta_x,
                delta_y,
                is_smooth,
                modifiers,
            } => {
                enc.write_u8(3);
                enc.write_f32(*x);
                enc.write_f32(*y);
                enc.write_f32(*delta_x);
                enc.write_f32(*delta_y);
                enc.write_bool(*is_smooth);
                enc.write_u16(modifiers.0);
            }
            Self::KeyDown {
                key_code,
                key_name,
                repeat,
                modifiers,
            } => {
                enc.write_u8(4);
                enc.write_u32(*key_code);
                enc.write_str(key_name);
                enc.write_bool(*repeat);
                enc.write_u16(modifiers.0);
            }
            Self::KeyUp {
                key_code,
                key_name,
                modifiers,
            } => {
                enc.write_u8(5);
                enc.write_u32(*key_code);
                enc.write_str(key_name);
                enc.write_u16(modifiers.0);
            }
            Self::TextInput { text, is_composing } => {
                enc.write_u8(6);
                enc.write_str(text);
                enc.write_bool(*is_composing);
            }
            Self::PinchZoom {
                center_x,
                center_y,
                scale_delta,
            } => {
                enc.write_u8(7);
                enc.write_f32(*center_x);
                enc.write_f32(*center_y);
                enc.write_f32(*scale_delta);
            }
        }
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        match dec.read_u8()? {
            0 => Ok(Self::Tap {
                x: dec.read_f32()?,
                y: dec.read_f32()?,
                button: MouseButton::from_u8(dec.read_u8()?)?,
                click_count: dec.read_u8()?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            1 => Ok(Self::PointerMove {
                x: dec.read_f32()?,
                y: dec.read_f32()?,
                buttons_mask: dec.read_u8()?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            2 => Ok(Self::PointerUp {
                x: dec.read_f32()?,
                y: dec.read_f32()?,
                button: MouseButton::from_u8(dec.read_u8()?)?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            3 => Ok(Self::Scroll {
                x: dec.read_f32()?,
                y: dec.read_f32()?,
                delta_x: dec.read_f32()?,
                delta_y: dec.read_f32()?,
                is_smooth: dec.read_bool()?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            4 => Ok(Self::KeyDown {
                key_code: dec.read_u32()?,
                key_name: dec.read_str()?,
                repeat: dec.read_bool()?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            5 => Ok(Self::KeyUp {
                key_code: dec.read_u32()?,
                key_name: dec.read_str()?,
                modifiers: Modifiers(dec.read_u16()?),
            }),
            6 => Ok(Self::TextInput {
                text: dec.read_str()?,
                is_composing: dec.read_bool()?,
            }),
            7 => Ok(Self::PinchZoom {
                center_x: dec.read_f32()?,
                center_y: dec.read_f32()?,
                scale_delta: dec.read_f32()?,
            }),
            v => Err(ProtocolError::InvalidEnumVariant {
                kind: "InputEvent",
                value: v,
            }),
        }
    }
}

/// Preferred color scheme for forced/CSS dark mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ColorScheme {
    Light = 0,
    Dark = 1,
    HighContrast = 2,
    System = 3,
}

impl ColorScheme {
    fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            0 => Ok(Self::Light),
            1 => Ok(Self::Dark),
            2 => Ok(Self::HighContrast),
            3 => Ok(Self::System),
            _ => Err(ProtocolError::InvalidEnumVariant {
                kind: "ColorScheme",
                value: v,
            }),
        }
    }
}

/// Wire options for Find-in-Page IPC requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub wildcard: bool,
    pub wrap_around: bool,
    pub forward: bool,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            wildcard: false,
            wrap_around: true,
            forward: true,
        }
    }
}

impl FindOptions {
    fn encode(&self, enc: &mut BinaryEncoder) {
        let mut bits = 0u8;
        if self.case_sensitive {
            bits |= 1 << 0;
        }
        if self.whole_word {
            bits |= 1 << 1;
        }
        if self.wildcard {
            bits |= 1 << 2;
        }
        if self.wrap_around {
            bits |= 1 << 3;
        }
        if self.forward {
            bits |= 1 << 4;
        }
        enc.write_u8(bits);
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        let bits = dec.read_u8()?;
        Ok(Self {
            case_sensitive: (bits & (1 << 0)) != 0,
            whole_word: (bits & (1 << 1)) != 0,
            wildcard: (bits & (1 << 2)) != 0,
            wrap_around: (bits & (1 << 3)) != 0,
            forward: (bits & (1 << 4)) != 0,
        })
    }
}

/// PDF print layout options.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintPdfOptions {
    pub page_width_mm: f32,
    pub page_height_mm: f32,
    /// Top, right, bottom, left margins in millimeters.
    pub margins_mm: [f32; 4],
    pub landscape: bool,
    pub print_background: bool,
    pub scale: f32,
    pub page_ranges: Option<String>,
}

impl Default for PrintPdfOptions {
    fn default() -> Self {
        Self {
            page_width_mm: 210.0,
            page_height_mm: 297.0,
            margins_mm: [10.0; 4],
            landscape: false,
            print_background: true,
            scale: 1.0,
            page_ranges: None,
        }
    }
}

impl PrintPdfOptions {
    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_f32(self.page_width_mm);
        enc.write_f32(self.page_height_mm);
        for m in self.margins_mm {
            enc.write_f32(m);
        }
        enc.write_bool(self.landscape);
        enc.write_bool(self.print_background);
        enc.write_f32(self.scale);
        enc.write_opt_str(self.page_ranges.as_deref());
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        let page_width_mm = dec.read_f32()?;
        let page_height_mm = dec.read_f32()?;
        let margins_mm = [
            dec.read_f32()?,
            dec.read_f32()?,
            dec.read_f32()?,
            dec.read_f32()?,
        ];
        let landscape = dec.read_bool()?;
        let print_background = dec.read_bool()?;
        let scale = dec.read_f32()?;
        let page_ranges = dec.read_opt_str()?;
        Ok(Self {
            page_width_mm,
            page_height_mm,
            margins_mm,
            landscape,
            print_background,
            scale,
            page_ranges,
        })
    }
}

/// Axis-aligned dirty rectangle in physical framebuffer pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl DirtyRect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    #[inline]
    pub const fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    #[inline]
    pub const fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    #[inline]
    pub const fn area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Computes the bounding union of two rectangles.
    pub fn union(&self, other: &Self) -> Self {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    /// Computes the intersection of two rectangles, or an empty rect if disjoint.
    pub fn intersect(&self, other: &Self) -> Self {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Self::default()
        } else {
            Self::new(x0, y0, x1 - x0, y1 - y0)
        }
    }

    /// Clips this rectangle to a surface of `(max_width, max_height)`.
    pub fn clip(&self, max_width: u32, max_height: u32) -> Self {
        self.intersect(&Self::new(0, 0, max_width, max_height))
    }

    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_u32(self.x);
        enc.write_u32(self.y);
        enc.write_u32(self.width);
        enc.write_u32(self.height);
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        Ok(Self {
            x: dec.read_u32()?,
            y: dec.read_u32()?,
            width: dec.read_u32()?,
            height: dec.read_u32()?,
        })
    }
}

/// Pixel storage format for shared-memory compositor tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelFormat {
    Rgba8888 = 0,
    Bgra8888 = 1,
    Rgb565 = 2,
}

impl PixelFormat {
    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Rgba8888 | Self::Bgra8888 => 4,
            Self::Rgb565 => 2,
        }
    }

    fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            0 => Ok(Self::Rgba8888),
            1 => Ok(Self::Bgra8888),
            2 => Ok(Self::Rgb565),
            _ => Err(ProtocolError::InvalidEnumVariant {
                kind: "PixelFormat",
                value: v,
            }),
        }
    }
}

/// Descriptor referencing a rasterized tile stored inside a [`TileRingBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileDescriptor {
    pub tile_id: u32,
    pub slot_index: u16,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub byte_offset: u32,
    pub byte_len: u32,
    pub generation: u64,
}

impl TileDescriptor {
    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_u32(self.tile_id);
        enc.write_u16(self.slot_index);
        enc.write_u32(self.x);
        enc.write_u32(self.y);
        enc.write_u32(self.width);
        enc.write_u32(self.height);
        enc.write_u32(self.stride);
        enc.write_u8(self.format as u8);
        enc.write_u32(self.byte_offset);
        enc.write_u32(self.byte_len);
        enc.write_u64(self.generation);
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        Ok(Self {
            tile_id: dec.read_u32()?,
            slot_index: dec.read_u16()?,
            x: dec.read_u32()?,
            y: dec.read_u32()?,
            width: dec.read_u32()?,
            height: dec.read_u32()?,
            stride: dec.read_u32()?,
            format: PixelFormat::from_u8(dec.read_u8()?)?,
            byte_offset: dec.read_u32()?,
            byte_len: dec.read_u32()?,
            generation: dec.read_u64()?,
        })
    }
}

/// Console log severity reported by a renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ConsoleLevel {
    Debug = 0,
    Log = 1,
    Info = 2,
    Warn = 3,
    Error = 4,
}

impl ConsoleLevel {
    fn from_u8(v: u8) -> Result<Self, ProtocolError> {
        match v {
            0 => Ok(Self::Debug),
            1 => Ok(Self::Log),
            2 => Ok(Self::Info),
            3 => Ok(Self::Warn),
            4 => Ok(Self::Error),
            _ => Err(ProtocolError::InvalidEnumVariant {
                kind: "ConsoleLevel",
                value: v,
            }),
        }
    }
}

/// Categorized crash signal reported in a renderer crash dump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashSignal {
    Segfault,
    Abort,
    OutOfMemory,
    StackOverflow,
    WatchdogTimeout,
    Panic,
    SandboxViolation,
    Unknown(i32),
}

impl CrashSignal {
    fn encode(&self, enc: &mut BinaryEncoder) {
        match self {
            Self::Segfault => enc.write_u8(0),
            Self::Abort => enc.write_u8(1),
            Self::OutOfMemory => enc.write_u8(2),
            Self::StackOverflow => enc.write_u8(3),
            Self::WatchdogTimeout => enc.write_u8(4),
            Self::Panic => enc.write_u8(5),
            Self::SandboxViolation => enc.write_u8(6),
            Self::Unknown(code) => {
                enc.write_u8(7);
                enc.write_i32(*code);
            }
        }
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        match dec.read_u8()? {
            0 => Ok(Self::Segfault),
            1 => Ok(Self::Abort),
            2 => Ok(Self::OutOfMemory),
            3 => Ok(Self::StackOverflow),
            4 => Ok(Self::WatchdogTimeout),
            5 => Ok(Self::Panic),
            6 => Ok(Self::SandboxViolation),
            7 => Ok(Self::Unknown(dec.read_i32()?)),
            v => Err(ProtocolError::InvalidEnumVariant {
                kind: "CrashSignal",
                value: v,
            }),
        }
    }
}

/// Structured crash dump sent on renderer failure or synthesized by the watchdog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashDumpInfo {
    pub process_id: ProcessId,
    pub tab_id: TabId,
    pub signal: CrashSignal,
    pub message: String,
    pub url: String,
    pub backtrace: Vec<String>,
    pub memory_rss_bytes: u64,
    pub uptime_ms: u64,
}

impl CrashDumpInfo {
    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_u64(self.process_id.0);
        enc.write_u64(self.tab_id.0);
        self.signal.encode(enc);
        enc.write_str(&self.message);
        enc.write_str(&self.url);
        enc.write_u32(self.backtrace.len() as u32);
        for frame in &self.backtrace {
            enc.write_str(frame);
        }
        enc.write_u64(self.memory_rss_bytes);
        enc.write_u64(self.uptime_ms);
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        let process_id = ProcessId(dec.read_u64()?);
        let tab_id = TabId(dec.read_u64()?);
        let signal = CrashSignal::decode(dec)?;
        let message = dec.read_str()?;
        let url = dec.read_str()?;
        let bt_count = dec.read_count()?;
        let mut backtrace = Vec::with_capacity(bt_count.min(256));
        for _ in 0..bt_count {
            backtrace.push(dec.read_str()?);
        }
        let memory_rss_bytes = dec.read_u64()?;
        let uptime_ms = dec.read_u64()?;
        Ok(Self {
            process_id,
            tab_id,
            signal,
            message,
            url,
            backtrace,
            memory_rss_bytes,
            uptime_ms,
        })
    }
}

/// Summary of Find-in-Page matches returned to the browser UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatchSummary {
    pub active_index: u32,
    pub total_matches: u32,
    pub wrapped: bool,
    pub active_snippet: Option<String>,
}

impl FindMatchSummary {
    fn encode(&self, enc: &mut BinaryEncoder) {
        enc.write_u32(self.active_index);
        enc.write_u32(self.total_matches);
        enc.write_bool(self.wrapped);
        enc.write_opt_str(self.active_snippet.as_deref());
    }

    fn decode(dec: &mut BinaryDecoder<'_>) -> Result<Self, ProtocolError> {
        Ok(Self {
            active_index: dec.read_u32()?,
            total_matches: dec.read_u32()?,
            wrapped: dec.read_bool()?,
            active_snippet: dec.read_opt_str()?,
        })
    }
}

// ============================================================================
// BrowserToRenderer & RendererToBrowser Messages
// ============================================================================

/// Commands sent from the Browser process to a sandboxed Renderer process.
#[derive(Debug, Clone, PartialEq)]
pub enum BrowserToRenderer {
    Navigate {
        tab_id: TabId,
        url: String,
        referrer: Option<String>,
        reload: bool,
        bypass_cache: bool,
    },
    ResizeViewport {
        tab_id: TabId,
        metrics: ViewportMetrics,
    },
    InputEvent {
        tab_id: TabId,
        timestamp_ms: u64,
        event: InputEvent,
    },
    EvaluateJs {
        tab_id: TabId,
        request_id: RequestId,
        script: String,
        isolated_world: bool,
    },
    SetDarkMode {
        tab_id: TabId,
        scheme: ColorScheme,
        force_invert_images: bool,
    },
    FindInPage {
        tab_id: TabId,
        request_id: RequestId,
        query: String,
        options: FindOptions,
    },
    ClearFind {
        tab_id: TabId,
    },
    PrintPdf {
        tab_id: TabId,
        request_id: RequestId,
        options: PrintPdfOptions,
    },
    Ping {
        nonce: u64,
        sent_at_ms: u64,
    },
    HistoryTraverse {
        tab_id: TabId,
        delta: i32,
    },
    StopLoading {
        tab_id: TabId,
    },
    Shutdown {
        graceful_timeout_ms: u32,
        reason: String,
    },
}

impl BrowserToRenderer {
    /// Returns the wire message tag for this command.
    pub const fn tag(&self) -> u32 {
        match self {
            Self::Navigate { .. } => TAG_B2R_NAVIGATE,
            Self::ResizeViewport { .. } => TAG_B2R_RESIZE_VIEWPORT,
            Self::InputEvent { .. } => TAG_B2R_INPUT_EVENT,
            Self::EvaluateJs { .. } => TAG_B2R_EVALUATE_JS,
            Self::SetDarkMode { .. } => TAG_B2R_SET_DARK_MODE,
            Self::FindInPage { .. } => TAG_B2R_FIND_IN_PAGE,
            Self::ClearFind { .. } => TAG_B2R_CLEAR_FIND,
            Self::PrintPdf { .. } => TAG_B2R_PRINT_PDF,
            Self::Ping { .. } => TAG_B2R_PING,
            Self::HistoryTraverse { .. } => TAG_B2R_HISTORY_TRAVERSE,
            Self::StopLoading { .. } => TAG_B2R_STOP_LOADING,
            Self::Shutdown { .. } => TAG_B2R_SHUTDOWN,
        }
    }

    pub fn encode_payload(&self) -> Vec<u8> {
        let mut enc = BinaryEncoder::with_capacity(64);
        match self {
            Self::Navigate {
                tab_id,
                url,
                referrer,
                reload,
                bypass_cache,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_str(url);
                enc.write_opt_str(referrer.as_deref());
                enc.write_bool(*reload);
                enc.write_bool(*bypass_cache);
            }
            Self::ResizeViewport { tab_id, metrics } => {
                enc.write_u64(tab_id.0);
                metrics.encode(&mut enc);
            }
            Self::InputEvent {
                tab_id,
                timestamp_ms,
                event,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(*timestamp_ms);
                event.encode(&mut enc);
            }
            Self::EvaluateJs {
                tab_id,
                request_id,
                script,
                isolated_world,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                enc.write_str(script);
                enc.write_bool(*isolated_world);
            }
            Self::SetDarkMode {
                tab_id,
                scheme,
                force_invert_images,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u8(*scheme as u8);
                enc.write_bool(*force_invert_images);
            }
            Self::FindInPage {
                tab_id,
                request_id,
                query,
                options,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                enc.write_str(query);
                options.encode(&mut enc);
            }
            Self::ClearFind { tab_id } | Self::StopLoading { tab_id } => {
                enc.write_u64(tab_id.0);
            }
            Self::PrintPdf {
                tab_id,
                request_id,
                options,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                options.encode(&mut enc);
            }
            Self::Ping { nonce, sent_at_ms } => {
                enc.write_u64(*nonce);
                enc.write_u64(*sent_at_ms);
            }
            Self::HistoryTraverse { tab_id, delta } => {
                enc.write_u64(tab_id.0);
                enc.write_i32(*delta);
            }
            Self::Shutdown {
                graceful_timeout_ms,
                reason,
            } => {
                enc.write_u32(*graceful_timeout_ms);
                enc.write_str(reason);
            }
        }
        enc.into_bytes()
    }

    pub fn decode_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError> {
        let mut dec = BinaryDecoder::new(payload);
        let msg = match tag {
            TAG_B2R_NAVIGATE => Self::Navigate {
                tab_id: TabId(dec.read_u64()?),
                url: dec.read_str()?,
                referrer: dec.read_opt_str()?,
                reload: dec.read_bool()?,
                bypass_cache: dec.read_bool()?,
            },
            TAG_B2R_RESIZE_VIEWPORT => Self::ResizeViewport {
                tab_id: TabId(dec.read_u64()?),
                metrics: ViewportMetrics::decode(&mut dec)?,
            },
            TAG_B2R_INPUT_EVENT => Self::InputEvent {
                tab_id: TabId(dec.read_u64()?),
                timestamp_ms: dec.read_u64()?,
                event: InputEvent::decode(&mut dec)?,
            },
            TAG_B2R_EVALUATE_JS => Self::EvaluateJs {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                script: dec.read_str()?,
                isolated_world: dec.read_bool()?,
            },
            TAG_B2R_SET_DARK_MODE => Self::SetDarkMode {
                tab_id: TabId(dec.read_u64()?),
                scheme: ColorScheme::from_u8(dec.read_u8()?)?,
                force_invert_images: dec.read_bool()?,
            },
            TAG_B2R_FIND_IN_PAGE => Self::FindInPage {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                query: dec.read_str()?,
                options: FindOptions::decode(&mut dec)?,
            },
            TAG_B2R_CLEAR_FIND => Self::ClearFind {
                tab_id: TabId(dec.read_u64()?),
            },
            TAG_B2R_PRINT_PDF => Self::PrintPdf {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                options: PrintPdfOptions::decode(&mut dec)?,
            },
            TAG_B2R_PING => Self::Ping {
                nonce: dec.read_u64()?,
                sent_at_ms: dec.read_u64()?,
            },
            TAG_B2R_HISTORY_TRAVERSE => Self::HistoryTraverse {
                tab_id: TabId(dec.read_u64()?),
                delta: dec.read_i32()?,
            },
            TAG_B2R_STOP_LOADING => Self::StopLoading {
                tab_id: TabId(dec.read_u64()?),
            },
            TAG_B2R_SHUTDOWN => Self::Shutdown {
                graceful_timeout_ms: dec.read_u32()?,
                reason: dec.read_str()?,
            },
            other => return Err(ProtocolError::InvalidMessageTag(other)),
        };
        dec.finish()?;
        Ok(msg)
    }
}

/// Events sent from a sandboxed Renderer process back to the Browser process.
#[derive(Debug, Clone, PartialEq)]
pub enum RendererToBrowser {
    FrameReady {
        tab_id: TabId,
        frame_id: FrameId,
        generation: u64,
        viewport_width: u32,
        viewport_height: u32,
        scroll_x: f32,
        scroll_y: f32,
        tiles: Vec<TileDescriptor>,
        dirty_rects: Vec<DirtyRect>,
        render_time_us: u32,
    },
    TitleChanged {
        tab_id: TabId,
        title: String,
        favicon_url: Option<String>,
    },
    LoadProgress {
        tab_id: TabId,
        progress_percent: u8,
        bytes_received: u64,
        is_loading: bool,
    },
    NavigationCommitted {
        tab_id: TabId,
        url: String,
        status_code: u16,
        mime_type: String,
        is_same_document: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    ConsoleLog {
        tab_id: TabId,
        level: ConsoleLevel,
        message: String,
        source_url: String,
        line: u32,
        column: u32,
    },
    JsResult {
        tab_id: TabId,
        request_id: RequestId,
        ok: bool,
        value_json: String,
        error_message: Option<String>,
    },
    DownloadRequested {
        tab_id: TabId,
        url: String,
        suggested_filename: Option<String>,
        mime_type: Option<String>,
        content_length: Option<u64>,
        content_disposition: Option<String>,
    },
    FindResults {
        tab_id: TabId,
        request_id: RequestId,
        summary: FindMatchSummary,
    },
    PdfReady {
        tab_id: TabId,
        request_id: RequestId,
        byte_len: u64,
        page_count: u32,
        sha256_hex: String,
    },
    Pong {
        nonce: u64,
        echoed_sent_at_ms: u64,
        responder_uptime_ms: u64,
        heap_used_bytes: u64,
    },
    CrashDump(CrashDumpInfo),
}

impl RendererToBrowser {
    /// Returns the wire message tag for this event.
    pub const fn tag(&self) -> u32 {
        match self {
            Self::FrameReady { .. } => TAG_R2B_FRAME_READY,
            Self::TitleChanged { .. } => TAG_R2B_TITLE_CHANGED,
            Self::LoadProgress { .. } => TAG_R2B_LOAD_PROGRESS,
            Self::NavigationCommitted { .. } => TAG_R2B_NAVIGATION_COMMITTED,
            Self::ConsoleLog { .. } => TAG_R2B_CONSOLE_LOG,
            Self::JsResult { .. } => TAG_R2B_JS_RESULT,
            Self::DownloadRequested { .. } => TAG_R2B_DOWNLOAD_REQUESTED,
            Self::FindResults { .. } => TAG_R2B_FIND_RESULTS,
            Self::PdfReady { .. } => TAG_R2B_PDF_READY,
            Self::Pong { .. } => TAG_R2B_PONG,
            Self::CrashDump(_) => TAG_R2B_CRASH_DUMP,
        }
    }

    pub fn encode_payload(&self) -> Vec<u8> {
        let mut enc = BinaryEncoder::with_capacity(96);
        match self {
            Self::FrameReady {
                tab_id,
                frame_id,
                generation,
                viewport_width,
                viewport_height,
                scroll_x,
                scroll_y,
                tiles,
                dirty_rects,
                render_time_us,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(frame_id.0);
                enc.write_u64(*generation);
                enc.write_u32(*viewport_width);
                enc.write_u32(*viewport_height);
                enc.write_f32(*scroll_x);
                enc.write_f32(*scroll_y);
                enc.write_u32(tiles.len() as u32);
                for t in tiles {
                    t.encode(&mut enc);
                }
                enc.write_u32(dirty_rects.len() as u32);
                for r in dirty_rects {
                    r.encode(&mut enc);
                }
                enc.write_u32(*render_time_us);
            }
            Self::TitleChanged {
                tab_id,
                title,
                favicon_url,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_str(title);
                enc.write_opt_str(favicon_url.as_deref());
            }
            Self::LoadProgress {
                tab_id,
                progress_percent,
                bytes_received,
                is_loading,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u8(*progress_percent);
                enc.write_u64(*bytes_received);
                enc.write_bool(*is_loading);
            }
            Self::NavigationCommitted {
                tab_id,
                url,
                status_code,
                mime_type,
                is_same_document,
                can_go_back,
                can_go_forward,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_str(url);
                enc.write_u16(*status_code);
                enc.write_str(mime_type);
                enc.write_bool(*is_same_document);
                enc.write_bool(*can_go_back);
                enc.write_bool(*can_go_forward);
            }
            Self::ConsoleLog {
                tab_id,
                level,
                message,
                source_url,
                line,
                column,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u8(*level as u8);
                enc.write_str(message);
                enc.write_str(source_url);
                enc.write_u32(*line);
                enc.write_u32(*column);
            }
            Self::JsResult {
                tab_id,
                request_id,
                ok,
                value_json,
                error_message,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                enc.write_bool(*ok);
                enc.write_str(value_json);
                enc.write_opt_str(error_message.as_deref());
            }
            Self::DownloadRequested {
                tab_id,
                url,
                suggested_filename,
                mime_type,
                content_length,
                content_disposition,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_str(url);
                enc.write_opt_str(suggested_filename.as_deref());
                enc.write_opt_str(mime_type.as_deref());
                enc.write_opt_u64(*content_length);
                enc.write_opt_str(content_disposition.as_deref());
            }
            Self::FindResults {
                tab_id,
                request_id,
                summary,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                summary.encode(&mut enc);
            }
            Self::PdfReady {
                tab_id,
                request_id,
                byte_len,
                page_count,
                sha256_hex,
            } => {
                enc.write_u64(tab_id.0);
                enc.write_u64(request_id.0);
                enc.write_u64(*byte_len);
                enc.write_u32(*page_count);
                enc.write_str(sha256_hex);
            }
            Self::Pong {
                nonce,
                echoed_sent_at_ms,
                responder_uptime_ms,
                heap_used_bytes,
            } => {
                enc.write_u64(*nonce);
                enc.write_u64(*echoed_sent_at_ms);
                enc.write_u64(*responder_uptime_ms);
                enc.write_u64(*heap_used_bytes);
            }
            Self::CrashDump(info) => {
                info.encode(&mut enc);
            }
        }
        enc.into_bytes()
    }

    pub fn decode_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError> {
        let mut dec = BinaryDecoder::new(payload);
        let msg = match tag {
            TAG_R2B_FRAME_READY => {
                let tab_id = TabId(dec.read_u64()?);
                let frame_id = FrameId(dec.read_u64()?);
                let generation = dec.read_u64()?;
                let viewport_width = dec.read_u32()?;
                let viewport_height = dec.read_u32()?;
                let scroll_x = dec.read_f32()?;
                let scroll_y = dec.read_f32()?;
                let tile_count = dec.read_count()?;
                let mut tiles = Vec::with_capacity(tile_count.min(256));
                for _ in 0..tile_count {
                    tiles.push(TileDescriptor::decode(&mut dec)?);
                }
                let dirty_count = dec.read_count()?;
                let mut dirty_rects = Vec::with_capacity(dirty_count.min(256));
                for _ in 0..dirty_count {
                    dirty_rects.push(DirtyRect::decode(&mut dec)?);
                }
                let render_time_us = dec.read_u32()?;
                Self::FrameReady {
                    tab_id,
                    frame_id,
                    generation,
                    viewport_width,
                    viewport_height,
                    scroll_x,
                    scroll_y,
                    tiles,
                    dirty_rects,
                    render_time_us,
                }
            }
            TAG_R2B_TITLE_CHANGED => Self::TitleChanged {
                tab_id: TabId(dec.read_u64()?),
                title: dec.read_str()?,
                favicon_url: dec.read_opt_str()?,
            },
            TAG_R2B_LOAD_PROGRESS => Self::LoadProgress {
                tab_id: TabId(dec.read_u64()?),
                progress_percent: dec.read_u8()?,
                bytes_received: dec.read_u64()?,
                is_loading: dec.read_bool()?,
            },
            TAG_R2B_NAVIGATION_COMMITTED => Self::NavigationCommitted {
                tab_id: TabId(dec.read_u64()?),
                url: dec.read_str()?,
                status_code: dec.read_u16()?,
                mime_type: dec.read_str()?,
                is_same_document: dec.read_bool()?,
                can_go_back: dec.read_bool()?,
                can_go_forward: dec.read_bool()?,
            },
            TAG_R2B_CONSOLE_LOG => Self::ConsoleLog {
                tab_id: TabId(dec.read_u64()?),
                level: ConsoleLevel::from_u8(dec.read_u8()?)?,
                message: dec.read_str()?,
                source_url: dec.read_str()?,
                line: dec.read_u32()?,
                column: dec.read_u32()?,
            },
            TAG_R2B_JS_RESULT => Self::JsResult {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                ok: dec.read_bool()?,
                value_json: dec.read_str()?,
                error_message: dec.read_opt_str()?,
            },
            TAG_R2B_DOWNLOAD_REQUESTED => Self::DownloadRequested {
                tab_id: TabId(dec.read_u64()?),
                url: dec.read_str()?,
                suggested_filename: dec.read_opt_str()?,
                mime_type: dec.read_opt_str()?,
                content_length: dec.read_opt_u64()?,
                content_disposition: dec.read_opt_str()?,
            },
            TAG_R2B_FIND_RESULTS => Self::FindResults {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                summary: FindMatchSummary::decode(&mut dec)?,
            },
            TAG_R2B_PDF_READY => Self::PdfReady {
                tab_id: TabId(dec.read_u64()?),
                request_id: RequestId(dec.read_u64()?),
                byte_len: dec.read_u64()?,
                page_count: dec.read_u32()?,
                sha256_hex: dec.read_str()?,
            },
            TAG_R2B_PONG => Self::Pong {
                nonce: dec.read_u64()?,
                echoed_sent_at_ms: dec.read_u64()?,
                responder_uptime_ms: dec.read_u64()?,
                heap_used_bytes: dec.read_u64()?,
            },
            TAG_R2B_CRASH_DUMP => Self::CrashDump(CrashDumpInfo::decode(&mut dec)?),
            other => return Err(ProtocolError::InvalidMessageTag(other)),
        };
        dec.finish()?;
        Ok(msg)
    }
}

/// Trait implemented by wire-encodable IPC message enums.
pub trait WireMessage: Sized {
    fn wire_tag(&self) -> u32;
    fn encode_wire_payload(&self) -> Vec<u8>;
    fn decode_wire_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError>;
}

impl WireMessage for BrowserToRenderer {
    fn wire_tag(&self) -> u32 {
        self.tag()
    }

    fn encode_wire_payload(&self) -> Vec<u8> {
        self.encode_payload()
    }

    fn decode_wire_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError> {
        if (tag >> 16) != 0x0001 {
            return Err(ProtocolError::WrongDirection {
                expected: "BrowserToRenderer",
                actual_tag: tag,
            });
        }
        Self::decode_payload(tag, payload)
    }
}

impl WireMessage for RendererToBrowser {
    fn wire_tag(&self) -> u32 {
        self.tag()
    }

    fn encode_wire_payload(&self) -> Vec<u8> {
        self.encode_payload()
    }

    fn decode_wire_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError> {
        if (tag >> 16) != 0x0002 {
            return Err(ProtocolError::WrongDirection {
                expected: "RendererToBrowser",
                actual_tag: tag,
            });
        }
        Self::decode_payload(tag, payload)
    }
}

/// Unified IPC message enum covering both directions on a multiplexed stream.
#[derive(Debug, Clone, PartialEq)]
pub enum IpcMessage {
    ToRenderer(BrowserToRenderer),
    ToBrowser(RendererToBrowser),
}

impl WireMessage for IpcMessage {
    fn wire_tag(&self) -> u32 {
        match self {
            Self::ToRenderer(m) => m.tag(),
            Self::ToBrowser(m) => m.tag(),
        }
    }

    fn encode_wire_payload(&self) -> Vec<u8> {
        match self {
            Self::ToRenderer(m) => m.encode_payload(),
            Self::ToBrowser(m) => m.encode_payload(),
        }
    }

    fn decode_wire_payload(tag: u32, payload: &[u8]) -> Result<Self, ProtocolError> {
        match tag >> 16 {
            0x0001 => Ok(Self::ToRenderer(BrowserToRenderer::decode_payload(
                tag, payload,
            )?)),
            0x0002 => Ok(Self::ToBrowser(RendererToBrowser::decode_payload(
                tag, payload,
            )?)),
            _ => Err(ProtocolError::InvalidMessageTag(tag)),
        }
    }
}

// ============================================================================
// CRC-32 Framed Envelope & Stream Decoder
// ============================================================================

/// Parsed 24-byte `NIPC` v1 frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub version: u16,
    pub flags: FrameFlags,
    pub msg_type: u32,
    pub payload_len: u32,
    pub sequence_id: u32,
    pub crc32: u32,
}

impl FrameHeader {
    /// Parses a 24-byte header slice without validating the payload CRC.
    pub fn parse(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < FRAME_HEADER_LEN {
            return Err(ProtocolError::TruncatedFrame {
                expected: FRAME_HEADER_LEN,
                actual: bytes.len(),
            });
        }
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if magic != NIPC_MAGIC {
            return Err(ProtocolError::BadMagic(magic));
        }
        let version = u16::from_be_bytes([bytes[4], bytes[5]]);
        if version != NIPC_VERSION {
            return Err(ProtocolError::UnsupportedVersion(version));
        }
        let flags = FrameFlags(u16::from_be_bytes([bytes[6], bytes[7]]));
        let msg_type = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let payload_len = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if (payload_len as usize) > MAX_FRAME_PAYLOAD_LEN {
            return Err(ProtocolError::PayloadTooLarge {
                length: payload_len as usize,
                limit: MAX_FRAME_PAYLOAD_LEN,
            });
        }
        let sequence_id = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let crc32 = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        Ok(Self {
            version,
            flags,
            msg_type,
            payload_len,
            sequence_id,
            crc32,
        })
    }
}

/// A framed IPC message with sequence metadata and header flags.
#[derive(Debug, Clone, PartialEq)]
pub struct IpcEnvelope<M> {
    pub sequence_id: u32,
    pub flags: FrameFlags,
    pub message: M,
}

impl<M: WireMessage> IpcEnvelope<M> {
    pub fn new(sequence_id: u32, flags: FrameFlags, message: M) -> Self {
        Self {
            sequence_id,
            flags,
            message,
        }
    }

    /// Encodes this envelope into a CRC-32 protected `NIPC` v1 binary frame.
    pub fn encode_frame(&self) -> Result<Vec<u8>, ProtocolError> {
        let payload = self.message.encode_wire_payload();
        if payload.len() > MAX_FRAME_PAYLOAD_LEN {
            return Err(ProtocolError::PayloadTooLarge {
                length: payload.len(),
                limit: MAX_FRAME_PAYLOAD_LEN,
            });
        }
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
        frame.extend_from_slice(&NIPC_MAGIC);
        frame.extend_from_slice(&NIPC_VERSION.to_be_bytes());
        frame.extend_from_slice(&self.flags.bits().to_be_bytes());
        frame.extend_from_slice(&self.message.wire_tag().to_be_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&self.sequence_id.to_be_bytes());

        let mut hasher = Crc32Hasher::new();
        hasher.update(&frame[..20]);
        hasher.update(&payload);
        let checksum = hasher.finalize();

        frame.extend_from_slice(&checksum.to_be_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    /// Decodes and CRC-32-verifies a single complete binary frame.
    pub fn decode_frame(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let header = FrameHeader::parse(bytes)?;
        let total_len = FRAME_HEADER_LEN + (header.payload_len as usize);
        if bytes.len() < total_len {
            return Err(ProtocolError::TruncatedFrame {
                expected: total_len,
                actual: bytes.len(),
            });
        }
        let payload = &bytes[FRAME_HEADER_LEN..total_len];
        let mut hasher = Crc32Hasher::new();
        hasher.update(&bytes[..20]);
        hasher.update(payload);
        let computed = hasher.finalize();
        if computed != header.crc32 {
            return Err(ProtocolError::ChecksumMismatch {
                expected: header.crc32,
                actual: computed,
            });
        }
        let message = M::decode_wire_payload(header.msg_type, payload)?;
        Ok(Self {
            sequence_id: header.sequence_id,
            flags: header.flags,
            message,
        })
    }
}

/// Incremental byte-stream decoder for `NIPC` v1 frames arriving over pipes or sockets.
#[derive(Debug, Default)]
pub struct FrameStreamDecoder {
    buffer: Vec<u8>,
    frames_decoded: u64,
    bytes_discarded_resync: u64,
}

impl FrameStreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends newly read bytes from a byte stream into the internal buffer.
    pub fn push_bytes(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    /// Number of buffered bytes not yet consumed into complete frames.
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    /// Total frames successfully decoded since creation.
    pub fn frames_decoded(&self) -> u64 {
        self.frames_decoded
    }

    /// Total garbage bytes discarded during magic resynchronization.
    pub fn bytes_discarded_resync(&self) -> u64 {
        self.bytes_discarded_resync
    }

    /// Attempts to decode the next complete frame from the buffer.
    ///
    /// Returns `Ok(None)` when more bytes are needed.
    pub fn next_frame<M: WireMessage>(&mut self) -> Result<Option<IpcEnvelope<M>>, ProtocolError> {
        if self.buffer.len() < FRAME_HEADER_LEN {
            return Ok(None);
        }
        let header = FrameHeader::parse(&self.buffer)?;
        let total_len = FRAME_HEADER_LEN + (header.payload_len as usize);
        if self.buffer.len() < total_len {
            return Ok(None);
        }
        let result = IpcEnvelope::<M>::decode_frame(&self.buffer[..total_len]);
        self.buffer.drain(..total_len);
        match result {
            Ok(env) => {
                self.frames_decoded += 1;
                Ok(Some(env))
            }
            Err(e) => Err(e),
        }
    }

    /// Scans forward in the internal buffer to the next `NIPC` magic boundary.
    /// Useful after a transport corruption error to recover stream alignment.
    pub fn resync_to_magic(&mut self) -> bool {
        if self.buffer.len() < NIPC_MAGIC.len() {
            let discarded = self.buffer.len();
            self.buffer.clear();
            self.bytes_discarded_resync += discarded as u64;
            return false;
        }
        for idx in 0..=self.buffer.len() - NIPC_MAGIC.len() {
            if self.buffer[idx..idx + 4] == NIPC_MAGIC {
                if idx > 0 {
                    self.buffer.drain(..idx);
                    self.bytes_discarded_resync += idx as u64;
                }
                return true;
            }
        }
        let keep = NIPC_MAGIC.len() - 1;
        let discard = self.buffer.len().saturating_sub(keep);
        if discard > 0 {
            self.buffer.drain(..discard);
            self.bytes_discarded_resync += discard as u64;
        }
        false
    }
}

// ============================================================================
// Double-Buffered TileRingBuffer (Shared-Memory Style Tile Transport)
// ============================================================================

/// Configuration for a double-buffered [`TileRingBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileRingConfig {
    pub tile_width: u32,
    pub tile_height: u32,
    pub tiles_per_buffer: usize,
    pub format: PixelFormat,
}

impl Default for TileRingConfig {
    fn default() -> Self {
        Self {
            tile_width: 256,
            tile_height: 256,
            tiles_per_buffer: 16,
            format: PixelFormat::Rgba8888,
        }
    }
}

impl TileRingConfig {
    #[inline]
    pub const fn tile_stride(&self) -> u32 {
        self.tile_width.saturating_mul(self.format.bytes_per_pixel())
    }

    #[inline]
    pub const fn tile_byte_len(&self) -> usize {
        (self.tile_stride() as usize).saturating_mul(self.tile_height as usize)
    }
}

/// One half (front or back) of the double-buffered tile ring.
#[derive(Debug, Clone)]
struct TileBufferPlane {
    /// Contiguous backing store emulating a shared-memory mapping.
    memory: Vec<u8>,
    /// Active descriptors written into this plane for the current generation.
    descriptors: Vec<TileDescriptor>,
    /// Dirty rectangles accumulated during the current back-buffer frame.
    dirty_rects: Vec<DirtyRect>,
    /// Monotonic generation number of the frame stored in this plane.
    generation: u64,
}

impl TileBufferPlane {
    fn new(config: TileRingConfig) -> Self {
        let total_bytes = config
            .tile_byte_len()
            .saturating_mul(config.tiles_per_buffer);
        Self {
            memory: vec![0u8; total_bytes],
            descriptors: Vec::with_capacity(config.tiles_per_buffer),
            dirty_rects: Vec::new(),
            generation: 0,
        }
    }
}

/// Telemetry counters for a [`TileRingBuffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TileRingStats {
    pub swaps: u64,
    pub tiles_written: u64,
    pub bytes_written: u64,
    pub current_front_generation: u64,
    pub current_back_generation: u64,
}

#[derive(Debug)]
struct TileRingInner {
    config: TileRingConfig,
    planes: [TileBufferPlane; 2],
    front_idx: usize,
    next_generation: u64,
    swaps: u64,
    tiles_written: u64,
    bytes_written: u64,
}

/// Safe, double-buffered shared-memory tile ring buffer.
///
/// The renderer writes rasterized tiles into the **back** plane and calls
/// [`TileRingBuffer::commit_back_buffer`] to atomically swap front and back
/// planes, returning the [`TileDescriptor`] list and [`DirtyRect`] list to
/// include inside [`RendererToBrowser::FrameReady`]. The browser compositor
/// concurrently reads from the **front** plane without tearing.
#[derive(Debug, Clone)]
pub struct TileRingBuffer {
    inner: Arc<Mutex<TileRingInner>>,
}

impl TileRingBuffer {
    /// Allocates a new double-buffered tile ring buffer.
    pub fn new(config: TileRingConfig) -> Result<Self, ProtocolError> {
        if config.tile_width == 0 || config.tile_height == 0 || config.tiles_per_buffer == 0 {
            return Err(ProtocolError::InvalidTileDimensions {
                width: config.tile_width,
                height: config.tile_height,
                stride: config.tile_stride(),
            });
        }
        let plane0 = TileBufferPlane::new(config);
        let plane1 = TileBufferPlane::new(config);
        Ok(Self {
            inner: Arc::new(Mutex::new(TileRingInner {
                config,
                planes: [plane0, plane1],
                front_idx: 0,
                next_generation: 1,
                swaps: 0,
                tiles_written: 0,
                bytes_written: 0,
            })),
        })
    }

    /// Returns the immutable configuration of this tile ring.
    pub fn config(&self) -> TileRingConfig {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.config
    }

    /// Clears the back buffer descriptor list and dirty rects to begin a new frame.
    pub fn begin_back_frame(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let back_idx = 1 - guard.front_idx;
        let gen_id = guard.next_generation;
        let back = &mut guard.planes[back_idx];
        back.descriptors.clear();
        back.dirty_rects.clear();
        back.generation = gen_id;
    }

    /// Writes a tile's pixel payload into `slot_index` of the back buffer and
    /// records its [`TileDescriptor`] and [`DirtyRect`].
    pub fn write_back_tile(
        &self,
        tile_id: u32,
        slot_index: u16,
        x: u32,
        y: u32,
        pixels: &[u8],
    ) -> Result<TileDescriptor, ProtocolError> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = guard.config;
        let slot = slot_index as usize;
        if slot >= cfg.tiles_per_buffer {
            return Err(ProtocolError::TileOutOfBounds {
                tile_id,
                max_tiles: cfg.tiles_per_buffer,
            });
        }
        let tile_len = cfg.tile_byte_len();
        if pixels.len() != tile_len {
            return Err(ProtocolError::BufferSizeMismatch {
                expected: tile_len,
                actual: pixels.len(),
            });
        }

        let back_idx = 1 - guard.front_idx;
        let gen_id = guard.next_generation;
        let offset = slot * tile_len;
        let back = &mut guard.planes[back_idx];
        back.memory[offset..offset + tile_len].copy_from_slice(pixels);

        let desc = TileDescriptor {
            tile_id,
            slot_index,
            x,
            y,
            width: cfg.tile_width,
            height: cfg.tile_height,
            stride: cfg.tile_stride(),
            format: cfg.format,
            byte_offset: offset as u32,
            byte_len: tile_len as u32,
            generation: gen_id,
        };
        back.descriptors.push(desc);
        back.dirty_rects
            .push(DirtyRect::new(x, y, cfg.tile_width, cfg.tile_height));
        back.generation = gen_id;

        guard.tiles_written += 1;
        guard.bytes_written += tile_len as u64;
        Ok(desc)
    }

    /// Atomically swaps the back buffer into the front buffer, advancing the
    /// generation counter and returning `(generation, tiles, dirty_rects)`.
    pub fn commit_back_buffer(&self) -> (u64, Vec<TileDescriptor>, Vec<DirtyRect>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let new_front = 1 - guard.front_idx;
        guard.front_idx = new_front;
        let committed_gen = guard.next_generation;
        guard.planes[new_front].generation = committed_gen;
        guard.next_generation = guard.next_generation.saturating_add(1);
        guard.swaps += 1;

        let tiles = guard.planes[new_front].descriptors.clone();
        let dirty = guard.planes[new_front].dirty_rects.clone();
        (committed_gen, tiles, dirty)
    }

    /// Reads the pixel bytes for a [`TileDescriptor`] from the current front buffer.
    pub fn read_front_tile(&self, desc: &TileDescriptor) -> Result<Vec<u8>, ProtocolError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let front = &guard.planes[guard.front_idx];
        let start = desc.byte_offset as usize;
        let end = start.saturating_add(desc.byte_len as usize);
        if end > front.memory.len() {
            return Err(ProtocolError::TileOutOfBounds {
                tile_id: desc.tile_id,
                max_tiles: guard.config.tiles_per_buffer,
            });
        }
        Ok(front.memory[start..end].to_vec())
    }

    /// Returns a snapshot of the front buffer's active tile descriptors and generation.
    pub fn front_descriptors(&self) -> (u64, Vec<TileDescriptor>) {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let front = &guard.planes[guard.front_idx];
        (front.generation, front.descriptors.clone())
    }

    /// Composites all tiles in the current front buffer onto a flat target RGBA/BGRA
    /// framebuffer of size `fb_width x fb_height`.
    pub fn composite_front_to_framebuffer(
        &self,
        fb_width: u32,
        fb_height: u32,
        target: &mut [u8],
    ) -> Result<usize, ProtocolError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let bpp = guard.config.format.bytes_per_pixel() as usize;
        let fb_stride = (fb_width as usize).saturating_mul(bpp);
        let expected_len = fb_stride.saturating_mul(fb_height as usize);
        if target.len() < expected_len {
            return Err(ProtocolError::BufferSizeMismatch {
                expected: expected_len,
                actual: target.len(),
            });
        }

        let front = &guard.planes[guard.front_idx];
        let mut tiles_composited = 0usize;
        for desc in &front.descriptors {
            if desc.x >= fb_width || desc.y >= fb_height {
                continue;
            }
            let copy_w = desc.width.min(fb_width - desc.x) as usize;
            let copy_h = desc.height.min(fb_height - desc.y) as usize;
            let row_bytes = copy_w * bpp;
            let src_base = desc.byte_offset as usize;
            let src_stride = desc.stride as usize;

            for row in 0..copy_h {
                let src_start = src_base + row * src_stride;
                let src_end = src_start + row_bytes;
                if src_end > front.memory.len() {
                    break;
                }
                let dst_start =
                    ((desc.y as usize + row) * fb_stride) + (desc.x as usize * bpp);
                let dst_end = dst_start + row_bytes;
                target[dst_start..dst_end].copy_from_slice(&front.memory[src_start..src_end]);
            }
            tiles_composited += 1;
        }
        Ok(tiles_composited)
    }

    /// Returns current ring buffer telemetry.
    pub fn stats(&self) -> TileRingStats {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let back_idx = 1 - guard.front_idx;
        TileRingStats {
            swaps: guard.swaps,
            tiles_written: guard.tiles_written,
            bytes_written: guard.bytes_written,
            current_front_generation: guard.planes[guard.front_idx].generation,
            current_back_generation: guard.planes[back_idx].generation,
        }
    }
}

// ============================================================================
// Cross-Thread Duplex IpcChannel Transport
// ============================================================================

/// Runtime telemetry counters for an [`IpcChannel`] endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IpcChannelStats {
    pub frames_sent: u64,
    pub bytes_sent: u64,
    pub frames_received: u64,
    pub bytes_received: u64,
    pub checksum_errors: u64,
    pub backpressure_events: u64,
}

#[derive(Debug)]
struct HalfQueue {
    frames: VecDeque<Vec<u8>>,
    capacity: usize,
    closed: bool,
    frames_sent: u64,
    bytes_sent: u64,
    frames_received: u64,
    bytes_received: u64,
    checksum_errors: u64,
    backpressure_events: u64,
}

impl HalfQueue {
    fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::with_capacity(capacity.min(256)),
            capacity: capacity.max(1),
            closed: false,
            frames_sent: 0,
            bytes_sent: 0,
            frames_received: 0,
            bytes_received: 0,
            checksum_errors: 0,
            backpressure_events: 0,
        }
    }
}

#[derive(Debug)]
struct WirePipe {
    state: Mutex<HalfQueue>,
    not_empty: Condvar,
    not_full: Condvar,
}

impl WirePipe {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(HalfQueue::new(capacity)),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
        }
    }

    fn push_blocking(&self, frame: Vec<u8>) -> Result<(), ProtocolError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.frames.len() >= guard.capacity && !guard.closed {
            guard.backpressure_events += 1;
            guard = self
                .not_full
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
        if guard.closed {
            return Err(ProtocolError::ChannelClosed);
        }
        guard.bytes_sent += frame.len() as u64;
        guard.frames_sent += 1;
        guard.frames.push_back(frame);
        self.not_empty.notify_one();
        Ok(())
    }

    fn try_push(&self, frame: Vec<u8>) -> Result<(), ProtocolError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return Err(ProtocolError::ChannelClosed);
        }
        if guard.frames.len() >= guard.capacity {
            guard.backpressure_events += 1;
            return Err(ProtocolError::ChannelFull {
                capacity: guard.capacity,
            });
        }
        guard.bytes_sent += frame.len() as u64;
        guard.frames_sent += 1;
        guard.frames.push_back(frame);
        self.not_empty.notify_one();
        Ok(())
    }

    fn pop_blocking(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.frames.is_empty() && !guard.closed {
            guard = self
                .not_empty
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }
        if let Some(frame) = guard.frames.pop_front() {
            guard.bytes_received += frame.len() as u64;
            guard.frames_received += 1;
            self.not_full.notify_one();
            Ok(frame)
        } else {
            Err(ProtocolError::ChannelClosed)
        }
    }

    fn try_pop(&self) -> Result<Vec<u8>, ProtocolError> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(frame) = guard.frames.pop_front() {
            guard.bytes_received += frame.len() as u64;
            guard.frames_received += 1;
            self.not_full.notify_one();
            Ok(frame)
        } else if guard.closed {
            Err(ProtocolError::ChannelClosed)
        } else {
            Err(ProtocolError::WouldBlock)
        }
    }

    fn pop_timeout(&self, timeout: Duration) -> Result<Vec<u8>, ProtocolError> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while guard.frames.is_empty() && !guard.closed {
            let now = Instant::now();
            if now >= deadline {
                return Err(ProtocolError::TimedOut);
            }
            let remaining = deadline.saturating_duration_since(now);
            let (new_guard, wait_res) = self
                .not_empty
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = new_guard;
            if wait_res.timed_out() && guard.frames.is_empty() && !guard.closed {
                return Err(ProtocolError::TimedOut);
            }
        }
        if let Some(frame) = guard.frames.pop_front() {
            guard.bytes_received += frame.len() as u64;
            guard.frames_received += 1;
            self.not_full.notify_one();
            Ok(frame)
        } else {
            Err(ProtocolError::ChannelClosed)
        }
    }

    fn record_checksum_error(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.checksum_errors += 1;
    }

    fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    fn is_closed(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed
    }

    fn pending_len(&self) -> usize {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.frames.len()
    }
}

/// Cross-thread duplex IPC channel that encodes every outbound message into a
/// CRC-32 framed `NIPC` v1 binary packet and decodes+verifies every inbound
/// packet.
pub struct IpcChannel<Tx, Rx> {
    outbound: Arc<WirePipe>,
    inbound: Arc<WirePipe>,
    next_seq: Mutex<u32>,
    _marker: std::marker::PhantomData<fn(Tx) -> Rx>,
}

/// Typed browser-side duplex endpoint (`BrowserToRenderer` out, `RendererToBrowser` in).
pub type BrowserEndpoint = IpcChannel<BrowserToRenderer, RendererToBrowser>;

/// Typed renderer-side duplex endpoint (`RendererToBrowser` out, `BrowserToRenderer` in).
pub type RendererEndpoint = IpcChannel<RendererToBrowser, BrowserToRenderer>;

/// Creates a connected pair of duplex IPC channels with bounded queue capacity.
pub fn ipc_channel_pair<A: WireMessage, B: WireMessage>(
    capacity: usize,
) -> (IpcChannel<A, B>, IpcChannel<B, A>) {
    let a_to_b = Arc::new(WirePipe::new(capacity));
    let b_to_a = Arc::new(WirePipe::new(capacity));
    let ep_a = IpcChannel {
        outbound: Arc::clone(&a_to_b),
        inbound: Arc::clone(&b_to_a),
        next_seq: Mutex::new(1),
        _marker: std::marker::PhantomData,
    };
    let ep_b = IpcChannel {
        outbound: b_to_a,
        inbound: a_to_b,
        next_seq: Mutex::new(1),
        _marker: std::marker::PhantomData,
    };
    (ep_a, ep_b)
}

/// Convenience constructor for a Browser <-> Renderer duplex channel pair.
pub fn create_browser_renderer_channel(capacity: usize) -> (BrowserEndpoint, RendererEndpoint) {
    ipc_channel_pair(capacity)
}

impl<Tx: WireMessage, Rx: WireMessage> IpcChannel<Tx, Rx> {
    fn allocate_seq(&self) -> u32 {
        let mut seq = self.next_seq.lock().unwrap_or_else(|e| e.into_inner());
        let current = *seq;
        *seq = seq.wrapping_add(1).max(1);
        current
    }

    /// Encodes and sends `message` with default flags, blocking if the outbound queue is full.
    pub fn send(&self, message: Tx) -> Result<u32, ProtocolError> {
        self.send_with_flags(message, FrameFlags::NONE)
    }

    /// Encodes and sends `message` with explicit [`FrameFlags`].
    pub fn send_with_flags(&self, message: Tx, flags: FrameFlags) -> Result<u32, ProtocolError> {
        let seq = self.allocate_seq();
        let env = IpcEnvelope::new(seq, flags, message);
        let raw = env.encode_frame()?;
        self.outbound.push_blocking(raw)?;
        Ok(seq)
    }

    /// Non-blocking send; returns [`ProtocolError::ChannelFull`] when at capacity.
    pub fn try_send(&self, message: Tx) -> Result<u32, ProtocolError> {
        let seq = self.allocate_seq();
        let env = IpcEnvelope::new(seq, FrameFlags::NONE, message);
        let raw = env.encode_frame()?;
        self.outbound.try_push(raw)?;
        Ok(seq)
    }

    /// Blocks until the next inbound frame arrives, verifies its CRC-32, and decodes it.
    pub fn recv(&self) -> Result<IpcEnvelope<Rx>, ProtocolError> {
        let raw = self.inbound.pop_blocking()?;
        self.decode_inbound(&raw)
    }

    /// Non-blocking receive; returns [`ProtocolError::WouldBlock`] if empty.
    pub fn try_recv(&self) -> Result<IpcEnvelope<Rx>, ProtocolError> {
        let raw = self.inbound.try_pop()?;
        self.decode_inbound(&raw)
    }

    /// Waits up to `timeout` for the next inbound frame.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<IpcEnvelope<Rx>, ProtocolError> {
        let raw = self.inbound.pop_timeout(timeout)?;
        self.decode_inbound(&raw)
    }

    fn decode_inbound(&self, raw: &[u8]) -> Result<IpcEnvelope<Rx>, ProtocolError> {
        match IpcEnvelope::<Rx>::decode_frame(raw) {
            Ok(env) => Ok(env),
            Err(e) => {
                if matches!(e, ProtocolError::ChecksumMismatch { .. }) {
                    self.inbound.record_checksum_error();
                }
                Err(e)
            }
        }
    }

    /// Injects raw wire bytes directly into the outbound queue (useful for fault-injection testing).
    pub fn send_raw_frame(&self, raw: Vec<u8>) -> Result<(), ProtocolError> {
        self.outbound.try_push(raw)
    }

    /// Closes both halves of the channel, waking any blocked readers or writers.
    pub fn close(&self) {
        self.outbound.close();
        self.inbound.close();
    }

    /// Returns `true` if either direction of the channel has been closed.
    pub fn is_closed(&self) -> bool {
        self.outbound.is_closed() || self.inbound.is_closed()
    }

    /// Number of unread frames waiting in the inbound queue.
    pub fn pending_inbound(&self) -> usize {
        self.inbound.pending_len()
    }

    /// Returns combined send/receive statistics for this endpoint.
    pub fn stats(&self) -> IpcChannelStats {
        let out = self.outbound.state.lock().unwrap_or_else(|e| e.into_inner());
        let inc = self.inbound.state.lock().unwrap_or_else(|e| e.into_inner());
        IpcChannelStats {
            frames_sent: out.frames_sent,
            bytes_sent: out.bytes_sent,
            frames_received: inc.frames_received,
            bytes_received: inc.bytes_received,
            checksum_errors: inc.checksum_errors,
            backpressure_events: out.backpressure_events + inc.backpressure_events,
        }
    }
}

impl<Tx: WireMessage, Rx: WireMessage> fmt::Debug for IpcChannel<Tx, Rx> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IpcChannel")
            .field("closed", &self.is_closed())
            .field("pending_inbound", &self.pending_inbound())
            .finish()
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_standard_check_vector() {
        // Standard IEEE 802.3 CRC-32 check value for ASCII "123456789" is 0xCBF43926.
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b""), 0x0000_0000);

        let mut h = Crc32Hasher::new();
        h.update(b"1234");
        h.update(b"56789");
        assert_eq!(h.finalize(), 0xCBF4_3926);
    }

    #[test]
    fn roundtrip_all_browser_to_renderer_variants() {
        let messages = vec![
            BrowserToRenderer::Navigate {
                tab_id: TabId(7),
                url: "https://nirvana.dev/docs?q=ipc".to_string(),
                referrer: Some("https://nirvana.dev/".to_string()),
                reload: false,
                bypass_cache: true,
            },
            BrowserToRenderer::ResizeViewport {
                tab_id: TabId(7),
                metrics: ViewportMetrics {
                    width: 1440,
                    height: 900,
                    device_scale_factor: 2.0,
                    safe_area_insets: [24.0, 0.0, 16.0, 0.0],
                    zoom_level: 1.25,
                },
            },
            BrowserToRenderer::InputEvent {
                tab_id: TabId(7),
                timestamp_ms: 99_123,
                event: InputEvent::Tap {
                    x: 120.5,
                    y: 340.25,
                    button: MouseButton::Left,
                    click_count: 2,
                    modifiers: Modifiers::CTRL.with(Modifiers::SHIFT),
                },
            },
            BrowserToRenderer::InputEvent {
                tab_id: TabId(7),
                timestamp_ms: 99_200,
                event: InputEvent::Scroll {
                    x: 50.0,
                    y: 60.0,
                    delta_x: -12.0,
                    delta_y: 120.0,
                    is_smooth: true,
                    modifiers: Modifiers::NONE,
                },
            },
            BrowserToRenderer::InputEvent {
                tab_id: TabId(7),
                timestamp_ms: 99_300,
                event: InputEvent::KeyDown {
                    key_code: 13,
                    key_name: "Enter".to_string(),
                    repeat: false,
                    modifiers: Modifiers::ALT,
                },
            },
            BrowserToRenderer::InputEvent {
                tab_id: TabId(7),
                timestamp_ms: 99_400,
                event: InputEvent::TextInput {
                    text: "こんにちは🦀".to_string(),
                    is_composing: false,
                },
            },
            BrowserToRenderer::EvaluateJs {
                tab_id: TabId(7),
                request_id: RequestId(42),
                script: "document.title".to_string(),
                isolated_world: true,
            },
            BrowserToRenderer::SetDarkMode {
                tab_id: TabId(7),
                scheme: ColorScheme::Dark,
                force_invert_images: false,
            },
            BrowserToRenderer::FindInPage {
                tab_id: TabId(7),
                request_id: RequestId(43),
                query: "sovereign".to_string(),
                options: FindOptions {
                    case_sensitive: true,
                    whole_word: true,
                    wildcard: false,
                    wrap_around: true,
                    forward: false,
                },
            },
            BrowserToRenderer::ClearFind { tab_id: TabId(7) },
            BrowserToRenderer::PrintPdf {
                tab_id: TabId(7),
                request_id: RequestId(44),
                options: PrintPdfOptions {
                    page_ranges: Some("1-3,5".to_string()),
                    landscape: true,
                    ..PrintPdfOptions::default()
                },
            },
            BrowserToRenderer::Ping {
                nonce: 0xDEAD_BEEF,
                sent_at_ms: 1_700_000_000_000,
            },
            BrowserToRenderer::HistoryTraverse {
                tab_id: TabId(7),
                delta: -1,
            },
            BrowserToRenderer::StopLoading { tab_id: TabId(7) },
            BrowserToRenderer::Shutdown {
                graceful_timeout_ms: 2500,
                reason: "user_closed_tab".to_string(),
            },
        ];

        for (i, msg) in messages.into_iter().enumerate() {
            let env = IpcEnvelope::new((i + 1) as u32, FrameFlags::HIGH_PRIORITY, msg.clone());
            let bytes = env.encode_frame().expect("encode");
            let decoded = IpcEnvelope::<BrowserToRenderer>::decode_frame(&bytes).expect("decode");
            assert_eq!(decoded, env);
        }
    }

    #[test]
    fn roundtrip_all_renderer_to_browser_variants() {
        let messages = vec![
            RendererToBrowser::FrameReady {
                tab_id: TabId(3),
                frame_id: FrameId(101),
                generation: 9,
                viewport_width: 1280,
                viewport_height: 720,
                scroll_x: 0.0,
                scroll_y: 420.5,
                tiles: vec![TileDescriptor {
                    tile_id: 0,
                    slot_index: 0,
                    x: 0,
                    y: 0,
                    width: 256,
                    height: 256,
                    stride: 1024,
                    format: PixelFormat::Rgba8888,
                    byte_offset: 0,
                    byte_len: 256 * 256 * 4,
                    generation: 9,
                }],
                dirty_rects: vec![DirtyRect::new(0, 0, 256, 256)],
                render_time_us: 4_120,
            },
            RendererToBrowser::TitleChanged {
                tab_id: TabId(3),
                title: "Nirvana Engine".to_string(),
                favicon_url: Some("https://nirvana.dev/favicon.ico".to_string()),
            },
            RendererToBrowser::LoadProgress {
                tab_id: TabId(3),
                progress_percent: 85,
                bytes_received: 524_288,
                is_loading: true,
            },
            RendererToBrowser::NavigationCommitted {
                tab_id: TabId(3),
                url: "https://nirvana.dev/home".to_string(),
                status_code: 200,
                mime_type: "text/html; charset=utf-8".to_string(),
                is_same_document: false,
                can_go_back: true,
                can_go_forward: false,
            },
            RendererToBrowser::ConsoleLog {
                tab_id: TabId(3),
                level: ConsoleLevel::Warn,
                message: "deprecated API".to_string(),
                source_url: "https://nirvana.dev/app.js".to_string(),
                line: 42,
                column: 7,
            },
            RendererToBrowser::JsResult {
                tab_id: TabId(3),
                request_id: RequestId(9),
                ok: true,
                value_json: "\"Nirvana\"".to_string(),
                error_message: None,
            },
            RendererToBrowser::DownloadRequested {
                tab_id: TabId(3),
                url: "https://nirvana.dev/spec.pdf".to_string(),
                suggested_filename: Some("spec.pdf".to_string()),
                mime_type: Some("application/pdf".to_string()),
                content_length: Some(1_048_576),
                content_disposition: Some("attachment; filename=\"spec.pdf\"".to_string()),
            },
            RendererToBrowser::FindResults {
                tab_id: TabId(3),
                request_id: RequestId(10),
                summary: FindMatchSummary {
                    active_index: 2,
                    total_matches: 11,
                    wrapped: false,
                    active_snippet: Some("...sovereign browser engine...".to_string()),
                },
            },
            RendererToBrowser::PdfReady {
                tab_id: TabId(3),
                request_id: RequestId(11),
                byte_len: 88_400,
                page_count: 4,
                sha256_hex: "a".repeat(64),
            },
            RendererToBrowser::Pong {
                nonce: 999,
                echoed_sent_at_ms: 1234,
                responder_uptime_ms: 5678,
                heap_used_bytes: 32 * 1024 * 1024,
            },
            RendererToBrowser::CrashDump(CrashDumpInfo {
                process_id: ProcessId(55),
                tab_id: TabId(3),
                signal: CrashSignal::OutOfMemory,
                message: "arena OOM".to_string(),
                url: "https://heavy.example/".to_string(),
                backtrace: vec!["nirvana_layout::compute".to_string()],
                memory_rss_bytes: 512 * 1024 * 1024,
                uptime_ms: 60_000,
            }),
        ];

        for (i, msg) in messages.into_iter().enumerate() {
            let env = IpcEnvelope::new((i + 1) as u32, FrameFlags::NONE, msg);
            let bytes = env.encode_frame().expect("encode");
            let decoded = IpcEnvelope::<RendererToBrowser>::decode_frame(&bytes).expect("decode");
            assert_eq!(decoded, env);
        }
    }

    #[test]
    fn corrupted_byte_triggers_crc_mismatch() {
        let env = IpcEnvelope::new(
            1,
            FrameFlags::NONE,
            BrowserToRenderer::Ping {
                nonce: 12345,
                sent_at_ms: 67890,
            },
        );
        let mut raw = env.encode_frame().expect("encode");
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        let err = IpcEnvelope::<BrowserToRenderer>::decode_frame(&raw).unwrap_err();
        assert!(matches!(err, ProtocolError::ChecksumMismatch { .. }));
    }

    #[test]
    fn stream_decoder_handles_chunked_delivery_and_resync() {
        let f1 = IpcEnvelope::new(
            1,
            FrameFlags::NONE,
            IpcMessage::ToRenderer(BrowserToRenderer::Ping {
                nonce: 1,
                sent_at_ms: 10,
            }),
        )
        .encode_frame()
        .unwrap();
        let f2 = IpcEnvelope::new(
            2,
            FrameFlags::NONE,
            IpcMessage::ToBrowser(RendererToBrowser::Pong {
                nonce: 1,
                echoed_sent_at_ms: 10,
                responder_uptime_ms: 50,
                heap_used_bytes: 1024,
            }),
        )
        .encode_frame()
        .unwrap();

        let mut decoder = FrameStreamDecoder::new();
        decoder.push_bytes(b"GARBAGE!");
        decoder.push_bytes(&f1[..10]);
        assert!(decoder.resync_to_magic());
        assert_eq!(decoder.bytes_discarded_resync(), 8);
        assert!(decoder.next_frame::<IpcMessage>().unwrap().is_none());

        decoder.push_bytes(&f1[10..]);
        decoder.push_bytes(&f2);

        let d1 = decoder.next_frame::<IpcMessage>().unwrap().unwrap();
        let d2 = decoder.next_frame::<IpcMessage>().unwrap().unwrap();
        assert_eq!(d1.sequence_id, 1);
        assert_eq!(d2.sequence_id, 2);
        assert_eq!(decoder.frames_decoded(), 2);
        assert_eq!(decoder.buffered_len(), 0);
    }

    #[test]
    fn tile_ring_buffer_double_buffers_and_composites() {
        let cfg = TileRingConfig {
            tile_width: 4,
            tile_height: 4,
            tiles_per_buffer: 4,
            format: PixelFormat::Rgba8888,
        };
        let ring = TileRingBuffer::new(cfg).unwrap();
        ring.begin_back_frame();
        let red_tile = vec![255u8; cfg.tile_byte_len()];
        let desc = ring.write_back_tile(0, 0, 0, 0, &red_tile).unwrap();
        assert_eq!(desc.generation, 1);

        let (gen1, tiles1, dirty1) = ring.commit_back_buffer();
        assert_eq!(gen1, 1);
        assert_eq!(tiles1.len(), 1);
        assert_eq!(dirty1[0], DirtyRect::new(0, 0, 4, 4));

        // Write a different color to back buffer without affecting front buffer.
        ring.begin_back_frame();
        let blue_tile = vec![0x22u8; cfg.tile_byte_len()];
        ring.write_back_tile(0, 0, 0, 0, &blue_tile).unwrap();

        // Front buffer still reads red_tile!
        let front_bytes = ring.read_front_tile(&tiles1[0]).unwrap();
        assert_eq!(front_bytes, red_tile);

        // Composite front into an 8x4 framebuffer.
        let mut fb = vec![0u8; 8 * 4 * 4];
        let count = ring.composite_front_to_framebuffer(8, 4, &mut fb).unwrap();
        assert_eq!(count, 1);
        assert_eq!(&fb[0..16], &[255u8; 16]);
        assert_eq!(&fb[16..32], &[0u8; 16]);

        // Swap again -> front is now blue_tile.
        let (gen2, tiles2, _) = ring.commit_back_buffer();
        assert_eq!(gen2, 2);
        assert_eq!(ring.read_front_tile(&tiles2[0]).unwrap(), blue_tile);
    }

    #[test]
    fn duplex_ipc_channel_cross_thread_roundtrip() {
        let (browser, renderer) = create_browser_renderer_channel(8);
        let handle = std::thread::spawn(move || {
            let env = renderer.recv().expect("renderer recv");
            match env.message {
                BrowserToRenderer::Ping { nonce, sent_at_ms } => {
                    renderer
                        .send(RendererToBrowser::Pong {
                            nonce,
                            echoed_sent_at_ms: sent_at_ms,
                            responder_uptime_ms: 77,
                            heap_used_bytes: 4096,
                        })
                        .expect("renderer send");
                }
                other => panic!("unexpected message: {:?}", other),
            }
        });

        browser
            .send(BrowserToRenderer::Ping {
                nonce: 42,
                sent_at_ms: 1000,
            })
            .expect("browser send");
        let reply = browser
            .recv_timeout(Duration::from_secs(2))
            .expect("browser recv");
        assert_eq!(
            reply.message,
            RendererToBrowser::Pong {
                nonce: 42,
                echoed_sent_at_ms: 1000,
                responder_uptime_ms: 77,
                heap_used_bytes: 4096,
            }
        );
        handle.join().unwrap();
        let stats = browser.stats();
        assert_eq!(stats.frames_sent, 1);
        assert_eq!(stats.frames_received, 1);
        assert_eq!(stats.checksum_errors, 0);
    }
}
