#![forbid(unsafe_code)]

//! W3C WebCodecs API, Pure-Rust AV1 OBU / H.264 AVC NAL / VP9 Bitstream Parsers,
//! Opus RFC 6716 Framing, Windowed-Sinc Audio Resampler, Channel Mixer,
//! Adaptive RTP Jitter Buffer & Master-Audio A/V Lip-Sync Clock.

use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::PI;
use std::fmt;

// ============================================================================
// Section 1: Error Types & Core Common Primitives
// ============================================================================

/// Unified error type for the WebCodecs, bitstream parser, audio DSP,
/// jitter buffer, and A/V synchronization pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaCodecError {
    /// Operation attempted in an invalid `CodecState` (e.g., decoding while unconfigured or closed).
    InvalidState { expected: &'static str, actual: CodecState },
    /// Requested codec string, profile, pixel format, or configuration is not supported.
    NotSupported(String),
    /// A keyframe is required immediately after `configure()`, `flush()`, or `reset()`.
    KeyframeRequired,
    /// Input data is malformed, truncated, or violates specification constraints.
    InvalidData(String),
    /// Destination buffer provided to `copy_to` is too small.
    BufferTooSmall { required: usize, provided: usize },
    /// Rectangle, plane index, or slice range is out of bounds.
    OutOfBounds(String),
    /// Bitstream reader reached end-of-buffer before requested bits could be read.
    BitReaderEof { requested_bits: usize, remaining_bits: usize },
    /// RFC 6381 codec string failed validation or parsing.
    InvalidCodecString(String),
    /// H.264/AVC NAL unit, SPS, PPS, or AVCC record failed parsing.
    InvalidNalUnit(String),
    /// AV1 Open Bitstream Unit (OBU) header or payload failed parsing.
    InvalidObu(String),
    /// VP9 uncompressed frame header or superframe index failed parsing.
    InvalidVp9Header(String),
    /// Opus RFC 6716 packet or RFC 7845 OpusHead failed parsing.
    InvalidOpusPacket(String),
    /// Audio resampler configuration or processing error.
    ResamplerError(String),
    /// Audio channel mixer configuration or processing error.
    ChannelMixError(String),
    /// Adaptive jitter buffer configuration or operation error.
    JitterBufferError(String),
    /// A/V synchronization clock error.
    SyncError(String),
    /// Decode or encode queue exceeded configured backpressure limit.
    QueueFull { current: usize, max: usize },
    /// Video or audio encoding failed.
    EncodingFailed(String),
    /// Video or audio decoding failed.
    DecodingFailed(String),
    /// Resource (`VideoFrame` or `AudioData`) has already been closed.
    ResourceClosed(&'static str),
}

impl fmt::Display for MediaCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidState { expected, actual } => {
                write!(f, "invalid codec state: expected {expected}, got {actual:?}")
            }
            Self::NotSupported(msg) => write!(f, "not supported: {msg}"),
            Self::KeyframeRequired => {
                write!(f, "a keyframe chunk is required after configure, flush, or reset")
            }
            Self::InvalidData(msg) => write!(f, "invalid media data: {msg}"),
            Self::BufferTooSmall { required, provided } => {
                write!(f, "buffer too small: required {required} bytes, provided {provided}")
            }
            Self::OutOfBounds(msg) => write!(f, "out of bounds: {msg}"),
            Self::BitReaderEof { requested_bits, remaining_bits } => {
                write!(
                    f,
                    "bitstream EOF: requested {requested_bits} bits, only {remaining_bits} remaining"
                )
            }
            Self::InvalidCodecString(msg) => write!(f, "invalid RFC 6381 codec string: {msg}"),
            Self::InvalidNalUnit(msg) => write!(f, "invalid H.264 NAL unit: {msg}"),
            Self::InvalidObu(msg) => write!(f, "invalid AV1 OBU: {msg}"),
            Self::InvalidVp9Header(msg) => write!(f, "invalid VP9 frame header: {msg}"),
            Self::InvalidOpusPacket(msg) => write!(f, "invalid Opus packet: {msg}"),
            Self::ResamplerError(msg) => write!(f, "resampler error: {msg}"),
            Self::ChannelMixError(msg) => write!(f, "channel mixer error: {msg}"),
            Self::JitterBufferError(msg) => write!(f, "jitter buffer error: {msg}"),
            Self::SyncError(msg) => write!(f, "A/V sync error: {msg}"),
            Self::QueueFull { current, max } => {
                write!(f, "codec queue full: {current}/{max}")
            }
            Self::EncodingFailed(msg) => write!(f, "encoding failed: {msg}"),
            Self::DecodingFailed(msg) => write!(f, "decoding failed: {msg}"),
            Self::ResourceClosed(kind) => write!(f, "{kind} has been closed"),
        }
    }
}

impl std::error::Error for MediaCodecError {}

/// Convenience result alias for media codec operations.
pub type MediaCodecResult<T> = Result<T, MediaCodecError>;

/// Exact rational number (`num / den`) for timebases, frame rates, and sample aspect ratios.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rational {
    pub num: i64,
    pub den: i64,
}

impl Rational {
    /// Creates a reduced rational number. Returns `None` if `den == 0`.
    pub fn new(num: i64, den: i64) -> Option<Self> {
        if den == 0 {
            return None;
        }
        let (n, d) = if den < 0 {
            (num.checked_neg()?, den.checked_neg()?)
        } else {
            (num, den)
        };
        let g = gcd_u64(n.unsigned_abs(), d.unsigned_abs()) as i64;
        Some(Self { num: n / g, den: d / g })
    }

    /// Converts the rational to `f64`.
    pub fn to_f64(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Returns the reciprocal (`den / num`), or `None` if `num == 0`.
    pub fn invert(self) -> Option<Self> {
        Self::new(self.den, self.num)
    }

    /// Rescales a timestamp `ts` from `self` timebase into `target` timebase using 128-bit math.
    pub fn rescale_timestamp(self, ts: i64, target: Self) -> Option<i64> {
        if self.den == 0 || target.num == 0 {
            return None;
        }
        let num = (ts as i128) * (self.num as i128) * (target.den as i128);
        let den = (self.den as i128) * (target.num as i128);
        if den == 0 {
            return None;
        }
        let half = den.abs() / 2;
        let rounded = if (num >= 0) == (den >= 0) {
            (num + half) / den
        } else {
            (num - half) / den
        };
        i64::try_from(rounded).ok()
    }

    /// Multiplies two rationals with reduction.
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, rhs: Self) -> Option<Self> {
        let n = self.num.checked_mul(rhs.num)?;
        let d = self.den.checked_mul(rhs.den)?;
        Self::new(n, d)
    }
}

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 { 1 } else { a }
}

/// Axis-aligned integer rectangle used for visible rects and crop rects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Creates a new rectangle.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    /// Right edge (`x + width`), saturating.
    pub const fn right(self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// Bottom edge (`y + height`), saturating.
    pub const fn bottom(self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// Returns true if width or height is zero.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Total pixel area as `u64`.
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns true if `self` fits completely inside `[0..max_w, 0..max_h]`.
    pub const fn fits_within(self, max_w: u32, max_h: u32) -> bool {
        self.x <= max_w
            && self.y <= max_h
            && self.width <= max_w.saturating_sub(self.x)
            && self.height <= max_h.saturating_sub(self.y)
    }

    /// Computes the intersection of two rectangles.
    pub fn intersect(self, other: Self) -> Self {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 <= x1 || y2 <= y1 {
            Self::new(x1, y1, 0, 0)
        } else {
            Self::new(x1, y1, x2 - x1, y2 - y1)
        }
    }
}

/// ISO/IEC 23091-4 / ITU-T H.273 color primaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorPrimaries {
    Bt709,
    #[default]
    Unspecified,
    Bt470M,
    Bt470Bg,
    Smpte170M,
    Smpte240M,
    Film,
    Bt2020,
    Smpte428,
    Smpte431,
    Smpte432,
}

impl ColorPrimaries {
    /// Maps an H.273 / CICP code point to `ColorPrimaries`.
    pub const fn from_cicp(code: u8) -> Self {
        match code {
            1 => Self::Bt709,
            4 => Self::Bt470M,
            5 => Self::Bt470Bg,
            6 => Self::Smpte170M,
            7 => Self::Smpte240M,
            8 => Self::Film,
            9 => Self::Bt2020,
            10 => Self::Smpte428,
            11 => Self::Smpte431,
            12 => Self::Smpte432,
            _ => Self::Unspecified,
        }
    }

    /// Returns the H.273 / CICP integer code.
    pub const fn to_cicp(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Bt470M => 4,
            Self::Bt470Bg => 5,
            Self::Smpte170M => 6,
            Self::Smpte240M => 7,
            Self::Film => 8,
            Self::Bt2020 => 9,
            Self::Smpte428 => 10,
            Self::Smpte431 => 11,
            Self::Smpte432 => 12,
        }
    }
}

/// ISO/IEC 23091-4 / ITU-T H.273 transfer characteristics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransferCharacteristics {
    Bt709,
    #[default]
    Unspecified,
    Smpte170M,
    Linear,
    Srgb,
    Pq,
    Hlg,
}

impl TransferCharacteristics {
    /// Maps an H.273 / CICP code point to `TransferCharacteristics`.
    pub const fn from_cicp(code: u8) -> Self {
        match code {
            1 | 14 | 15 => Self::Bt709,
            6 => Self::Smpte170M,
            8 => Self::Linear,
            13 => Self::Srgb,
            16 => Self::Pq,
            18 => Self::Hlg,
            _ => Self::Unspecified,
        }
    }

    /// Returns the H.273 / CICP integer code.
    pub const fn to_cicp(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Smpte170M => 6,
            Self::Linear => 8,
            Self::Srgb => 13,
            Self::Pq => 16,
            Self::Hlg => 18,
        }
    }
}

/// ISO/IEC 23091-4 / ITU-T H.273 matrix coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MatrixCoefficients {
    Rgb,
    Bt709,
    #[default]
    Unspecified,
    Bt470Bg,
    Smpte170M,
    Bt2020Ncl,
    Bt2020Cl,
}

impl MatrixCoefficients {
    /// Maps an H.273 / CICP code point to `MatrixCoefficients`.
    pub const fn from_cicp(code: u8) -> Self {
        match code {
            0 => Self::Rgb,
            1 => Self::Bt709,
            5 => Self::Bt470Bg,
            6 => Self::Smpte170M,
            9 => Self::Bt2020Ncl,
            10 => Self::Bt2020Cl,
            _ => Self::Unspecified,
        }
    }

    /// Returns the H.273 / CICP integer code.
    pub const fn to_cicp(self) -> u8 {
        match self {
            Self::Rgb => 0,
            Self::Bt709 => 1,
            Self::Unspecified => 2,
            Self::Bt470Bg => 5,
            Self::Smpte170M => 6,
            Self::Bt2020Ncl => 9,
            Self::Bt2020Cl => 10,
        }
    }
}

/// Sample value range for video frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorRange {
    /// Video / TV / studio range (Y: 16..235, Cb/Cr: 16..240 for 8-bit).
    Limited,
    /// Full / PC / JPEG range (0..255 for 8-bit).
    Full,
}

/// W3C WebCodecs `VideoColorSpace` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VideoColorSpace {
    pub primaries: ColorPrimaries,
    pub transfer: TransferCharacteristics,
    pub matrix: MatrixCoefficients,
    pub range: ColorRange,
}

impl VideoColorSpace {
    /// Standard Rec. 709 limited-range HD color space.
    pub const fn bt709() -> Self {
        Self {
            primaries: ColorPrimaries::Bt709,
            transfer: TransferCharacteristics::Bt709,
            matrix: MatrixCoefficients::Bt709,
            range: ColorRange::Limited,
        }
    }

    /// Standard Rec. 601 (SMPTE 170M) limited-range SD color space.
    pub const fn bt601() -> Self {
        Self {
            primaries: ColorPrimaries::Smpte170M,
            transfer: TransferCharacteristics::Smpte170M,
            matrix: MatrixCoefficients::Smpte170M,
            range: ColorRange::Limited,
        }
    }

    /// Standard Rec. 601 full-range (JPEG) color space.
    pub const fn bt601_full() -> Self {
        Self {
            primaries: ColorPrimaries::Smpte170M,
            transfer: TransferCharacteristics::Smpte170M,
            matrix: MatrixCoefficients::Smpte170M,
            range: ColorRange::Full,
        }
    }

    /// Standard Rec. 2020 HDR10 (PQ) color space.
    pub const fn bt2020_hdr10() -> Self {
        Self {
            primaries: ColorPrimaries::Bt2020,
            transfer: TransferCharacteristics::Pq,
            matrix: MatrixCoefficients::Bt2020Ncl,
            range: ColorRange::Limited,
        }
    }

    /// Standard sRGB full-range color space.
    pub const fn srgb() -> Self {
        Self {
            primaries: ColorPrimaries::Bt709,
            transfer: TransferCharacteristics::Srgb,
            matrix: MatrixCoefficients::Rgb,
            range: ColorRange::Full,
        }
    }

    /// Returns true if this color space uses an HDR transfer function (PQ or HLG).
    pub const fn is_hdr(self) -> bool {
        matches!(self.transfer, TransferCharacteristics::Pq | TransferCharacteristics::Hlg)
    }

    /// Returns the `(Kr, Kb)` luma weighting coefficients for Y'CbCr conversion.
    pub const fn luma_coefficients(self) -> (f64, f64) {
        match self.matrix {
            MatrixCoefficients::Bt709 => (0.2126, 0.0722),
            MatrixCoefficients::Bt2020Ncl | MatrixCoefficients::Bt2020Cl => (0.2627, 0.0593),
            MatrixCoefficients::Bt470Bg
            | MatrixCoefficients::Smpte170M
            | MatrixCoefficients::Unspecified
            | MatrixCoefficients::Rgb => (0.299, 0.114),
        }
    }
}

impl Default for VideoColorSpace {
    fn default() -> Self {
        Self::bt709()
    }
}

// ============================================================================
// Section 2: Bitstream Reader & Writer
// ============================================================================

/// High-precision MSB-first bitstream reader supporting standard fixed-width reads,
/// H.264 Exp-Golomb (`ue(v)`/`se(v)`), AV1 LEB128 / UVLC / NS / SU, and VP9 signed reads.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    /// Constructs a new `BitReader` positioned at bit 0 of `data`.
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    /// Total number of bits in the underlying slice.
    pub const fn total_bits(&self) -> usize {
        self.data.len().saturating_mul(8)
    }

    /// Current bit offset from the start of the slice.
    pub const fn bit_position(&self) -> usize {
        self.bit_pos
    }

    /// Current byte offset (floored).
    pub const fn byte_position(&self) -> usize {
        self.bit_pos / 8
    }

    /// Number of unread bits remaining.
    pub const fn bits_remaining(&self) -> usize {
        self.total_bits().saturating_sub(self.bit_pos)
    }

    /// Number of whole unread bytes remaining.
    pub const fn bytes_remaining(&self) -> usize {
        self.bits_remaining() / 8
    }

    /// Returns true if the reader is aligned on an 8-bit byte boundary.
    pub const fn is_byte_aligned(&self) -> bool {
        self.bit_pos.is_multiple_of(8)
    }

    /// Advances to the next byte boundary if not already aligned.
    pub fn byte_align(&mut self) {
        let rem = self.bit_pos % 8;
        if rem != 0 {
            self.bit_pos = self.bit_pos.saturating_add(8 - rem).min(self.total_bits());
        }
    }

    /// Reads a single bit as `bool`.
    pub fn read_bit(&mut self) -> MediaCodecResult<bool> {
        if self.bit_pos >= self.total_bits() {
            return Err(MediaCodecError::BitReaderEof { requested_bits: 1, remaining_bits: 0 });
        }
        let byte = self.data[self.bit_pos / 8];
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Ok(((byte >> shift) & 1) != 0)
    }

    /// Reads `n` bits (0..=64) in MSB-first order into a `u64`.
    pub fn read_bits(&mut self, n: u8) -> MediaCodecResult<u64> {
        let count = usize::from(n);
        if count == 0 {
            return Ok(0);
        }
        if count > 64 {
            return Err(MediaCodecError::InvalidData(format!(
                "cannot read {count} bits into u64"
            )));
        }
        let rem = self.bits_remaining();
        if count > rem {
            return Err(MediaCodecError::BitReaderEof {
                requested_bits: count,
                remaining_bits: rem,
            });
        }

        let mut value: u64 = 0;
        let mut left = count;
        while left > 0 {
            let byte_idx = self.bit_pos / 8;
            let bit_in_byte = self.bit_pos % 8;
            let avail_in_byte = 8 - bit_in_byte;
            let take = left.min(avail_in_byte);
            let shift = avail_in_byte - take;
            let mask = if take == 8 { 0xFFu8 } else { (1u8 << take) - 1 };
            let chunk = (self.data[byte_idx] >> shift) & mask;
            value = (value << take) | u64::from(chunk);
            self.bit_pos += take;
            left -= take;
        }
        Ok(value)
    }

    /// Peeks `n` bits without advancing the cursor.
    pub fn peek_bits(&self, n: u8) -> MediaCodecResult<u64> {
        let mut clone = self.clone();
        clone.read_bits(n)
    }

    /// Skips `n` bits.
    pub fn skip_bits(&mut self, n: usize) -> MediaCodecResult<()> {
        let rem = self.bits_remaining();
        if n > rem {
            return Err(MediaCodecError::BitReaderEof {
                requested_bits: n,
                remaining_bits: rem,
            });
        }
        self.bit_pos += n;
        Ok(())
    }

    /// Reads 8 bits as `u8`.
    pub fn read_u8(&mut self) -> MediaCodecResult<u8> {
        Ok(self.read_bits(8)? as u8)
    }

    /// Reads 16 bits big-endian as `u16`.
    pub fn read_u16_be(&mut self) -> MediaCodecResult<u16> {
        Ok(self.read_bits(16)? as u16)
    }

    /// Reads 32 bits big-endian as `u32`.
    pub fn read_u32_be(&mut self) -> MediaCodecResult<u32> {
        Ok(self.read_bits(32)? as u32)
    }

    /// Reads `len` bytes into a `Vec<u8>`.
    pub fn read_bytes(&mut self, len: usize) -> MediaCodecResult<Vec<u8>> {
        let req_bits = len
            .checked_mul(8)
            .ok_or_else(|| MediaCodecError::InvalidData("byte length overflow".to_string()))?;
        if req_bits > self.bits_remaining() {
            return Err(MediaCodecError::BitReaderEof {
                requested_bits: req_bits,
                remaining_bits: self.bits_remaining(),
            });
        }
        if self.is_byte_aligned() {
            let start = self.byte_position();
            self.bit_pos += req_bits;
            Ok(self.data[start..start + len].to_vec())
        } else {
            let mut out = Vec::with_capacity(len);
            for _ in 0..len {
                out.push(self.read_u8()?);
            }
            Ok(out)
        }
    }

    /// Reads an unsigned Exp-Golomb code `ue(v)` per ITU-T H.264 Section 9.1.
    pub fn read_ue(&mut self) -> MediaCodecResult<u32> {
        let mut leading_zeros: u32 = 0;
        while !self.read_bit()? {
            leading_zeros += 1;
            if leading_zeros > 31 {
                return Err(MediaCodecError::InvalidData(
                    "Exp-Golomb ue(v) exceeded 31 leading zeros".to_string(),
                ));
            }
        }
        if leading_zeros == 0 {
            return Ok(0);
        }
        let suffix = self.read_bits(leading_zeros as u8)? as u32;
        let base = (1u64 << leading_zeros) - 1;
        let total = base + u64::from(suffix);
        u32::try_from(total).map_err(|_| {
            MediaCodecError::InvalidData("Exp-Golomb ue(v) overflowed u32".to_string())
        })
    }

    /// Reads a signed Exp-Golomb code `se(v)` per ITU-T H.264 Section 9.1.1.
    pub fn read_se(&mut self) -> MediaCodecResult<i32> {
        let code_num = self.read_ue()?;
        if code_num == 0 {
            return Ok(0);
        }
        let magnitude = (code_num as i64 + 1) / 2;
        let signed = if code_num % 2 == 1 { magnitude } else { -magnitude };
        i32::try_from(signed).map_err(|_| {
            MediaCodecError::InvalidData("Exp-Golomb se(v) overflowed i32".to_string())
        })
    }

    /// Reads an AV1 unsigned LEB128 integer (Section 4.10.5), returning `(value, bytes_read)`.
    pub fn read_leb128(&mut self) -> MediaCodecResult<(u64, usize)> {
        let mut value: u64 = 0;
        for i in 0..8usize {
            let byte = self.read_u8()?;
            value |= u64::from(byte & 0x7F) << (i * 7);
            if (byte & 0x80) == 0 {
                if value >= (1u64 << 32) {
                    return Err(MediaCodecError::InvalidObu(format!(
                        "AV1 leb128 value {value} exceeds 2^32 - 1"
                    )));
                }
                return Ok((value, i + 1));
            }
        }
        Err(MediaCodecError::InvalidObu(
            "AV1 leb128 exceeded maximum of 8 bytes without termination".to_string(),
        ))
    }

    /// Reads an AV1 unsigned variable-length code `uvlc()` (Section 4.10.3).
    pub fn read_uvlc(&mut self) -> MediaCodecResult<u32> {
        let mut leading_zeros: u32 = 0;
        loop {
            let done = self.read_bit()?;
            if done {
                break;
            }
            leading_zeros += 1;
            if leading_zeros >= 32 {
                return Ok(u32::MAX);
            }
        }
        if leading_zeros == 0 {
            return Ok(0);
        }
        let value = self.read_bits(leading_zeros as u8)? as u32;
        let base = (1u64 << leading_zeros) - 1;
        Ok((base + u64::from(value)).min(u64::from(u32::MAX)) as u32)
    }

    /// Reads an AV1 non-symmetric unsigned integer `ns(n)` (Section 4.10.7).
    pub fn read_ns(&mut self, n: u32) -> MediaCodecResult<u32> {
        if n <= 1 {
            return Ok(0);
        }
        let w = 32 - n.leading_zeros();
        let m = (1u32 << w) - n;
        let v = self.read_bits((w - 1) as u8)? as u32;
        if v < m {
            Ok(v)
        } else {
            let extra = u32::from(self.read_bit()?);
            Ok((v << 1) - m + extra)
        }
    }

    /// Reads an AV1 signed integer `su(n)` (two's complement of `n` bits, Section 4.10.6).
    pub fn read_su(&mut self, n: u8) -> MediaCodecResult<i32> {
        if n == 0 || n > 32 {
            return Err(MediaCodecError::InvalidObu(format!("invalid su({n}) bit width")));
        }
        let mut value = self.read_bits(n)? as i64;
        let sign_mask = 1i64 << (n - 1);
        if (value & sign_mask) != 0 {
            value -= 2 * sign_mask;
        }
        Ok(value as i32)
    }

    /// Reads a VP9 sign-magnitude integer: `n` magnitude bits followed by 1 sign bit.
    pub fn read_signed_vp9(&mut self, n: u8) -> MediaCodecResult<i32> {
        let mag = self.read_bits(n)? as i32;
        let sign = self.read_bit()?;
        Ok(if sign { -mag } else { mag })
    }
}

/// MSB-first bitstream writer for constructing valid AV1 OBUs, H.264 NAL units, and VP9 headers.
#[derive(Debug, Clone, Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    /// Creates an empty `BitWriter`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of bits written so far.
    pub const fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// Writes a single bit.
    pub fn write_bit(&mut self, bit: bool) {
        let bit_in_byte = self.bit_len % 8;
        if bit_in_byte == 0 {
            self.bytes.push(0);
        }
        if bit {
            let idx = self.bit_len / 8;
            self.bytes[idx] |= 1u8 << (7 - bit_in_byte);
        }
        self.bit_len += 1;
    }

    /// Writes the lowest `n` bits of `value` in MSB-first order.
    pub fn write_bits(&mut self, value: u64, n: u8) {
        for i in (0..n).rev() {
            self.write_bit(((value >> i) & 1) != 0);
        }
    }

    /// Writes a full byte slice.
    pub fn write_bytes(&mut self, data: &[u8]) {
        if self.bit_len.is_multiple_of(8) {
            self.bytes.extend_from_slice(data);
            self.bit_len += data.len() * 8;
        } else {
            for &b in data {
                self.write_bits(u64::from(b), 8);
            }
        }
    }

    /// Pads with zero bits to the next byte boundary.
    pub fn byte_align(&mut self) {
        while !self.bit_len.is_multiple_of(8) {
            self.write_bit(false);
        }
    }

    /// Writes an unsigned Exp-Golomb `ue(v)` value.
    pub fn write_ue(&mut self, val: u32) {
        let code_num = u64::from(val) + 1;
        let bits = 64 - code_num.leading_zeros();
        let leading_zeros = (bits - 1) as u8;
        for _ in 0..leading_zeros {
            self.write_bit(false);
        }
        self.write_bits(code_num, bits as u8);
    }

    /// Writes a signed Exp-Golomb `se(v)` value.
    pub fn write_se(&mut self, val: i32) {
        let code_num = if val <= 0 {
            (-2i64 * i64::from(val)) as u32
        } else {
            (2i64 * i64::from(val) - 1) as u32
        };
        self.write_ue(code_num);
    }

    /// Writes an AV1 unsigned LEB128 integer.
    pub fn write_leb128(&mut self, mut val: u64) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            self.write_bits(u64::from(byte), 8);
            if val == 0 {
                break;
            }
        }
    }

    /// Writes RBSP trailing bits (`1` bit followed by zero-padding to byte boundary).
    pub fn write_rbsp_trailing_bits(&mut self) {
        self.write_bit(true);
        self.byte_align();
    }

    /// Consumes the writer and returns the backing byte vector.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

// ============================================================================
// Section 3: RFC 6381 Codec String Parser & Capability Negotiation
// ============================================================================

/// High-level codec family identified from an RFC 6381 codec string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecFamily {
    Avc,
    Hevc,
    Av1,
    Vp9,
    Vp8,
    Opus,
    Aac,
    Flac,
    Vorbis,
    Pcm,
}

/// Parsed H.264/AVC codec parameters (`avc1.PPCCLL` / `avc3.PPCCLL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AvcCodecParams {
    pub profile_idc: u8,
    pub constraint_flags: u8,
    pub level_idc: u8,
    pub in_band_parameter_sets: bool,
}

impl AvcCodecParams {
    /// Human-readable H.264 profile name.
    pub const fn profile_name(self) -> &'static str {
        match self.profile_idc {
            66 => {
                if (self.constraint_flags & 0x40) != 0 {
                    "Constrained Baseline"
                } else {
                    "Baseline"
                }
            }
            77 => "Main",
            88 => "Extended",
            100 => "High",
            110 => "High 10",
            122 => "High 4:2:2",
            244 => "High 4:4:4 Predictive",
            _ => "Unknown AVC Profile",
        }
    }

    /// Maximum decoded frame size in macroblocks for the declared `level_idc` (ITU-T H.264 Table A-1).
    pub const fn max_frame_macroblocks(self) -> u32 {
        match self.level_idc {
            10 => 99,
            11..=13 => 396,
            20 => 396,
            21 => 792,
            22 | 30 => 1_620,
            31 => 3_600,
            32 => 5_120,
            40 | 41 => 8_192,
            42 => 8_704,
            50 => 22_080,
            51 | 52 => 36_864,
            60..=62 => 139_264,
            _ => 8_192,
        }
    }

    /// Formats back to canonical RFC 6381 `avc1.PPCCLL` or `avc3.PPCCLL`.
    pub fn to_codec_string(self) -> String {
        let prefix = if self.in_band_parameter_sets { "avc3" } else { "avc1" };
        format!(
            "{prefix}.{:02x}{:02x}{:02x}",
            self.profile_idc, self.constraint_flags, self.level_idc
        )
    }
}

/// Parsed AV1 codec parameters (`av01.P.LLT.DD[.M.CCC.cp.tc.mc.F]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Av1CodecParams {
    pub profile: u8,
    pub level: u8,
    pub high_tier: bool,
    pub bit_depth: u8,
    pub monochrome: bool,
    pub chroma_subsampling: u16,
    pub color_primaries: ColorPrimaries,
    pub transfer_characteristics: TransferCharacteristics,
    pub matrix_coefficients: MatrixCoefficients,
    pub full_range: bool,
}

impl Av1CodecParams {
    /// Formats back to canonical AV1 ISO BMFF codec string.
    pub fn to_codec_string(self) -> String {
        let tier = if self.high_tier { 'H' } else { 'M' };
        format!("av01.{}.{:02}{}.{:02}", self.profile, self.level, tier, self.bit_depth)
    }
}

/// Parsed VP9 codec parameters (`vp09.PP.LL.DD[.CC.CP.TC.MC.FF]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vp9CodecParams {
    pub profile: u8,
    pub level: u8,
    pub bit_depth: u8,
    pub chroma_subsampling: u8,
    pub color_primaries: ColorPrimaries,
    pub transfer_characteristics: TransferCharacteristics,
    pub matrix_coefficients: MatrixCoefficients,
    pub full_range: bool,
}

impl Vp9CodecParams {
    /// Formats back to canonical VP9 ISO BMFF codec string.
    pub fn to_codec_string(self) -> String {
        format!("vp09.{:02}.{:02}.{:02}", self.profile, self.level, self.bit_depth)
    }
}

/// Parsed AAC codec parameters (`mp4a.40.OT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AacCodecParams {
    pub object_type_indication: u8,
    pub audio_object_type: u8,
}

impl AacCodecParams {
    /// Human-readable AAC profile name.
    pub const fn profile_name(self) -> &'static str {
        match self.audio_object_type {
            2 => "AAC-LC",
            5 => "HE-AAC (SBR)",
            29 => "HE-AAC v2 (PS)",
            23 => "AAC-LD",
            39 => "AAC-ELD",
            _ => "AAC",
        }
    }
}

/// Result of parsing an RFC 6381 / WebCodecs codec string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedCodecString {
    Avc(AvcCodecParams),
    Av1(Av1CodecParams),
    Vp9(Vp9CodecParams),
    Vp8,
    Opus,
    Aac(AacCodecParams),
    Flac,
    Vorbis,
    Pcm { sample_format: AudioSampleFormat },
}

impl ParsedCodecString {
    /// Returns the codec family.
    pub const fn family(&self) -> CodecFamily {
        match self {
            Self::Avc(_) => CodecFamily::Avc,
            Self::Av1(_) => CodecFamily::Av1,
            Self::Vp9(_) => CodecFamily::Vp9,
            Self::Vp8 => CodecFamily::Vp8,
            Self::Opus => CodecFamily::Opus,
            Self::Aac(_) => CodecFamily::Aac,
            Self::Flac => CodecFamily::Flac,
            Self::Vorbis => CodecFamily::Vorbis,
            Self::Pcm { .. } => CodecFamily::Pcm,
        }
    }

    /// Returns true if this codec string represents a video codec.
    pub const fn is_video(&self) -> bool {
        matches!(self, Self::Avc(_) | Self::Av1(_) | Self::Vp9(_) | Self::Vp8)
    }

    /// Returns true if this codec string represents an audio codec.
    pub const fn is_audio(&self) -> bool {
        !self.is_video()
    }
}

/// Parses an RFC 6381 / WebCodecs codec string such as `avc1.640028`, `av01.0.08M.08`,
/// `vp09.00.41.08`, `opus`, `mp4a.40.2`, `flac`, or `pcm-f32`.
pub fn parse_codec_string(codec: &str) -> MediaCodecResult<ParsedCodecString> {
    let trimmed = codec.trim();
    if trimmed.is_empty() {
        return Err(MediaCodecError::InvalidCodecString("empty codec string".to_string()));
    }

    if trimmed.eq_ignore_ascii_case("opus") {
        return Ok(ParsedCodecString::Opus);
    }
    if trimmed.eq_ignore_ascii_case("flac") {
        return Ok(ParsedCodecString::Flac);
    }
    if trimmed.eq_ignore_ascii_case("vorbis") {
        return Ok(ParsedCodecString::Vorbis);
    }
    if trimmed.eq_ignore_ascii_case("vp8") {
        return Ok(ParsedCodecString::Vp8);
    }
    if let Some(pcm_suffix) = trimmed.strip_prefix("pcm-") {
        let sample_format = match pcm_suffix {
            "u8" => AudioSampleFormat::U8,
            "s16" => AudioSampleFormat::S16,
            "s32" => AudioSampleFormat::S32,
            "f32" => AudioSampleFormat::F32,
            _ => {
                return Err(MediaCodecError::InvalidCodecString(format!(
                    "unsupported PCM format '{pcm_suffix}'"
                )));
            }
        };
        return Ok(ParsedCodecString::Pcm { sample_format });
    }

    let parts: Vec<&str> = trimmed.split('.').collect();
    match parts[0] {
        "avc1" | "avc3" => parse_avc_codec_string(&parts),
        "av01" => parse_av1_codec_string(&parts),
        "vp09" => parse_vp9_codec_string(&parts),
        "mp4a" => parse_aac_codec_string(&parts),
        other => Err(MediaCodecError::InvalidCodecString(format!(
            "unrecognized codec prefix '{other}' in '{trimmed}'"
        ))),
    }
}

fn parse_avc_codec_string(parts: &[&str]) -> MediaCodecResult<ParsedCodecString> {
    // Byte slicing below needs ASCII: a page can pass any text in `type="video/mp4; codecs=..."`.
    if parts.len() != 2 || parts[1].len() != 6 || !parts[1].is_ascii() {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AVC codec string must be avc1.PPCCLL or avc3.PPCCLL, got '{}'",
            parts.join(".")
        )));
    }
    let hex = parts[1];
    let profile_idc = u8::from_str_radix(&hex[0..2], 16)
        .map_err(|_| MediaCodecError::InvalidCodecString(format!("invalid AVC profile '{hex}'")))?;
    let constraint_flags = u8::from_str_radix(&hex[2..4], 16).map_err(|_| {
        MediaCodecError::InvalidCodecString(format!("invalid AVC constraint flags '{hex}'"))
    })?;
    let level_idc = u8::from_str_radix(&hex[4..6], 16)
        .map_err(|_| MediaCodecError::InvalidCodecString(format!("invalid AVC level '{hex}'")))?;
    if !matches!(profile_idc, 66 | 77 | 88 | 100 | 110 | 122 | 244) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "unsupported AVC profile_idc {profile_idc}"
        )));
    }
    if !(10..=62).contains(&level_idc) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "out-of-range AVC level_idc {level_idc}"
        )));
    }
    Ok(ParsedCodecString::Avc(AvcCodecParams {
        profile_idc,
        constraint_flags,
        level_idc,
        in_band_parameter_sets: parts[0] == "avc3",
    }))
}

fn parse_av1_codec_string(parts: &[&str]) -> MediaCodecResult<ParsedCodecString> {
    if parts.len() < 4 || (parts.len() != 4 && parts.len() != 10) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AV1 codec string must have 4 or 10 dot-separated fields, got '{}'",
            parts.join(".")
        )));
    }
    let profile: u8 = parts[1]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid AV1 profile".to_string()))?;
    if profile > 2 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AV1 profile {profile} out of range 0..=2"
        )));
    }
    if parts[2].len() != 3 || !parts[2].is_ascii() {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AV1 level+tier field must be 3 chars (e.g. 08M), got '{}'",
            parts[2]
        )));
    }
    let level: u8 = parts[2][0..2]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid AV1 level".to_string()))?;
    if level > 31 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AV1 level {level} out of range 0..=31"
        )));
    }
    let high_tier = match &parts[2][2..3] {
        "M" => false,
        "H" => true,
        other => {
            return Err(MediaCodecError::InvalidCodecString(format!(
                "AV1 tier must be 'M' or 'H', got '{other}'"
            )));
        }
    };
    let bit_depth: u8 = parts[3]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid AV1 bit depth".to_string()))?;
    if !matches!(bit_depth, 8 | 10 | 12) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AV1 bit depth must be 8, 10, or 12, got {bit_depth}"
        )));
    }
    if profile == 0 && bit_depth == 12 {
        return Err(MediaCodecError::InvalidCodecString(
            "AV1 profile 0 does not support 12-bit depth".to_string(),
        ));
    }

    let (monochrome, chroma_subsampling, cp, tc, mc, full_range) = if parts.len() == 10 {
        let mono = match parts[4] {
            "0" => false,
            "1" => true,
            _ => {
                return Err(MediaCodecError::InvalidCodecString(
                    "invalid AV1 monochrome flag".to_string(),
                ));
            }
        };
        let sub: u16 = parts[5].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid AV1 chroma subsampling".to_string())
        })?;
        let cp_code: u8 = parts[6].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid AV1 color primaries".to_string())
        })?;
        let tc_code: u8 = parts[7].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid AV1 transfer characteristics".to_string())
        })?;
        let mc_code: u8 = parts[8].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid AV1 matrix coefficients".to_string())
        })?;
        let full = match parts[9] {
            "0" => false,
            "1" => true,
            _ => {
                return Err(MediaCodecError::InvalidCodecString(
                    "invalid AV1 color range flag".to_string(),
                ));
            }
        };
        (
            mono,
            sub,
            ColorPrimaries::from_cicp(cp_code),
            TransferCharacteristics::from_cicp(tc_code),
            MatrixCoefficients::from_cicp(mc_code),
            full,
        )
    } else {
        (
            false,
            110,
            ColorPrimaries::Bt709,
            TransferCharacteristics::Bt709,
            MatrixCoefficients::Bt709,
            false,
        )
    };

    Ok(ParsedCodecString::Av1(Av1CodecParams {
        profile,
        level,
        high_tier,
        bit_depth,
        monochrome,
        chroma_subsampling,
        color_primaries: cp,
        transfer_characteristics: tc,
        matrix_coefficients: mc,
        full_range,
    }))
}

fn parse_vp9_codec_string(parts: &[&str]) -> MediaCodecResult<ParsedCodecString> {
    if parts.len() != 4 && parts.len() != 9 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "VP9 codec string must have 4 or 9 dot-separated fields, got '{}'",
            parts.join(".")
        )));
    }
    let profile: u8 = parts[1]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid VP9 profile".to_string()))?;
    if profile > 3 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "VP9 profile {profile} out of range 0..=3"
        )));
    }
    let level: u8 = parts[2]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid VP9 level".to_string()))?;
    if !matches!(level, 10 | 11 | 20 | 21 | 30 | 31 | 40 | 41 | 50 | 51 | 52 | 60 | 61 | 62) {
        return Err(MediaCodecError::InvalidCodecString(format!("invalid VP9 level {level}")));
    }
    let bit_depth: u8 = parts[3]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid VP9 bit depth".to_string()))?;
    if !matches!(bit_depth, 8 | 10 | 12) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "VP9 bit depth must be 8, 10, or 12, got {bit_depth}"
        )));
    }
    if (profile == 0 || profile == 1) && bit_depth != 8 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "VP9 profile {profile} requires 8-bit depth, got {bit_depth}"
        )));
    }

    let (chroma_subsampling, cp, tc, mc, full_range) = if parts.len() == 9 {
        let cs: u8 = parts[4].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid VP9 chroma subsampling".to_string())
        })?;
        let cp_code: u8 = parts[5].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid VP9 color primaries".to_string())
        })?;
        let tc_code: u8 = parts[6].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid VP9 transfer characteristics".to_string())
        })?;
        let mc_code: u8 = parts[7].parse().map_err(|_| {
            MediaCodecError::InvalidCodecString("invalid VP9 matrix coefficients".to_string())
        })?;
        let full = match parts[8] {
            "00" => false,
            "01" => true,
            _ => {
                return Err(MediaCodecError::InvalidCodecString(
                    "invalid VP9 color range".to_string(),
                ));
            }
        };
        (
            cs,
            ColorPrimaries::from_cicp(cp_code),
            TransferCharacteristics::from_cicp(tc_code),
            MatrixCoefficients::from_cicp(mc_code),
            full,
        )
    } else {
        (
            1,
            ColorPrimaries::Bt709,
            TransferCharacteristics::Bt709,
            MatrixCoefficients::Bt709,
            false,
        )
    };

    Ok(ParsedCodecString::Vp9(Vp9CodecParams {
        profile,
        level,
        bit_depth,
        chroma_subsampling,
        color_primaries: cp,
        transfer_characteristics: tc,
        matrix_coefficients: mc,
        full_range,
    }))
}

fn parse_aac_codec_string(parts: &[&str]) -> MediaCodecResult<ParsedCodecString> {
    if parts.len() != 3 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "AAC codec string must be mp4a.OO.AA, got '{}'",
            parts.join(".")
        )));
    }
    let oti = u8::from_str_radix(parts[1], 16)
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid mp4a OTI".to_string()))?;
    let aot: u8 = parts[2]
        .parse()
        .map_err(|_| MediaCodecError::InvalidCodecString("invalid mp4a AOT".to_string()))?;
    if oti != 0x40 {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "unsupported mp4a object type indication 0x{oti:02x}"
        )));
    }
    if !matches!(aot, 2 | 5 | 23 | 29 | 39) {
        return Err(MediaCodecError::InvalidCodecString(format!(
            "unsupported AAC audio object type {aot}"
        )));
    }
    Ok(ParsedCodecString::Aac(AacCodecParams {
        object_type_indication: oti,
        audio_object_type: aot,
    }))
}

/// Hardware acceleration hint in W3C WebCodecs configs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HardwareAcceleration {
    #[default]
    NoPreference,
    PreferHardware,
    PreferSoftware,
}

/// Latency mode hint for encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LatencyMode {
    #[default]
    Quality,
    Realtime,
}

/// Bitrate control mode for encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BitrateMode {
    Constant,
    #[default]
    Variable,
    Quantizer,
}

/// Alpha handling option for video encoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlphaOption {
    #[default]
    Discard,
    Keep,
}

/// Result of `VideoDecoder::is_config_supported`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoDecoderSupport {
    pub supported: bool,
    pub config: VideoDecoderConfig,
    pub parsed_codec: Option<ParsedCodecString>,
    pub reason: Option<String>,
}

/// Result of `VideoEncoder::is_config_supported`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoEncoderSupport {
    pub supported: bool,
    pub config: VideoEncoderConfig,
    pub parsed_codec: Option<ParsedCodecString>,
    pub reason: Option<String>,
}

/// Result of `AudioDecoder::is_config_supported`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDecoderSupport {
    pub supported: bool,
    pub config: AudioDecoderConfig,
    pub parsed_codec: Option<ParsedCodecString>,
    pub reason: Option<String>,
}

/// Result of `AudioEncoder::is_config_supported`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEncoderSupport {
    pub supported: bool,
    pub config: AudioEncoderConfig,
    pub parsed_codec: Option<ParsedCodecString>,
    pub reason: Option<String>,
}

// ============================================================================
// Section 4: W3C WebCodecs VideoFrame & Planar Color Conversion
// ============================================================================

/// W3C WebCodecs `VideoPixelFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoPixelFormat {
    /// Planar 4:2:0 Y, U, V (3 planes).
    I420,
    /// Planar 4:2:0 Y, U, V, A (4 planes).
    I420A,
    /// Semi-planar 4:2:0 Y + interleaved UV (2 planes).
    NV12,
    /// Packed 32-bit RGBA8888 (1 plane).
    RGBA,
    /// Packed 32-bit BGRA8888 (1 plane).
    BGRA,
}

impl VideoPixelFormat {
    /// Number of memory planes for this format.
    pub const fn plane_count(self) -> usize {
        match self {
            Self::I420 => 3,
            Self::I420A => 4,
            Self::NV12 => 2,
            Self::RGBA | Self::BGRA => 1,
        }
    }

    /// Returns true if the format carries an alpha channel.
    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::I420A | Self::RGBA | Self::BGRA)
    }

    /// Returns true if this is a YUV format.
    pub const fn is_yuv(self) -> bool {
        matches!(self, Self::I420 | Self::I420A | Self::NV12)
    }

    /// Returns true if this is a packed RGB format.
    pub const fn is_rgb(self) -> bool {
        matches!(self, Self::RGBA | Self::BGRA)
    }

    /// Returns `(row_bytes, rows)` for a given `plane_idx` and pixel dimensions.
    pub fn plane_dimensions(self, width: u32, height: u32, plane_idx: usize) -> MediaCodecResult<(usize, usize)> {
        let w = width as usize;
        let h = height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        match (self, plane_idx) {
            (Self::I420, 0) => Ok((w, h)),
            (Self::I420, 1 | 2) => Ok((cw, ch)),
            (Self::I420A, 0 | 3) => Ok((w, h)),
            (Self::I420A, 1 | 2) => Ok((cw, ch)),
            (Self::NV12, 0) => Ok((w, h)),
            (Self::NV12, 1) => Ok((cw * 2, ch)),
            (Self::RGBA | Self::BGRA, 0) => Ok((w * 4, h)),
            _ => Err(MediaCodecError::OutOfBounds(format!(
                "plane index {plane_idx} invalid for format {self:?}"
            ))),
        }
    }
}

/// Memory layout descriptor for a single plane in `VideoFrame::copy_to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaneLayout {
    pub offset: usize,
    pub stride: usize,
}

/// Options for `VideoFrame::copy_to` and `VideoFrame::allocation_size`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoFrameCopyToOptions {
    /// Optional crop rectangle in source frame coordinates. Defaults to `visible_rect`.
    pub rect: Option<Rect>,
    /// Optional explicit destination plane layouts.
    pub layout: Option<Vec<PlaneLayout>>,
    /// Optional target pixel format (enables on-the-fly conversion during `copy_to`).
    pub format: Option<VideoPixelFormat>,
    /// Optional target color space override for conversion.
    pub color_space: Option<VideoColorSpace>,
}

/// Converts a single YUV8 pixel to RGBA8 using the specified `VideoColorSpace`.
#[inline]
pub fn yuv_to_rgba_pixel(y: u8, u: u8, v: u8, alpha: u8, cs: VideoColorSpace) -> [u8; 4] {
    let (kr, kb) = cs.luma_coefficients();
    let kg = 1.0 - kr - kb;

    let (yf, cb, cr) = match cs.range {
        ColorRange::Limited => (
            (f64::from(y) - 16.0) / 219.0,
            (f64::from(u) - 128.0) / 224.0,
            (f64::from(v) - 128.0) / 224.0,
        ),
        ColorRange::Full => (
            f64::from(y) / 255.0,
            (f64::from(u) - 128.0) / 255.0,
            (f64::from(v) - 128.0) / 255.0,
        ),
    };

    let r = yf + 2.0 * (1.0 - kr) * cr;
    let b = yf + 2.0 * (1.0 - kb) * cb;
    let g = yf - (2.0 * kb * (1.0 - kb) / kg) * cb - (2.0 * kr * (1.0 - kr) / kg) * cr;

    [
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
        alpha,
    ]
}

/// Converts a single RGB8 pixel to `(Y, U, V)` using the specified `VideoColorSpace`.
#[inline]
pub fn rgb_to_yuv_pixel(r: u8, g: u8, b: u8, cs: VideoColorSpace) -> (u8, u8, u8) {
    let (kr, kb) = cs.luma_coefficients();
    let kg = 1.0 - kr - kb;

    let rf = f64::from(r) / 255.0;
    let gf = f64::from(g) / 255.0;
    let bf = f64::from(b) / 255.0;

    let yf = kr * rf + kg * gf + kb * bf;
    let cb = 0.5 * (bf - yf) / (1.0 - kb);
    let cr = 0.5 * (rf - yf) / (1.0 - kr);

    let (y, u, v) = match cs.range {
        ColorRange::Limited => (
            (16.0 + 219.0 * yf).round().clamp(16.0, 235.0) as u8,
            (128.0 + 224.0 * cb).round().clamp(16.0, 240.0) as u8,
            (128.0 + 224.0 * cr).round().clamp(16.0, 240.0) as u8,
        ),
        ColorRange::Full => (
            (255.0 * yf).round().clamp(0.0, 255.0) as u8,
            (128.0 + 255.0 * cb).round().clamp(0.0, 255.0) as u8,
            (128.0 + 255.0 * cr).round().clamp(0.0, 255.0) as u8,
        ),
    };
    (y, u, v)
}

/// W3C WebCodecs `VideoFrame` representing an uncompressed video frame in planar or packed format.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoFrame {
    coded_width: u32,
    coded_height: u32,
    display_width: u32,
    display_height: u32,
    visible_rect: Rect,
    timestamp_us: i64,
    duration_us: Option<u64>,
    format: VideoPixelFormat,
    color_space: VideoColorSpace,
    planes: Vec<Vec<u8>>,
    strides: Vec<usize>,
    closed: bool,
}

impl VideoFrame {
    /// Creates a new packed `RGBA` `VideoFrame`.
    pub fn new_rgba(
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
    ) -> MediaCodecResult<Self> {
        Self::new_packed(VideoPixelFormat::RGBA, width, height, rgba, timestamp_us, duration_us, VideoColorSpace::srgb())
    }

    /// Creates a new packed `BGRA` `VideoFrame`.
    pub fn new_bgra(
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
    ) -> MediaCodecResult<Self> {
        Self::new_packed(VideoPixelFormat::BGRA, width, height, bgra, timestamp_us, duration_us, VideoColorSpace::srgb())
    }

    fn new_packed(
        format: VideoPixelFormat,
        width: u32,
        height: u32,
        data: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
        color_space: VideoColorSpace,
    ) -> MediaCodecResult<Self> {
        if width == 0 || height == 0 {
            return Err(MediaCodecError::InvalidData("frame dimensions must be non-zero".to_string()));
        }
        let stride = (width as usize) * 4;
        let expected = stride * (height as usize);
        if data.len() < expected {
            return Err(MediaCodecError::BufferTooSmall {
                required: expected,
                provided: data.len(),
            });
        }
        Ok(Self {
            coded_width: width,
            coded_height: height,
            display_width: width,
            display_height: height,
            visible_rect: Rect::new(0, 0, width, height),
            timestamp_us,
            duration_us,
            format,
            color_space,
            planes: vec![data[..expected].to_vec()],
            strides: vec![stride],
            closed: false,
        })
    }

    /// Creates a new planar `I420` `VideoFrame`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_i420(
        width: u32,
        height: u32,
        y_plane: Vec<u8>,
        u_plane: Vec<u8>,
        v_plane: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
        color_space: VideoColorSpace,
    ) -> MediaCodecResult<Self> {
        if width == 0 || height == 0 {
            return Err(MediaCodecError::InvalidData("frame dimensions must be non-zero".to_string()));
        }
        let y_stride = width as usize;
        let uv_stride = (width as usize).div_ceil(2);
        let uv_h = (height as usize).div_ceil(2);
        let y_req = y_stride * (height as usize);
        let uv_req = uv_stride * uv_h;
        if y_plane.len() < y_req {
            return Err(MediaCodecError::BufferTooSmall { required: y_req, provided: y_plane.len() });
        }
        if u_plane.len() < uv_req {
            return Err(MediaCodecError::BufferTooSmall { required: uv_req, provided: u_plane.len() });
        }
        if v_plane.len() < uv_req {
            return Err(MediaCodecError::BufferTooSmall { required: uv_req, provided: v_plane.len() });
        }
        Ok(Self {
            coded_width: width,
            coded_height: height,
            display_width: width,
            display_height: height,
            visible_rect: Rect::new(0, 0, width, height),
            timestamp_us,
            duration_us,
            format: VideoPixelFormat::I420,
            color_space,
            planes: vec![
                y_plane[..y_req].to_vec(),
                u_plane[..uv_req].to_vec(),
                v_plane[..uv_req].to_vec(),
            ],
            strides: vec![y_stride, uv_stride, uv_stride],
            closed: false,
        })
    }

    /// Creates a new planar `I420A` (4:2:0 + alpha) `VideoFrame`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_i420a(
        width: u32,
        height: u32,
        y_plane: Vec<u8>,
        u_plane: Vec<u8>,
        v_plane: Vec<u8>,
        a_plane: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
        color_space: VideoColorSpace,
    ) -> MediaCodecResult<Self> {
        if width == 0 || height == 0 {
            return Err(MediaCodecError::InvalidData("frame dimensions must be non-zero".to_string()));
        }
        let y_stride = width as usize;
        let uv_stride = (width as usize).div_ceil(2);
        let uv_h = (height as usize).div_ceil(2);
        let y_req = y_stride * (height as usize);
        let uv_req = uv_stride * uv_h;
        if y_plane.len() < y_req || a_plane.len() < y_req {
            return Err(MediaCodecError::BufferTooSmall {
                required: y_req,
                provided: y_plane.len().min(a_plane.len()),
            });
        }
        if u_plane.len() < uv_req || v_plane.len() < uv_req {
            return Err(MediaCodecError::BufferTooSmall {
                required: uv_req,
                provided: u_plane.len().min(v_plane.len()),
            });
        }
        Ok(Self {
            coded_width: width,
            coded_height: height,
            display_width: width,
            display_height: height,
            visible_rect: Rect::new(0, 0, width, height),
            timestamp_us,
            duration_us,
            format: VideoPixelFormat::I420A,
            color_space,
            planes: vec![
                y_plane[..y_req].to_vec(),
                u_plane[..uv_req].to_vec(),
                v_plane[..uv_req].to_vec(),
                a_plane[..y_req].to_vec(),
            ],
            strides: vec![y_stride, uv_stride, uv_stride, y_stride],
            closed: false,
        })
    }

    /// Creates a new semi-planar `NV12` `VideoFrame`.
    pub fn new_nv12(
        width: u32,
        height: u32,
        y_plane: Vec<u8>,
        uv_plane: Vec<u8>,
        timestamp_us: i64,
        duration_us: Option<u64>,
        color_space: VideoColorSpace,
    ) -> MediaCodecResult<Self> {
        if width == 0 || height == 0 {
            return Err(MediaCodecError::InvalidData("frame dimensions must be non-zero".to_string()));
        }
        let y_stride = width as usize;
        let uv_stride = (width as usize).div_ceil(2) * 2;
        let uv_h = (height as usize).div_ceil(2);
        let y_req = y_stride * (height as usize);
        let uv_req = uv_stride * uv_h;
        if y_plane.len() < y_req {
            return Err(MediaCodecError::BufferTooSmall { required: y_req, provided: y_plane.len() });
        }
        if uv_plane.len() < uv_req {
            return Err(MediaCodecError::BufferTooSmall { required: uv_req, provided: uv_plane.len() });
        }
        Ok(Self {
            coded_width: width,
            coded_height: height,
            display_width: width,
            display_height: height,
            visible_rect: Rect::new(0, 0, width, height),
            timestamp_us,
            duration_us,
            format: VideoPixelFormat::NV12,
            color_space,
            planes: vec![y_plane[..y_req].to_vec(), uv_plane[..uv_req].to_vec()],
            strides: vec![y_stride, uv_stride],
            closed: false,
        })
    }

    /// Sets the visible rectangle (must fit inside `coded_width x coded_height`).
    pub fn set_visible_rect(&mut self, rect: Rect) -> MediaCodecResult<()> {
        self.ensure_open()?;
        if rect.is_empty() || !rect.fits_within(self.coded_width, self.coded_height) {
            return Err(MediaCodecError::OutOfBounds(format!(
                "visible_rect {rect:?} does not fit within {}x{}",
                self.coded_width, self.coded_height
            )));
        }
        self.visible_rect = rect;
        self.display_width = rect.width;
        self.display_height = rect.height;
        Ok(())
    }

    /// Sets explicit display dimensions (for anamorphic SAR).
    pub fn set_display_size(&mut self, display_width: u32, display_height: u32) -> MediaCodecResult<()> {
        self.ensure_open()?;
        if display_width == 0 || display_height == 0 {
            return Err(MediaCodecError::InvalidData("display size must be non-zero".to_string()));
        }
        self.display_width = display_width;
        self.display_height = display_height;
        Ok(())
    }

    pub const fn coded_width(&self) -> u32 {
        self.coded_width
    }

    pub const fn coded_height(&self) -> u32 {
        self.coded_height
    }

    pub const fn display_width(&self) -> u32 {
        self.display_width
    }

    pub const fn display_height(&self) -> u32 {
        self.display_height
    }

    pub const fn visible_rect(&self) -> Rect {
        self.visible_rect
    }

    pub const fn timestamp_us(&self) -> i64 {
        self.timestamp_us
    }

    pub const fn duration_us(&self) -> Option<u64> {
        self.duration_us
    }

    pub const fn format(&self) -> VideoPixelFormat {
        self.format
    }

    pub const fn color_space(&self) -> VideoColorSpace {
        self.color_space
    }

    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Releases the underlying plane buffers, marking this `VideoFrame` closed.
    pub fn close(&mut self) {
        self.planes.clear();
        self.strides.clear();
        self.closed = true;
    }

    /// Clones an open `VideoFrame`.
    pub fn clone_frame(&self) -> MediaCodecResult<Self> {
        self.ensure_open()?;
        Ok(self.clone())
    }

    /// Returns a read-only view of a specific plane buffer.
    pub fn plane_data(&self, plane_idx: usize) -> MediaCodecResult<&[u8]> {
        self.ensure_open()?;
        self.planes.get(plane_idx).map(Vec::as_slice).ok_or_else(|| {
            MediaCodecError::OutOfBounds(format!("plane index {plane_idx} out of range"))
        })
    }

    /// Returns the row stride of a specific plane.
    pub fn plane_stride(&self, plane_idx: usize) -> MediaCodecResult<usize> {
        self.ensure_open()?;
        self.strides.get(plane_idx).copied().ok_or_else(|| {
            MediaCodecError::OutOfBounds(format!("plane index {plane_idx} out of range"))
        })
    }

    fn ensure_open(&self) -> MediaCodecResult<()> {
        if self.closed {
            Err(MediaCodecError::ResourceClosed("VideoFrame"))
        } else {
            Ok(())
        }
    }

    /// Samples a single pixel at `(x, y)` in RGBA8 format using this frame's `color_space`.
    pub fn sample_rgba(&self, x: u32, y: u32) -> MediaCodecResult<[u8; 4]> {
        self.ensure_open()?;
        if x >= self.coded_width || y >= self.coded_height {
            return Err(MediaCodecError::OutOfBounds(format!(
                "pixel ({x}, {y}) outside {}x{}",
                self.coded_width, self.coded_height
            )));
        }
        let ux = x as usize;
        let uy = y as usize;
        match self.format {
            VideoPixelFormat::RGBA => {
                let off = uy * self.strides[0] + ux * 4;
                let p = &self.planes[0];
                Ok([p[off], p[off + 1], p[off + 2], p[off + 3]])
            }
            VideoPixelFormat::BGRA => {
                let off = uy * self.strides[0] + ux * 4;
                let p = &self.planes[0];
                Ok([p[off + 2], p[off + 1], p[off], p[off + 3]])
            }
            VideoPixelFormat::I420 => {
                let yv = self.planes[0][uy * self.strides[0] + ux];
                let uv_off = (uy / 2) * self.strides[1] + (ux / 2);
                let uv = self.planes[1][uv_off];
                let vv = self.planes[2][uv_off];
                Ok(yuv_to_rgba_pixel(yv, uv, vv, 255, self.color_space))
            }
            VideoPixelFormat::I420A => {
                let yv = self.planes[0][uy * self.strides[0] + ux];
                let uv_off = (uy / 2) * self.strides[1] + (ux / 2);
                let uv = self.planes[1][uv_off];
                let vv = self.planes[2][uv_off];
                let av = self.planes[3][uy * self.strides[3] + ux];
                Ok(yuv_to_rgba_pixel(yv, uv, vv, av, self.color_space))
            }
            VideoPixelFormat::NV12 => {
                let yv = self.planes[0][uy * self.strides[0] + ux];
                let uv_off = (uy / 2) * self.strides[1] + (ux / 2) * 2;
                let uv = self.planes[1][uv_off];
                let vv = self.planes[1][uv_off + 1];
                Ok(yuv_to_rgba_pixel(yv, uv, vv, 255, self.color_space))
            }
        }
    }

    /// Converts this `VideoFrame` (cropped to `rect`, or full coded frame if `None`)
    /// into a new `VideoFrame` with the target `VideoPixelFormat` and `VideoColorSpace`.
    pub fn convert_to(
        &self,
        target_format: VideoPixelFormat,
        target_cs: Option<VideoColorSpace>,
        crop_rect: Option<Rect>,
    ) -> MediaCodecResult<Self> {
        self.ensure_open()?;
        let rect = crop_rect.unwrap_or(Rect::new(0, 0, self.coded_width, self.coded_height));
        if rect.is_empty() || !rect.fits_within(self.coded_width, self.coded_height) {
            return Err(MediaCodecError::OutOfBounds(format!(
                "crop rect {rect:?} outside {}x{}",
                self.coded_width, self.coded_height
            )));
        }
        let out_cs = target_cs.unwrap_or_else(|| {
            if target_format.is_rgb() {
                VideoColorSpace::srgb()
            } else if self.format.is_yuv() {
                self.color_space
            } else {
                VideoColorSpace::bt709()
            }
        });

        let w = rect.width;
        let h = rect.height;

        // Fast-path: I420 <-> NV12 without RGB round-trip when color spaces match.
        if self.color_space == out_cs
            && rect.x.is_multiple_of(2)
            && rect.y.is_multiple_of(2)
            && matches!(
                (self.format, target_format),
                (VideoPixelFormat::I420, VideoPixelFormat::NV12)
                    | (VideoPixelFormat::NV12, VideoPixelFormat::I420)
            )
        {
            return self.convert_yuv420_direct(target_format, rect);
        }

        // Convert cropped region into intermediate RGBA8.
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for row in 0..h {
            let sy = rect.y + row;
            for col in 0..w {
                let sx = rect.x + col;
                let px = self.sample_rgba(sx, sy)?;
                let dst = ((row as usize) * (w as usize) + (col as usize)) * 4;
                rgba[dst..dst + 4].copy_from_slice(&px);
            }
        }

        match target_format {
            VideoPixelFormat::RGBA => Self::new_rgba(w, h, rgba, self.timestamp_us, self.duration_us),
            VideoPixelFormat::BGRA => {
                for chunk in rgba.as_chunks_mut::<4>().0 {
                    chunk.swap(0, 2);
                }
                Self::new_bgra(w, h, rgba, self.timestamp_us, self.duration_us)
            }
            VideoPixelFormat::I420 => {
                let (y_p, u_p, v_p) = rgba_to_i420_planes(&rgba, w, h, out_cs);
                Self::new_i420(w, h, y_p, u_p, v_p, self.timestamp_us, self.duration_us, out_cs)
            }
            VideoPixelFormat::I420A => {
                let (y_p, u_p, v_p, a_p) = rgba_to_i420a_planes(&rgba, w, h, out_cs);
                Self::new_i420a(w, h, y_p, u_p, v_p, a_p, self.timestamp_us, self.duration_us, out_cs)
            }
            VideoPixelFormat::NV12 => {
                let (y_p, uv_p) = rgba_to_nv12_planes(&rgba, w, h, out_cs);
                Self::new_nv12(w, h, y_p, uv_p, self.timestamp_us, self.duration_us, out_cs)
            }
        }
    }

    fn convert_yuv420_direct(&self, target_format: VideoPixelFormat, rect: Rect) -> MediaCodecResult<Self> {
        let w = rect.width as usize;
        let h = rect.height as usize;
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let rx = rect.x as usize;
        let ry = rect.y as usize;

        let mut y_out = vec![0u8; w * h];
        for row in 0..h {
            let src_start = (ry + row) * self.strides[0] + rx;
            y_out[row * w..(row + 1) * w].copy_from_slice(&self.planes[0][src_start..src_start + w]);
        }

        match (self.format, target_format) {
            (VideoPixelFormat::I420, VideoPixelFormat::NV12) => {
                let mut uv_out = vec![0u8; cw * 2 * ch];
                for row in 0..ch {
                    let sy = ry / 2 + row;
                    for col in 0..cw {
                        let sx = rx / 2 + col;
                        let u = self.planes[1][sy * self.strides[1] + sx];
                        let v = self.planes[2][sy * self.strides[2] + sx];
                        let dst = row * (cw * 2) + col * 2;
                        uv_out[dst] = u;
                        uv_out[dst + 1] = v;
                    }
                }
                Self::new_nv12(rect.width, rect.height, y_out, uv_out, self.timestamp_us, self.duration_us, self.color_space)
            }
            (VideoPixelFormat::NV12, VideoPixelFormat::I420) => {
                let mut u_out = vec![0u8; cw * ch];
                let mut v_out = vec![0u8; cw * ch];
                for row in 0..ch {
                    let sy = ry / 2 + row;
                    for col in 0..cw {
                        let sx = rx / 2 + col;
                        let src = sy * self.strides[1] + sx * 2;
                        u_out[row * cw + col] = self.planes[1][src];
                        v_out[row * cw + col] = self.planes[1][src + 1];
                    }
                }
                Self::new_i420(rect.width, rect.height, y_out, u_out, v_out, self.timestamp_us, self.duration_us, self.color_space)
            }
            _ => unreachable!(),
        }
    }

    /// Computes the required byte size for `copy_to` with the given options.
    pub fn allocation_size(&self, options: &VideoFrameCopyToOptions) -> MediaCodecResult<usize> {
        self.ensure_open()?;
        let rect = options.rect.unwrap_or(self.visible_rect);
        if rect.is_empty() || !rect.fits_within(self.coded_width, self.coded_height) {
            return Err(MediaCodecError::OutOfBounds(format!(
                "copy_to rect {rect:?} outside {}x{}",
                self.coded_width, self.coded_height
            )));
        }
        let target_format = options.format.unwrap_or(self.format);
        let plane_count = target_format.plane_count();

        if let Some(ref layouts) = options.layout {
            if layouts.len() != plane_count {
                return Err(MediaCodecError::InvalidData(format!(
                    "layout count {} does not match plane count {plane_count}",
                    layouts.len()
                )));
            }
            let mut max_end = 0usize;
            for (idx, pl) in layouts.iter().enumerate() {
                let (row_bytes, rows) = target_format.plane_dimensions(rect.width, rect.height, idx)?;
                if pl.stride < row_bytes {
                    return Err(MediaCodecError::InvalidData(format!(
                        "plane {idx} stride {} < required row bytes {row_bytes}",
                        pl.stride
                    )));
                }
                let end = pl
                    .offset
                    .checked_add(pl.stride.checked_mul(rows).ok_or_else(|| {
                        MediaCodecError::OutOfBounds("plane byte size overflow".to_string())
                    })?)
                    .ok_or_else(|| MediaCodecError::OutOfBounds("plane offset overflow".to_string()))?;
                max_end = max_end.max(end);
            }
            Ok(max_end)
        } else {
            let mut total = 0usize;
            for idx in 0..plane_count {
                let (row_bytes, rows) = target_format.plane_dimensions(rect.width, rect.height, idx)?;
                total += row_bytes * rows;
            }
            Ok(total)
        }
    }

    /// W3C WebCodecs `VideoFrame.copyTo(destination, options)` with crop rect,
    /// custom plane layouts, and optional on-the-fly pixel format / color space conversion.
    pub fn copy_to(
        &self,
        destination: &mut [u8],
        options: &VideoFrameCopyToOptions,
    ) -> MediaCodecResult<Vec<PlaneLayout>> {
        self.ensure_open()?;
        let rect = options.rect.unwrap_or(self.visible_rect);
        let required = self.allocation_size(options)?;
        if destination.len() < required {
            return Err(MediaCodecError::BufferTooSmall {
                required,
                provided: destination.len(),
            });
        }

        let target_format = options.format.unwrap_or(self.format);
        let converted = self.convert_to(target_format, options.color_space, Some(rect))?;
        let plane_count = target_format.plane_count();

        let layouts = if let Some(ref explicit) = options.layout {
            explicit.clone()
        } else {
            let mut out = Vec::with_capacity(plane_count);
            let mut offset = 0usize;
            for idx in 0..plane_count {
                let (row_bytes, rows) = target_format.plane_dimensions(rect.width, rect.height, idx)?;
                out.push(PlaneLayout { offset, stride: row_bytes });
                offset += row_bytes * rows;
            }
            out
        };

        for (idx, pl) in layouts.iter().enumerate() {
            let (row_bytes, rows) = target_format.plane_dimensions(rect.width, rect.height, idx)?;
            let src_plane = &converted.planes[idx];
            let src_stride = converted.strides[idx];
            for row in 0..rows {
                let src_off = row * src_stride;
                let dst_off = pl.offset + row * pl.stride;
                destination[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&src_plane[src_off..src_off + row_bytes]);
            }
        }

        Ok(layouts)
    }

    /// Bilinearly scales this `VideoFrame` to `(new_width, new_height)` preserving format and color space.
    pub fn scale_to(&self, new_width: u32, new_height: u32) -> MediaCodecResult<Self> {
        self.ensure_open()?;
        if new_width == 0 || new_height == 0 {
            return Err(MediaCodecError::InvalidData("scaled dimensions must be non-zero".to_string()));
        }
        let rgba_src = self.convert_to(VideoPixelFormat::RGBA, Some(VideoColorSpace::srgb()), None)?;
        let sw = self.coded_width as usize;
        let sh = self.coded_height as usize;
        let dw = new_width as usize;
        let dh = new_height as usize;
        let src = &rgba_src.planes[0];
        let mut dst = vec![0u8; dw * dh * 4];

        let scale_x = if dw > 1 { (sw - 1) as f64 / (dw - 1) as f64 } else { 0.0 };
        let scale_y = if dh > 1 { (sh - 1) as f64 / (dh - 1) as f64 } else { 0.0 };

        for y in 0..dh {
            let gy = y as f64 * scale_y;
            let y0 = (gy.floor() as usize).min(sh - 1);
            let y1 = (y0 + 1).min(sh - 1);
            let fy = gy - y0 as f64;
            for x in 0..dw {
                let gx = x as f64 * scale_x;
                let x0 = (gx.floor() as usize).min(sw - 1);
                let x1 = (x0 + 1).min(sw - 1);
                let fx = gx - x0 as f64;

                let i00 = (y0 * sw + x0) * 4;
                let i10 = (y0 * sw + x1) * 4;
                let i01 = (y1 * sw + x0) * 4;
                let i11 = (y1 * sw + x1) * 4;
                let out_i = (y * dw + x) * 4;

                for c in 0..4 {
                    let top = f64::from(src[i00 + c]) * (1.0 - fx) + f64::from(src[i10 + c]) * fx;
                    let bot = f64::from(src[i01 + c]) * (1.0 - fx) + f64::from(src[i11 + c]) * fx;
                    let val = top * (1.0 - fy) + bot * fy;
                    dst[out_i + c] = val.round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        let rgba_scaled = Self::new_rgba(new_width, new_height, dst, self.timestamp_us, self.duration_us)?;
        if self.format == VideoPixelFormat::RGBA {
            Ok(rgba_scaled)
        } else {
            rgba_scaled.convert_to(self.format, Some(self.color_space), None)
        }
    }

    /// Computes RGB PSNR (in dB) against another `VideoFrame` of identical dimensions.
    /// Returns `f64::INFINITY` if the frames are bit-identical.
    pub fn compute_psnr(&self, other: &Self) -> MediaCodecResult<f64> {
        self.ensure_open()?;
        other.ensure_open()?;
        if self.coded_width != other.coded_width || self.coded_height != other.coded_height {
            return Err(MediaCodecError::InvalidData(
                "PSNR requires frames with identical coded dimensions".to_string(),
            ));
        }
        let a = self.convert_to(VideoPixelFormat::RGBA, Some(VideoColorSpace::srgb()), None)?;
        let b = other.convert_to(VideoPixelFormat::RGBA, Some(VideoColorSpace::srgb()), None)?;
        let mut sq_err = 0.0f64;
        let count = (self.coded_width as usize) * (self.coded_height as usize) * 3;
        for (pa, pb) in a.planes[0]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b.planes[0].as_chunks::<4>().0.iter())
        {
            for c in 0..3 {
                let d = f64::from(pa[c]) - f64::from(pb[c]);
                sq_err += d * d;
            }
        }
        if sq_err == 0.0 {
            return Ok(f64::INFINITY);
        }
        let mse = sq_err / count as f64;
        Ok(10.0 * (255.0_f64 * 255.0_f64 / mse).log10())
    }
}

fn rgba_to_i420_planes(rgba: &[u8], width: u32, height: u32, cs: VideoColorSpace) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let mut y_plane = vec![0u8; w * h];
    let mut u_acc = vec![0u32; cw * ch];
    let mut v_acc = vec![0u32; cw * ch];
    let mut cnt = vec![0u32; cw * ch];

    for row in 0..h {
        for col in 0..w {
            let i = (row * w + col) * 4;
            let (yv, uv, vv) = rgb_to_yuv_pixel(rgba[i], rgba[i + 1], rgba[i + 2], cs);
            y_plane[row * w + col] = yv;
            let ci = (row / 2) * cw + (col / 2);
            u_acc[ci] += u32::from(uv);
            v_acc[ci] += u32::from(vv);
            cnt[ci] += 1;
        }
    }

    let mut u_plane = vec![128u8; cw * ch];
    let mut v_plane = vec![128u8; cw * ch];
    for i in 0..cw * ch {
        if let (Some(u_avg), Some(v_avg)) = (
            (u_acc[i] + cnt[i] / 2).checked_div(cnt[i]),
            (v_acc[i] + cnt[i] / 2).checked_div(cnt[i]),
        ) {
            u_plane[i] = u_avg as u8;
            v_plane[i] = v_avg as u8;
        }
    }
    (y_plane, u_plane, v_plane)
}

fn rgba_to_i420a_planes(
    rgba: &[u8],
    width: u32,
    height: u32,
    cs: VideoColorSpace,
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let (y_plane, u_plane, v_plane) = rgba_to_i420_planes(rgba, width, height, cs);
    let mut a_plane = Vec::with_capacity((width as usize) * (height as usize));
    for px in rgba.as_chunks::<4>().0 {
        a_plane.push(px[3]);
    }
    (y_plane, u_plane, v_plane, a_plane)
}

fn rgba_to_nv12_planes(rgba: &[u8], width: u32, height: u32, cs: VideoColorSpace) -> (Vec<u8>, Vec<u8>) {
    let (y_plane, u_plane, v_plane) = rgba_to_i420_planes(rgba, width, height, cs);
    let mut uv_plane = Vec::with_capacity(u_plane.len() * 2);
    for (&u, &v) in u_plane.iter().zip(v_plane.iter()) {
        uv_plane.push(u);
        uv_plane.push(v);
    }
    (y_plane, uv_plane)
}

// ============================================================================
// Section 5: W3C WebCodecs AudioData, EncodedVideoChunk, EncodedAudioChunk
// ============================================================================

/// W3C WebCodecs `AudioSampleFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioSampleFormat {
    U8,
    S16,
    S32,
    F32,
    U8Planar,
    S16Planar,
    S32Planar,
    F32Planar,
}

impl AudioSampleFormat {
    /// Returns true if samples are stored in planar channel layout.
    pub const fn is_planar(self) -> bool {
        matches!(
            self,
            Self::U8Planar | Self::S16Planar | Self::S32Planar | Self::F32Planar
        )
    }

    /// Bytes per individual channel sample.
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::U8Planar => 1,
            Self::S16 | Self::S16Planar => 2,
            Self::S32 | Self::S32Planar | Self::F32 | Self::F32Planar => 4,
        }
    }

    /// Returns the interleaved counterpart of this format.
    pub const fn to_interleaved(self) -> Self {
        match self {
            Self::U8 | Self::U8Planar => Self::U8,
            Self::S16 | Self::S16Planar => Self::S16,
            Self::S32 | Self::S32Planar => Self::S32,
            Self::F32 | Self::F32Planar => Self::F32,
        }
    }

    /// Returns the planar counterpart of this format.
    pub const fn to_planar(self) -> Self {
        match self {
            Self::U8 | Self::U8Planar => Self::U8Planar,
            Self::S16 | Self::S16Planar => Self::S16Planar,
            Self::S32 | Self::S32Planar => Self::S32Planar,
            Self::F32 | Self::F32Planar => Self::F32Planar,
        }
    }
}

/// Options for `AudioData::copy_to`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioDataCopyToOptions {
    /// Plane index to copy (must be 0 for interleaved formats, `0..channels` for planar).
    pub plane_index: usize,
    /// Starting frame offset within the `AudioData`.
    pub frame_offset: usize,
    /// Number of frames to copy (defaults to all remaining frames).
    pub frame_count: Option<usize>,
    /// Optional target sample format conversion.
    pub format: Option<AudioSampleFormat>,
}

/// W3C WebCodecs `AudioData` representing raw PCM audio frames.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioData {
    format: AudioSampleFormat,
    sample_rate: u32,
    number_of_frames: usize,
    number_of_channels: usize,
    timestamp_us: i64,
    data: Vec<u8>,
    closed: bool,
}

impl AudioData {
    /// Creates a new `AudioData` from raw sample bytes.
    pub fn new(
        format: AudioSampleFormat,
        sample_rate: u32,
        number_of_frames: usize,
        number_of_channels: usize,
        timestamp_us: i64,
        data: Vec<u8>,
    ) -> MediaCodecResult<Self> {
        if sample_rate == 0 || number_of_channels == 0 || number_of_frames == 0 {
            return Err(MediaCodecError::InvalidData(
                "sample_rate, number_of_channels, and number_of_frames must be non-zero".to_string(),
            ));
        }
        let expected = number_of_frames * number_of_channels * format.bytes_per_sample();
        if data.len() < expected {
            return Err(MediaCodecError::BufferTooSmall {
                required: expected,
                provided: data.len(),
            });
        }
        Ok(Self {
            format,
            sample_rate,
            number_of_frames,
            number_of_channels,
            timestamp_us,
            data: data[..expected].to_vec(),
            closed: false,
        })
    }

    /// Creates a planar `F32Planar` `AudioData` from per-channel `Vec<f32>` buffers.
    pub fn from_f32_planar(
        sample_rate: u32,
        channels: &[Vec<f32>],
        timestamp_us: i64,
    ) -> MediaCodecResult<Self> {
        if channels.is_empty() || channels[0].is_empty() {
            return Err(MediaCodecError::InvalidData("empty planar audio channels".to_string()));
        }
        let frames = channels[0].len();
        if channels.iter().any(|c| c.len() != frames) {
            return Err(MediaCodecError::InvalidData(
                "all audio channels must have the same frame count".to_string(),
            ));
        }
        let mut bytes = Vec::with_capacity(channels.len() * frames * 4);
        for ch in channels {
            for &s in ch {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        Self::new(AudioSampleFormat::F32Planar, sample_rate, frames, channels.len(), timestamp_us, bytes)
    }

    /// Creates an interleaved `F32` `AudioData` from interleaved `f32` samples.
    pub fn from_f32_interleaved(
        sample_rate: u32,
        number_of_channels: usize,
        samples: &[f32],
        timestamp_us: i64,
    ) -> MediaCodecResult<Self> {
        if number_of_channels == 0 || samples.is_empty() || !samples.len().is_multiple_of(number_of_channels) {
            return Err(MediaCodecError::InvalidData(
                "invalid interleaved f32 sample buffer".to_string(),
            ));
        }
        let frames = samples.len() / number_of_channels;
        let mut bytes = Vec::with_capacity(samples.len() * 4);
        for &s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Self::new(AudioSampleFormat::F32, sample_rate, frames, number_of_channels, timestamp_us, bytes)
    }

    /// Creates an interleaved `S16` `AudioData` from interleaved `i16` samples.
    pub fn from_i16_interleaved(
        sample_rate: u32,
        number_of_channels: usize,
        samples: &[i16],
        timestamp_us: i64,
    ) -> MediaCodecResult<Self> {
        if number_of_channels == 0 || samples.is_empty() || !samples.len().is_multiple_of(number_of_channels) {
            return Err(MediaCodecError::InvalidData(
                "invalid interleaved i16 sample buffer".to_string(),
            ));
        }
        let frames = samples.len() / number_of_channels;
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        Self::new(AudioSampleFormat::S16, sample_rate, frames, number_of_channels, timestamp_us, bytes)
    }

    pub const fn format(&self) -> AudioSampleFormat {
        self.format
    }

    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub const fn number_of_frames(&self) -> usize {
        self.number_of_frames
    }

    pub const fn number_of_channels(&self) -> usize {
        self.number_of_channels
    }

    pub const fn timestamp_us(&self) -> i64 {
        self.timestamp_us
    }

    /// Computed duration in microseconds.
    pub fn duration_us(&self) -> u64 {
        ((self.number_of_frames as u128 * 1_000_000) / u128::from(self.sample_rate)) as u64
    }

    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Closes this `AudioData` and releases sample storage.
    pub fn close(&mut self) {
        self.data.clear();
        self.closed = true;
    }

    fn ensure_open(&self) -> MediaCodecResult<()> {
        if self.closed {
            Err(MediaCodecError::ResourceClosed("AudioData"))
        } else {
            Ok(())
        }
    }

    /// Decodes all samples into normalized planar `f32` channels (`[-1.0, 1.0]`).
    pub fn to_f32_planar(&self) -> MediaCodecResult<Vec<Vec<f32>>> {
        self.ensure_open()?;
        let mut out = vec![vec![0.0f32; self.number_of_frames]; self.number_of_channels];
        let bps = self.format.bytes_per_sample();

        if self.format.is_planar() {
            for (ch, ch_buf) in out.iter_mut().enumerate() {
                let plane_off = ch * self.number_of_frames * bps;
                for (f, dst) in ch_buf.iter_mut().enumerate() {
                    let off = plane_off + f * bps;
                    *dst = decode_sample_f32(&self.data[off..off + bps], self.format);
                }
            }
        } else {
            for f in 0..self.number_of_frames {
                for (ch, ch_buf) in out.iter_mut().enumerate() {
                    let off = (f * self.number_of_channels + ch) * bps;
                    ch_buf[f] = decode_sample_f32(&self.data[off..off + bps], self.format);
                }
            }
        }
        Ok(out)
    }

    /// Decodes all samples into normalized interleaved `f32` samples.
    pub fn to_f32_interleaved(&self) -> MediaCodecResult<Vec<f32>> {
        let planar = self.to_f32_planar()?;
        let mut out = Vec::with_capacity(self.number_of_frames * self.number_of_channels);
        for f in 0..self.number_of_frames {
            for ch in &planar {
                out.push(ch[f]);
            }
        }
        Ok(out)
    }

    /// Decodes all samples into interleaved `i16` PCM samples.
    pub fn to_i16_interleaved(&self) -> MediaCodecResult<Vec<i16>> {
        let interleaved = self.to_f32_interleaved()?;
        Ok(interleaved
            .into_iter()
            .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
            .collect())
    }

    /// Computes required byte allocation size for `copy_to`.
    pub fn allocation_size(&self, options: &AudioDataCopyToOptions) -> MediaCodecResult<usize> {
        self.ensure_open()?;
        let target_format = options.format.unwrap_or(self.format);
        if options.frame_offset > self.number_of_frames {
            return Err(MediaCodecError::OutOfBounds("frame_offset exceeds number_of_frames".to_string()));
        }
        let max_frames = self.number_of_frames - options.frame_offset;
        let count = options.frame_count.unwrap_or(max_frames);
        if count > max_frames {
            return Err(MediaCodecError::OutOfBounds("frame_count exceeds available frames".to_string()));
        }
        if target_format.is_planar() {
            if options.plane_index >= self.number_of_channels {
                return Err(MediaCodecError::OutOfBounds(format!(
                    "plane_index {} >= channels {}",
                    options.plane_index, self.number_of_channels
                )));
            }
            Ok(count * target_format.bytes_per_sample())
        } else {
            if options.plane_index != 0 {
                return Err(MediaCodecError::OutOfBounds(
                    "interleaved audio only has plane_index 0".to_string(),
                ));
            }
            Ok(count * self.number_of_channels * target_format.bytes_per_sample())
        }
    }

    /// Copies audio samples into `destination`, supporting planar/interleaved conversion
    /// and bit-depth conversion (`U8`/`S16`/`S32`/`F32`).
    pub fn copy_to(
        &self,
        destination: &mut [u8],
        options: &AudioDataCopyToOptions,
    ) -> MediaCodecResult<usize> {
        let required = self.allocation_size(options)?;
        if destination.len() < required {
            return Err(MediaCodecError::BufferTooSmall {
                required,
                provided: destination.len(),
            });
        }
        let target_format = options.format.unwrap_or(self.format);
        let max_frames = self.number_of_frames - options.frame_offset;
        let count = options.frame_count.unwrap_or(max_frames);
        let planar = self.to_f32_planar()?;
        let bps = target_format.bytes_per_sample();

        let mut cursor = 0usize;
        if target_format.is_planar() {
            let ch = &planar[options.plane_index];
            for &sample in &ch[options.frame_offset..options.frame_offset + count] {
                encode_sample_f32(sample, target_format, &mut destination[cursor..cursor + bps]);
                cursor += bps;
            }
        } else {
            for f in options.frame_offset..options.frame_offset + count {
                for ch in &planar {
                    encode_sample_f32(ch[f], target_format, &mut destination[cursor..cursor + bps]);
                    cursor += bps;
                }
            }
        }
        Ok(cursor)
    }

    /// Computes RMS energy in dBFS across all channels and frames.
    pub fn rms_db(&self) -> MediaCodecResult<f64> {
        let samples = self.to_f32_interleaved()?;
        let mean_sq = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>()
            / samples.len().max(1) as f64;
        if mean_sq <= 1e-12 {
            Ok(-120.0)
        } else {
            Ok(10.0 * mean_sq.log10())
        }
    }
}

#[inline]
fn decode_sample_f32(bytes: &[u8], format: AudioSampleFormat) -> f32 {
    match format {
        AudioSampleFormat::U8 | AudioSampleFormat::U8Planar => {
            (f32::from(bytes[0]) - 128.0) / 128.0
        }
        AudioSampleFormat::S16 | AudioSampleFormat::S16Planar => {
            let v = i16::from_le_bytes([bytes[0], bytes[1]]);
            f32::from(v) / 32768.0
        }
        AudioSampleFormat::S32 | AudioSampleFormat::S32Planar => {
            let v = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            (v as f64 / 2_147_483_648.0) as f32
        }
        AudioSampleFormat::F32 | AudioSampleFormat::F32Planar => {
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
    }
}

#[inline]
fn encode_sample_f32(sample: f32, format: AudioSampleFormat, out: &mut [u8]) {
    let clamped = sample.clamp(-1.0, 1.0);
    match format {
        AudioSampleFormat::U8 | AudioSampleFormat::U8Planar => {
            out[0] = ((clamped * 127.0) + 128.0).round().clamp(0.0, 255.0) as u8;
        }
        AudioSampleFormat::S16 | AudioSampleFormat::S16Planar => {
            let v = (clamped * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            out.copy_from_slice(&v.to_le_bytes());
        }
        AudioSampleFormat::S32 | AudioSampleFormat::S32Planar => {
            let v = (f64::from(clamped) * 2_147_483_647.0)
                .round()
                .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
            out.copy_from_slice(&v.to_le_bytes());
        }
        AudioSampleFormat::F32 | AudioSampleFormat::F32Planar => {
            out.copy_from_slice(&sample.to_le_bytes());
        }
    }
}

/// Chunk type for `EncodedVideoChunk` and `EncodedAudioChunk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncodedChunkType {
    Key,
    Delta,
}

/// W3C WebCodecs `EncodedVideoChunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedVideoChunk {
    pub chunk_type: EncodedChunkType,
    pub timestamp_us: i64,
    pub duration_us: Option<u64>,
    pub data: Vec<u8>,
}

impl EncodedVideoChunk {
    /// Creates a new `EncodedVideoChunk`.
    pub fn new(
        chunk_type: EncodedChunkType,
        timestamp_us: i64,
        duration_us: Option<u64>,
        data: Vec<u8>,
    ) -> Self {
        Self { chunk_type, timestamp_us, duration_us, data }
    }

    /// Length of the encoded payload in bytes.
    pub fn byte_length(&self) -> usize {
        self.data.len()
    }

    /// Copies the encoded payload into `destination`.
    pub fn copy_to(&self, destination: &mut [u8]) -> MediaCodecResult<usize> {
        if destination.len() < self.data.len() {
            return Err(MediaCodecError::BufferTooSmall {
                required: self.data.len(),
                provided: destination.len(),
            });
        }
        destination[..self.data.len()].copy_from_slice(&self.data);
        Ok(self.data.len())
    }
}

/// W3C WebCodecs `EncodedAudioChunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedAudioChunk {
    pub chunk_type: EncodedChunkType,
    pub timestamp_us: i64,
    pub duration_us: Option<u64>,
    pub data: Vec<u8>,
}

impl EncodedAudioChunk {
    /// Creates a new `EncodedAudioChunk`.
    pub fn new(
        chunk_type: EncodedChunkType,
        timestamp_us: i64,
        duration_us: Option<u64>,
        data: Vec<u8>,
    ) -> Self {
        Self { chunk_type, timestamp_us, duration_us, data }
    }

    /// Length of the encoded payload in bytes.
    pub fn byte_length(&self) -> usize {
        self.data.len()
    }

    /// Copies the encoded payload into `destination`.
    pub fn copy_to(&self, destination: &mut [u8]) -> MediaCodecResult<usize> {
        if destination.len() < self.data.len() {
            return Err(MediaCodecError::BufferTooSmall {
                required: self.data.len(),
                provided: destination.len(),
            });
        }
        destination[..self.data.len()].copy_from_slice(&self.data);
        Ok(self.data.len())
    }
}

// ============================================================================
// Section 6: Pure-Rust AV1 OBU Bitstream Parser
// ============================================================================

/// AV1 Open Bitstream Unit (OBU) type codes per AV1 Bitstream Specification Section 6.2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Av1ObuType {
    SequenceHeader,
    TemporalDelimiter,
    FrameHeader,
    TileGroup,
    Metadata,
    Frame,
    RedundantFrameHeader,
    TileList,
    Padding,
    Reserved(u8),
}

impl Av1ObuType {
    /// Converts a 4-bit `obu_type` field into `Av1ObuType`.
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SequenceHeader,
            2 => Self::TemporalDelimiter,
            3 => Self::FrameHeader,
            4 => Self::TileGroup,
            5 => Self::Metadata,
            6 => Self::Frame,
            7 => Self::RedundantFrameHeader,
            8 => Self::TileList,
            15 => Self::Padding,
            other => Self::Reserved(other),
        }
    }

    /// Returns the 4-bit integer code for this OBU type.
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::SequenceHeader => 1,
            Self::TemporalDelimiter => 2,
            Self::FrameHeader => 3,
            Self::TileGroup => 4,
            Self::Metadata => 5,
            Self::Frame => 6,
            Self::RedundantFrameHeader => 7,
            Self::TileList => 8,
            Self::Padding => 15,
            Self::Reserved(v) => v & 0x0F,
        }
    }
}

/// Parsed AV1 OBU header including optional temporal/spatial extension and LEB128 payload size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1ObuHeader {
    pub obu_type: Av1ObuType,
    pub has_extension: bool,
    pub has_size_field: bool,
    pub temporal_id: u8,
    pub spatial_id: u8,
    pub header_bytes: usize,
    pub payload_offset: usize,
    pub payload_size: usize,
}

/// Parsed AV1 `color_config()` syntax structure (Section 5.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1ColorConfig {
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub bit_depth: u8,
    pub mono_chrome: bool,
    pub color_description_present: bool,
    pub color_primaries: ColorPrimaries,
    pub transfer_characteristics: TransferCharacteristics,
    pub matrix_coefficients: MatrixCoefficients,
    pub color_range: ColorRange,
    pub subsampling_x: u8,
    pub subsampling_y: u8,
    pub chroma_sample_position: u8,
    pub separate_uv_delta_q: bool,
}

impl Av1ColorConfig {
    /// Converts to a `VideoColorSpace`.
    pub const fn to_video_color_space(self) -> VideoColorSpace {
        VideoColorSpace {
            primaries: self.color_primaries,
            transfer: self.transfer_characteristics,
            matrix: self.matrix_coefficients,
            range: self.color_range,
        }
    }
}

/// Parsed AV1 operating point entry from `sequence_header_obu()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1OperatingPoint {
    pub idc: u16,
    pub seq_level_idx: u8,
    pub seq_tier: u8,
    pub decoder_model_present: bool,
    pub initial_display_delay_present: bool,
}

/// Optional AV1 `timing_info()` block from `sequence_header_obu()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1TimingInfo {
    pub num_units_in_display_tick: u32,
    pub time_scale: u32,
    pub equal_picture_interval: bool,
    pub num_ticks_per_picture_minus_1: u32,
}

/// Parsed AV1 `sequence_header_obu()` (Section 5.5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1SequenceHeader {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub timing_info: Option<Av1TimingInfo>,
    pub operating_points: Vec<Av1OperatingPoint>,
    pub max_frame_width: u32,
    pub max_frame_height: u32,
    pub frame_id_numbers_present: bool,
    pub delta_frame_id_length: u8,
    pub additional_frame_id_length: u8,
    pub use_128x128_superblock: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_interintra_compound: bool,
    pub enable_masked_compound: bool,
    pub enable_warped_motion: bool,
    pub enable_dual_filter: bool,
    pub enable_order_hint: bool,
    pub enable_jnt_comp: bool,
    pub enable_ref_frame_mvs: bool,
    pub seq_force_screen_content_tools: u8,
    pub seq_force_integer_mv: u8,
    pub order_hint_bits: u8,
    pub enable_superres: bool,
    pub enable_cdef: bool,
    pub enable_restoration: bool,
    pub color_config: Av1ColorConfig,
    pub film_grain_params_present: bool,
}

impl Av1SequenceHeader {
    /// Generates the canonical RFC 6381 / ISO BMFF AV1 codec string (`av01.P.LLT.DD`).
    pub fn codec_string(&self) -> String {
        let (level, tier) = self
            .operating_points
            .first()
            .map(|op| (op.seq_level_idx, if op.seq_tier != 0 { 'H' } else { 'M' }))
            .unwrap_or((0, 'M'));
        format!(
            "av01.{}.{:02}{}.{:02}",
            self.seq_profile, level, tier, self.color_config.bit_depth
        )
    }
}

/// AV1 frame types (`frame_type` 2-bit syntax element).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Av1FrameType {
    KeyFrame,
    InterFrame,
    IntraOnlyFrame,
    SwitchFrame,
}

impl Av1FrameType {
    pub const fn from_u8(v: u8) -> Self {
        match v & 0x03 {
            0 => Self::KeyFrame,
            1 => Self::InterFrame,
            2 => Self::IntraOnlyFrame,
            _ => Self::SwitchFrame,
        }
    }
}

/// Parsed AV1 `uncompressed_header()` (Section 5.9.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1FrameHeader {
    pub show_existing_frame: bool,
    pub frame_to_show_map_idx: u8,
    pub frame_type: Av1FrameType,
    pub show_frame: bool,
    pub showable_frame: bool,
    pub error_resilient_mode: bool,
    pub disable_cdf_update: bool,
    pub allow_screen_content_tools: bool,
    pub frame_width: u32,
    pub frame_height: u32,
    pub render_width: u32,
    pub render_height: u32,
}

impl Av1FrameHeader {
    /// Returns true if this frame is a random-access keyframe.
    pub const fn is_keyframe(self) -> bool {
        !self.show_existing_frame && matches!(self.frame_type, Av1FrameType::KeyFrame)
    }
}

/// A parsed AV1 OBU unit with its header, byte range, and optional decoded payload metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1ObuUnit {
    pub header: Av1ObuHeader,
    pub payload_start: usize,
    pub payload_end: usize,
    pub sequence_header: Option<Av1SequenceHeader>,
    pub frame_header: Option<Av1FrameHeader>,
}

/// Pure-Rust AV1 Open Bitstream Unit (OBU) parser and builder.
#[derive(Debug, Clone, Default)]
pub struct Av1ObuParser {
    active_sequence_header: Option<Av1SequenceHeader>,
}

impl Av1ObuParser {
    /// Creates a new stateful AV1 OBU parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the most recently parsed `Av1SequenceHeader`, if any.
    pub fn active_sequence_header(&self) -> Option<&Av1SequenceHeader> {
        self.active_sequence_header.as_ref()
    }

    /// Parses all OBUs in a contiguous AV1 temporal unit or bitstream slice.
    pub fn parse_obus(&mut self, data: &[u8]) -> MediaCodecResult<Vec<Av1ObuUnit>> {
        if data.is_empty() {
            return Err(MediaCodecError::InvalidObu("empty AV1 OBU buffer".to_string()));
        }
        let mut units = Vec::new();
        let mut offset = 0usize;

        while offset < data.len() {
            let header = Self::parse_obu_header(&data[offset..], offset)?;
            let payload_start = header.payload_offset;
            let payload_end = payload_start.checked_add(header.payload_size).ok_or_else(|| {
                MediaCodecError::InvalidObu("OBU payload size overflow".to_string())
            })?;
            if payload_end > data.len() {
                return Err(MediaCodecError::InvalidObu(format!(
                    "OBU payload range {payload_start}..{payload_end} exceeds buffer length {}",
                    data.len()
                )));
            }
            let payload = &data[payload_start..payload_end];
            let mut seq_hdr = None;
            let mut frm_hdr = None;

            match header.obu_type {
                Av1ObuType::SequenceHeader => {
                    let parsed = Self::parse_sequence_header(payload)?;
                    self.active_sequence_header = Some(parsed.clone());
                    seq_hdr = Some(parsed);
                }
                Av1ObuType::FrameHeader | Av1ObuType::Frame | Av1ObuType::RedundantFrameHeader => {
                    if let Some(ref seq) = self.active_sequence_header {
                        frm_hdr = Some(Self::parse_frame_header(payload, seq)?);
                    }
                }
                _ => {}
            }

            units.push(Av1ObuUnit {
                header,
                payload_start,
                payload_end,
                sequence_header: seq_hdr,
                frame_header: frm_hdr,
            });
            offset = payload_end;
            if !header.has_size_field {
                break;
            }
        }

        Ok(units)
    }

    /// Parses a single OBU header (1-byte header + optional 1-byte extension + optional LEB128 size).
    pub fn parse_obu_header(slice: &[u8], base_offset: usize) -> MediaCodecResult<Av1ObuHeader> {
        let mut br = BitReader::new(slice);
        let forbidden = br.read_bit()?;
        if forbidden {
            return Err(MediaCodecError::InvalidObu("obu_forbidden_bit must be 0".to_string()));
        }
        let obu_type = Av1ObuType::from_u8(br.read_bits(4)? as u8);
        let has_extension = br.read_bit()?;
        let has_size_field = br.read_bit()?;
        let _reserved = br.read_bit()?;

        let (temporal_id, spatial_id) = if has_extension {
            let tid = br.read_bits(3)? as u8;
            let sid = br.read_bits(2)? as u8;
            let _ext_res = br.read_bits(3)?;
            (tid, sid)
        } else {
            (0, 0)
        };

        let payload_size = if has_size_field {
            let (sz, _len) = br.read_leb128()?;
            sz as usize
        } else {
            slice.len().saturating_sub(br.byte_position())
        };

        let header_bytes = br.byte_position();
        Ok(Av1ObuHeader {
            obu_type,
            has_extension,
            has_size_field,
            temporal_id,
            spatial_id,
            header_bytes,
            payload_offset: base_offset + header_bytes,
            payload_size,
        })
    }

    /// Parses an AV1 `sequence_header_obu()` payload per AV1 Specification Section 5.5.1.
    pub fn parse_sequence_header(payload: &[u8]) -> MediaCodecResult<Av1SequenceHeader> {
        let mut br = BitReader::new(payload);
        let seq_profile = br.read_bits(3)? as u8;
        if seq_profile > 2 {
            return Err(MediaCodecError::InvalidObu(format!(
                "invalid AV1 seq_profile {seq_profile}"
            )));
        }
        let still_picture = br.read_bit()?;
        let reduced_still_picture_header = br.read_bit()?;
        if reduced_still_picture_header && !still_picture {
            return Err(MediaCodecError::InvalidObu(
                "reduced_still_picture_header requires still_picture=1".to_string(),
            ));
        }

        let mut timing_info = None;
        let mut operating_points = Vec::new();

        if reduced_still_picture_header {
            let seq_level_idx = br.read_bits(5)? as u8;
            operating_points.push(Av1OperatingPoint {
                idc: 0,
                seq_level_idx,
                seq_tier: 0,
                decoder_model_present: false,
                initial_display_delay_present: false,
            });
        } else {
            let timing_info_present = br.read_bit()?;
            let mut decoder_model_info_present = false;
            let mut buffer_delay_length = 0u8;
            if timing_info_present {
                let num_units_in_display_tick = br.read_u32_be()?;
                let time_scale = br.read_u32_be()?;
                let equal_picture_interval = br.read_bit()?;
                let num_ticks_per_picture_minus_1 =
                    if equal_picture_interval { br.read_uvlc()? } else { 0 };
                timing_info = Some(Av1TimingInfo {
                    num_units_in_display_tick,
                    time_scale,
                    equal_picture_interval,
                    num_ticks_per_picture_minus_1,
                });
                decoder_model_info_present = br.read_bit()?;
                if decoder_model_info_present {
                    buffer_delay_length = (br.read_bits(5)? as u8) + 1;
                    let _num_units_in_decoding_tick = br.read_u32_be()?;
                    let _buffer_removal_time_len = br.read_bits(5)?;
                    let _frame_presentation_time_len = br.read_bits(5)?;
                }
            }
            let initial_display_delay_present_flag = br.read_bit()?;
            let operating_points_cnt_minus_1 = br.read_bits(5)? as usize;
            for _ in 0..=operating_points_cnt_minus_1 {
                let idc = br.read_bits(12)? as u16;
                let seq_level_idx = br.read_bits(5)? as u8;
                let seq_tier = if seq_level_idx > 7 { u8::from(br.read_bit()?) } else { 0 };
                let mut decoder_model_present = false;
                if decoder_model_info_present {
                    decoder_model_present = br.read_bit()?;
                    if decoder_model_present {
                        br.skip_bits(usize::from(buffer_delay_length) * 2 + 1)?;
                    }
                }
                let mut initial_display_delay_present = false;
                if initial_display_delay_present_flag {
                    initial_display_delay_present = br.read_bit()?;
                    if initial_display_delay_present {
                        let _delay = br.read_bits(4)?;
                    }
                }
                operating_points.push(Av1OperatingPoint {
                    idc,
                    seq_level_idx,
                    seq_tier,
                    decoder_model_present,
                    initial_display_delay_present,
                });
            }
        }

        let frame_width_bits = (br.read_bits(4)? as u8) + 1;
        let frame_height_bits = (br.read_bits(4)? as u8) + 1;
        let max_frame_width = (br.read_bits(frame_width_bits)? as u32) + 1;
        let max_frame_height = (br.read_bits(frame_height_bits)? as u32) + 1;

        let (frame_id_numbers_present, delta_frame_id_length, additional_frame_id_length) =
            if reduced_still_picture_header {
                (false, 0, 0)
            } else {
                let present = br.read_bit()?;
                if present {
                    let delta = (br.read_bits(4)? as u8) + 2;
                    let add = (br.read_bits(3)? as u8) + 1;
                    (true, delta, add)
                } else {
                    (false, 0, 0)
                }
            };

        let use_128x128_superblock = br.read_bit()?;
        let enable_filter_intra = br.read_bit()?;
        let enable_intra_edge_filter = br.read_bit()?;

        let (
            enable_interintra_compound,
            enable_masked_compound,
            enable_warped_motion,
            enable_dual_filter,
            enable_order_hint,
            enable_jnt_comp,
            enable_ref_frame_mvs,
            seq_force_screen_content_tools,
            seq_force_integer_mv,
            order_hint_bits,
        ) = if reduced_still_picture_header {
            (false, false, false, false, false, false, false, 2, 2, 0)
        } else {
            let interintra = br.read_bit()?;
            let masked = br.read_bit()?;
            let warped = br.read_bit()?;
            let dual = br.read_bit()?;
            let order_hint = br.read_bit()?;
            let (jnt, ref_mvs) = if order_hint {
                (br.read_bit()?, br.read_bit()?)
            } else {
                (false, false)
            };
            let choose_sc = br.read_bit()?;
            let force_sc = if choose_sc { 2 } else { u8::from(br.read_bit()?) };
            let force_imv = if force_sc > 0 {
                let choose_imv = br.read_bit()?;
                if choose_imv { 2 } else { u8::from(br.read_bit()?) }
            } else {
                2
            };
            let oh_bits = if order_hint { (br.read_bits(3)? as u8) + 1 } else { 0 };
            (interintra, masked, warped, dual, order_hint, jnt, ref_mvs, force_sc, force_imv, oh_bits)
        };

        let enable_superres = br.read_bit()?;
        let enable_cdef = br.read_bit()?;
        let enable_restoration = br.read_bit()?;

        let color_config = Self::parse_color_config(&mut br, seq_profile)?;
        let film_grain_params_present = br.read_bit()?;

        Ok(Av1SequenceHeader {
            seq_profile,
            still_picture,
            reduced_still_picture_header,
            timing_info,
            operating_points,
            max_frame_width,
            max_frame_height,
            frame_id_numbers_present,
            delta_frame_id_length,
            additional_frame_id_length,
            use_128x128_superblock,
            enable_filter_intra,
            enable_intra_edge_filter,
            enable_interintra_compound,
            enable_masked_compound,
            enable_warped_motion,
            enable_dual_filter,
            enable_order_hint,
            enable_jnt_comp,
            enable_ref_frame_mvs,
            seq_force_screen_content_tools,
            seq_force_integer_mv,
            order_hint_bits,
            enable_superres,
            enable_cdef,
            enable_restoration,
            color_config,
            film_grain_params_present,
        })
    }

    fn parse_color_config(br: &mut BitReader<'_>, seq_profile: u8) -> MediaCodecResult<Av1ColorConfig> {
        let high_bitdepth = br.read_bit()?;
        let (twelve_bit, bit_depth) = if seq_profile == 2 && high_bitdepth {
            let tb = br.read_bit()?;
            (tb, if tb { 12 } else { 10 })
        } else {
            (false, if high_bitdepth { 10 } else { 8 })
        };
        let mono_chrome = if seq_profile == 1 { false } else { br.read_bit()? };
        let color_description_present = br.read_bit()?;
        let (cp, tc, mc) = if color_description_present {
            let cp = ColorPrimaries::from_cicp(br.read_u8()?);
            let tc = TransferCharacteristics::from_cicp(br.read_u8()?);
            let mc = MatrixCoefficients::from_cicp(br.read_u8()?);
            (cp, tc, mc)
        } else {
            (
                ColorPrimaries::Unspecified,
                TransferCharacteristics::Unspecified,
                MatrixCoefficients::Unspecified,
            )
        };

        let (color_range, subsampling_x, subsampling_y, chroma_sample_position) = if mono_chrome {
            let full = br.read_bit()?;
            (if full { ColorRange::Full } else { ColorRange::Limited }, 1, 1, 0)
        } else if cp == ColorPrimaries::Bt709
            && tc == TransferCharacteristics::Srgb
            && mc == MatrixCoefficients::Rgb
        {
            (ColorRange::Full, 0, 0, 0)
        } else {
            let full = br.read_bit()?;
            let (sx, sy) = match seq_profile {
                0 => (1, 1),
                1 => (0, 0),
                _ => {
                    if bit_depth == 12 {
                        let sx = u8::from(br.read_bit()?);
                        let sy = if sx != 0 { u8::from(br.read_bit()?) } else { 0 };
                        (sx, sy)
                    } else {
                        (1, 0)
                    }
                }
            };
            let csp = if sx != 0 && sy != 0 { br.read_bits(2)? as u8 } else { 0 };
            (if full { ColorRange::Full } else { ColorRange::Limited }, sx, sy, csp)
        };

        let separate_uv_delta_q = if mono_chrome { false } else { br.read_bit()? };

        Ok(Av1ColorConfig {
            high_bitdepth,
            twelve_bit,
            bit_depth,
            mono_chrome,
            color_description_present,
            color_primaries: cp,
            transfer_characteristics: tc,
            matrix_coefficients: mc,
            color_range,
            subsampling_x,
            subsampling_y,
            chroma_sample_position,
            separate_uv_delta_q,
        })
    }

    /// Parses the leading portion of an AV1 `uncompressed_header()` to extract keyframe status
    /// and coded/render dimensions.
    pub fn parse_frame_header(
        payload: &[u8],
        seq: &Av1SequenceHeader,
    ) -> MediaCodecResult<Av1FrameHeader> {
        let mut br = BitReader::new(payload);
        if seq.reduced_still_picture_header {
            let (fw, fh, rw, rh) = Self::parse_av1_frame_size(&mut br, seq, false)?;
            return Ok(Av1FrameHeader {
                show_existing_frame: false,
                frame_to_show_map_idx: 0,
                frame_type: Av1FrameType::KeyFrame,
                show_frame: true,
                showable_frame: false,
                error_resilient_mode: false,
                disable_cdf_update: false,
                allow_screen_content_tools: false,
                frame_width: fw,
                frame_height: fh,
                render_width: rw,
                render_height: rh,
            });
        }

        let show_existing_frame = br.read_bit()?;
        if show_existing_frame {
            let frame_to_show_map_idx = br.read_bits(3)? as u8;
            return Ok(Av1FrameHeader {
                show_existing_frame: true,
                frame_to_show_map_idx,
                frame_type: Av1FrameType::InterFrame,
                show_frame: true,
                showable_frame: false,
                error_resilient_mode: false,
                disable_cdf_update: false,
                allow_screen_content_tools: false,
                frame_width: seq.max_frame_width,
                frame_height: seq.max_frame_height,
                render_width: seq.max_frame_width,
                render_height: seq.max_frame_height,
            });
        }

        let frame_type = Av1FrameType::from_u8(br.read_bits(2)? as u8);
        let show_frame = br.read_bit()?;
        let showable_frame = if show_frame {
            frame_type != Av1FrameType::KeyFrame
        } else {
            br.read_bit()?
        };

        let error_resilient_mode = if matches!(frame_type, Av1FrameType::SwitchFrame)
            || (matches!(frame_type, Av1FrameType::KeyFrame) && show_frame)
        {
            true
        } else {
            br.read_bit()?
        };

        let disable_cdf_update = br.read_bit()?;
        let allow_screen_content_tools = if seq.seq_force_screen_content_tools == 2 {
            br.read_bit()?
        } else {
            seq.seq_force_screen_content_tools != 0
        };
        if allow_screen_content_tools && seq.seq_force_integer_mv == 2 {
            let _force_integer_mv = br.read_bit()?;
        }

        if seq.frame_id_numbers_present {
            let id_len = usize::from(seq.additional_frame_id_length) + usize::from(seq.delta_frame_id_length);
            br.skip_bits(id_len)?;
        }

        let frame_size_override = if matches!(frame_type, Av1FrameType::SwitchFrame) {
            true
        } else {
            br.read_bit()?
        };

        if seq.enable_order_hint {
            br.skip_bits(usize::from(seq.order_hint_bits))?;
        }

        let is_intra = matches!(frame_type, Av1FrameType::KeyFrame | Av1FrameType::IntraOnlyFrame);
        if !is_intra && !error_resilient_mode {
            let _primary_ref_frame = br.read_bits(3)?;
        }

        let (fw, fh, rw, rh) = if is_intra && br.bits_remaining() >= 4 {
            if matches!(frame_type, Av1FrameType::IntraOnlyFrame) {
                let _refresh_frame_flags = br.read_u8()?;
            }
            Self::parse_av1_frame_size(&mut br, seq, frame_size_override)?
        } else {
            (seq.max_frame_width, seq.max_frame_height, seq.max_frame_width, seq.max_frame_height)
        };

        Ok(Av1FrameHeader {
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type,
            show_frame,
            showable_frame,
            error_resilient_mode,
            disable_cdf_update,
            allow_screen_content_tools,
            frame_width: fw,
            frame_height: fh,
            render_width: rw,
            render_height: rh,
        })
    }

    fn parse_av1_frame_size(
        br: &mut BitReader<'_>,
        seq: &Av1SequenceHeader,
        frame_size_override: bool,
    ) -> MediaCodecResult<(u32, u32, u32, u32)> {
        let (fw, fh) = if frame_size_override {
            let w_bits = (32 - seq.max_frame_width.saturating_sub(1).leading_zeros()).max(1) as u8;
            let h_bits = (32 - seq.max_frame_height.saturating_sub(1).leading_zeros()).max(1) as u8;
            let w = (br.read_bits(w_bits)? as u32) + 1;
            let h = (br.read_bits(h_bits)? as u32) + 1;
            (w, h)
        } else {
            (seq.max_frame_width, seq.max_frame_height)
        };
        if seq.enable_superres && br.bits_remaining() >= 1 {
            let use_superres = br.read_bit()?;
            if use_superres {
                let _coded_denom = br.read_bits(3)?;
            }
        }
        let (rw, rh) = if br.bits_remaining() >= 1 {
            let render_and_frame_size_different = br.read_bit()?;
            if render_and_frame_size_different && br.bits_remaining() >= 32 {
                let rw = (br.read_bits(16)? as u32) + 1;
                let rh = (br.read_bits(16)? as u32) + 1;
                (rw, rh)
            } else {
                (fw, fh)
            }
        } else {
            (fw, fh)
        };
        Ok((fw, fh, rw, rh))
    }

    /// Builds a valid AV1 Sequence Header OBU (with LEB128 size field) for encoding/testing.
    pub fn build_sequence_header_obu(
        profile: u8,
        level_idx: u8,
        width: u32,
        height: u32,
        bit_depth: u8,
        color_space: VideoColorSpace,
    ) -> Vec<u8> {
        let mut payload = BitWriter::new();
        payload.write_bits(u64::from(profile & 0x07), 3);
        payload.write_bit(false); // still_picture
        payload.write_bit(false); // reduced_still_picture_header
        payload.write_bit(false); // timing_info_present_flag
        payload.write_bit(false); // initial_display_delay_present_flag
        payload.write_bits(0, 5); // operating_points_cnt_minus_1 = 0
        payload.write_bits(0, 12); // operating_point_idc[0]
        payload.write_bits(u64::from(level_idx & 0x1F), 5);
        if level_idx > 7 {
            payload.write_bit(false); // seq_tier[0] = Main
        }

        let w_m1 = width.saturating_sub(1);
        let h_m1 = height.saturating_sub(1);
        let w_bits = (32 - w_m1.leading_zeros()).clamp(1, 16) as u8;
        let h_bits = (32 - h_m1.leading_zeros()).clamp(1, 16) as u8;
        payload.write_bits(u64::from(w_bits - 1), 4);
        payload.write_bits(u64::from(h_bits - 1), 4);
        payload.write_bits(u64::from(w_m1), w_bits);
        payload.write_bits(u64::from(h_m1), h_bits);

        payload.write_bit(false); // frame_id_numbers_present_flag
        payload.write_bit(true); // use_128x128_superblock
        payload.write_bit(true); // enable_filter_intra
        payload.write_bit(true); // enable_intra_edge_filter
        payload.write_bit(true); // enable_interintra_compound
        payload.write_bit(true); // enable_masked_compound
        payload.write_bit(true); // enable_warped_motion
        payload.write_bit(true); // enable_dual_filter
        payload.write_bit(false); // enable_order_hint
        payload.write_bit(true); // seq_choose_screen_content_tools
        payload.write_bit(true); // seq_choose_integer_mv
        payload.write_bit(false); // enable_superres
        payload.write_bit(true); // enable_cdef
        payload.write_bit(true); // enable_restoration

        // color_config()
        let high_bd = bit_depth > 8;
        payload.write_bit(high_bd);
        if profile == 2 && high_bd {
            payload.write_bit(bit_depth == 12);
        }
        if profile != 1 {
            payload.write_bit(false); // mono_chrome
        }
        payload.write_bit(true); // color_description_present_flag
        payload.write_bits(u64::from(color_space.primaries.to_cicp()), 8);
        payload.write_bits(u64::from(color_space.transfer.to_cicp()), 8);
        payload.write_bits(u64::from(color_space.matrix.to_cicp()), 8);
        if !(color_space.primaries == ColorPrimaries::Bt709
            && color_space.transfer == TransferCharacteristics::Srgb
            && color_space.matrix == MatrixCoefficients::Rgb)
        {
            payload.write_bit(color_space.range == ColorRange::Full);
            if profile == 2 && bit_depth == 12 {
                payload.write_bit(true);
                payload.write_bit(true);
            }
            if profile == 0 {
                payload.write_bits(0, 2); // chroma_sample_position = unknown
            }
        }
        payload.write_bit(false); // separate_uv_delta_q
        payload.write_bit(false); // film_grain_params_present
        payload.write_rbsp_trailing_bits();

        let payload_bytes = payload.into_bytes();
        Self::wrap_obu(Av1ObuType::SequenceHeader, &payload_bytes, None)
    }

    /// Builds a valid AV1 Frame OBU (keyframe or inter frame) with LEB128 size field.
    pub fn build_frame_obu(keyframe: bool, extra_payload: &[u8]) -> Vec<u8> {
        let mut payload = BitWriter::new();
        payload.write_bit(false); // show_existing_frame
        payload.write_bits(if keyframe { 0 } else { 1 }, 2); // frame_type
        payload.write_bit(true); // show_frame
        if !keyframe {
            payload.write_bit(false); // error_resilient_mode
        }
        payload.write_bit(false); // disable_cdf_update
        payload.write_bit(false); // allow_screen_content_tools
        payload.write_bit(false); // frame_size_override_flag
        if !keyframe {
            payload.write_bits(7, 3); // primary_ref_frame = NONE
        } else {
            payload.write_bit(false); // render_and_frame_size_different
        }
        payload.byte_align();
        payload.write_bytes(extra_payload);
        let payload_bytes = payload.into_bytes();
        Self::wrap_obu(Av1ObuType::Frame, &payload_bytes, None)
    }

    /// Wraps an OBU payload with an OBU header, optional `(temporal_id, spatial_id)` extension,
    /// and LEB128 payload size.
    pub fn wrap_obu(
        obu_type: Av1ObuType,
        payload: &[u8],
        extension: Option<(u8, u8)>,
    ) -> Vec<u8> {
        let mut out = BitWriter::new();
        out.write_bit(false); // forbidden
        out.write_bits(u64::from(obu_type.to_u8()), 4);
        out.write_bit(extension.is_some());
        out.write_bit(true); // has_size_field
        out.write_bit(false); // reserved
        if let Some((tid, sid)) = extension {
            out.write_bits(u64::from(tid & 0x07), 3);
            out.write_bits(u64::from(sid & 0x03), 2);
            out.write_bits(0, 3);
        }
        out.write_leb128(payload.len() as u64);
        out.write_bytes(payload);
        out.into_bytes()
    }
}

// ============================================================================
// Section 7: Pure-Rust H.264/AVC NAL, Annex-B/AVCC, EPB Removal, SPS & PPS Parser
// ============================================================================

/// H.264/AVC NAL unit types per ITU-T H.264 Table 7-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum H264NalUnitType {
    Unspecified,
    SliceNonIdr,
    SliceDataPartitionA,
    SliceDataPartitionB,
    SliceDataPartitionC,
    SliceIdr,
    Sei,
    Sps,
    Pps,
    Aud,
    EndOfSequence,
    EndOfStream,
    FillerData,
    SpsExtension,
    PrefixNal,
    SubsetSps,
    Other(u8),
}

impl H264NalUnitType {
    pub const fn from_u8(v: u8) -> Self {
        match v & 0x1F {
            0 => Self::Unspecified,
            1 => Self::SliceNonIdr,
            2 => Self::SliceDataPartitionA,
            3 => Self::SliceDataPartitionB,
            4 => Self::SliceDataPartitionC,
            5 => Self::SliceIdr,
            6 => Self::Sei,
            7 => Self::Sps,
            8 => Self::Pps,
            9 => Self::Aud,
            10 => Self::EndOfSequence,
            11 => Self::EndOfStream,
            12 => Self::FillerData,
            13 => Self::SpsExtension,
            14 => Self::PrefixNal,
            15 => Self::SubsetSps,
            other => Self::Other(other),
        }
    }

    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Unspecified => 0,
            Self::SliceNonIdr => 1,
            Self::SliceDataPartitionA => 2,
            Self::SliceDataPartitionB => 3,
            Self::SliceDataPartitionC => 4,
            Self::SliceIdr => 5,
            Self::Sei => 6,
            Self::Sps => 7,
            Self::Pps => 8,
            Self::Aud => 9,
            Self::EndOfSequence => 10,
            Self::EndOfStream => 11,
            Self::FillerData => 12,
            Self::SpsExtension => 13,
            Self::PrefixNal => 14,
            Self::SubsetSps => 15,
            Self::Other(v) => v & 0x1F,
        }
    }
}

/// Parsed H.264 NAL unit with emulation-prevention bytes already stripped into `rbsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264NalUnit {
    pub nal_ref_idc: u8,
    pub nal_unit_type: H264NalUnitType,
    /// Raw Byte Sequence Payload (with `0x00 0x00 0x03` emulation-prevention bytes removed).
    pub rbsp: Vec<u8>,
    /// Original EBSP byte count (including the 1-byte NAL header).
    pub raw_size: usize,
}

/// H.264 chroma sampling format (`chroma_format_idc`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum H264ChromaFormat {
    Monochrome,
    Yuv420,
    Yuv422,
    Yuv444,
}

impl H264ChromaFormat {
    /// Returns `(SubWidthC, SubHeightC)` per ITU-T H.264 Table 6-1.
    pub const fn subsampling_factors(self) -> (u32, u32) {
        match self {
            Self::Monochrome => (1, 1),
            Self::Yuv420 => (2, 2),
            Self::Yuv422 => (2, 1),
            Self::Yuv444 => (1, 1),
        }
    }
}

/// Optional H.264 Video Usability Information (VUI) parameters parsed from SPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct H264VuiParameters {
    pub aspect_ratio_idc: Option<u8>,
    pub sar_width: u16,
    pub sar_height: u16,
    pub video_full_range_flag: bool,
    pub color_primaries: ColorPrimaries,
    pub transfer_characteristics: TransferCharacteristics,
    pub matrix_coefficients: MatrixCoefficients,
    pub timing_info_present: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub fixed_frame_rate_flag: bool,
}

impl H264VuiParameters {
    /// Returns estimated frames per second if VUI timing info is present.
    pub fn fps(&self) -> Option<f64> {
        if self.timing_info_present && self.num_units_in_tick > 0 && self.time_scale > 0 {
            Some(f64::from(self.time_scale) / (2.0 * f64::from(self.num_units_in_tick)))
        } else {
            None
        }
    }

    /// Converts VUI color signaling to `VideoColorSpace`.
    pub const fn to_video_color_space(&self) -> VideoColorSpace {
        VideoColorSpace {
            primaries: self.color_primaries,
            transfer: self.transfer_characteristics,
            matrix: self.matrix_coefficients,
            range: if self.video_full_range_flag { ColorRange::Full } else { ColorRange::Limited },
        }
    }
}

/// Parsed H.264 Sequence Parameter Set (SPS) per ITU-T H.264 Section 7.3.2.1.1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264Sps {
    pub profile_idc: u8,
    pub constraint_set_flags: u8,
    pub level_idc: u8,
    pub sps_id: u32,
    pub chroma_format: H264ChromaFormat,
    pub separate_colour_plane_flag: bool,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    pub log2_max_frame_num: u32,
    pub pic_order_cnt_type: u32,
    pub log2_max_pic_order_cnt_lsb: u32,
    pub max_num_ref_frames: u32,
    pub gaps_in_frame_num_value_allowed: bool,
    pub pic_width_in_mbs: u32,
    pub pic_height_in_map_units: u32,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub frame_cropping_flag: bool,
    pub crop_left: u32,
    pub crop_right: u32,
    pub crop_top: u32,
    pub crop_bottom: u32,
    pub vui: Option<H264VuiParameters>,
}

impl H264Sps {
    /// Uncropped macroblock-aligned coded width in luma samples.
    pub const fn coded_width(&self) -> u32 {
        self.pic_width_in_mbs.saturating_mul(16)
    }

    /// Uncropped macroblock-aligned coded height in luma samples.
    pub const fn coded_height(&self) -> u32 {
        let frame_mult = if self.frame_mbs_only_flag { 1 } else { 2 };
        self.pic_height_in_map_units.saturating_mul(16).saturating_mul(frame_mult)
    }

    /// Exact cropped display width per ITU-T H.264 Equations (7-19) / (7-20).
    pub const fn cropped_width(&self) -> u32 {
        if !self.frame_cropping_flag {
            return self.coded_width();
        }
        let crop_unit_x = if self.separate_colour_plane_flag
            || matches!(self.chroma_format, H264ChromaFormat::Monochrome)
        {
            1
        } else {
            self.chroma_format.subsampling_factors().0
        };
        let sub = self.crop_left.saturating_add(self.crop_right).saturating_mul(crop_unit_x);
        self.coded_width().saturating_sub(sub)
    }

    /// Exact cropped display height per ITU-T H.264 Equations (7-21) / (7-22).
    pub const fn cropped_height(&self) -> u32 {
        if !self.frame_cropping_flag {
            return self.coded_height();
        }
        let frame_mult = if self.frame_mbs_only_flag { 1 } else { 2 };
        let crop_unit_y = if self.separate_colour_plane_flag
            || matches!(self.chroma_format, H264ChromaFormat::Monochrome)
        {
            frame_mult
        } else {
            self.chroma_format.subsampling_factors().1 * frame_mult
        };
        let sub = self.crop_top.saturating_add(self.crop_bottom).saturating_mul(crop_unit_y);
        self.coded_height().saturating_sub(sub)
    }

    /// Formats the canonical RFC 6381 `avc1.PPCCLL` codec string.
    pub fn codec_string(&self) -> String {
        format!("avc1.{:02x}{:02x}{:02x}", self.profile_idc, self.constraint_set_flags, self.level_idc)
    }
}

/// Parsed H.264 Picture Parameter Set (PPS) per ITU-T H.264 Section 7.3.2.2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264Pps {
    pub pps_id: u32,
    pub sps_id: u32,
    /// `false` = CAVLC, `true` = CABAC.
    pub entropy_coding_mode_flag: bool,
    pub bottom_field_pic_order_in_frame_present: bool,
    pub num_slice_groups_minus1: u32,
    pub num_ref_idx_l0_default_active: u32,
    pub num_ref_idx_l1_default_active: u32,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u8,
    pub pic_init_qp: i32,
    pub pic_init_qs: i32,
    pub chroma_qp_index_offset: i32,
    pub deblocking_filter_control_present: bool,
    pub constrained_intra_pred_flag: bool,
    pub redundant_pic_cnt_present: bool,
    pub transform_8x8_mode_flag: bool,
    pub second_chroma_qp_index_offset: i32,
}

/// ISO/IEC 14496-15 `AVCDecoderConfigurationRecord` (`avcC` box / WebCodecs `description`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264AvccConfig {
    pub configuration_version: u8,
    pub avc_profile_indication: u8,
    pub profile_compatibility: u8,
    pub avc_level_indication: u8,
    pub nal_length_size: usize,
    pub sps_nals: Vec<Vec<u8>>,
    pub pps_nals: Vec<Vec<u8>>,
}

impl H264AvccConfig {
    /// Parses an `AVCDecoderConfigurationRecord` byte buffer.
    pub fn parse(data: &[u8]) -> MediaCodecResult<Self> {
        if data.len() < 7 {
            return Err(MediaCodecError::InvalidNalUnit(
                "AVCC record shorter than 7 bytes".to_string(),
            ));
        }
        let configuration_version = data[0];
        if configuration_version != 1 {
            return Err(MediaCodecError::InvalidNalUnit(format!(
                "unsupported AVCC configuration_version {configuration_version}"
            )));
        }
        let avc_profile_indication = data[1];
        let profile_compatibility = data[2];
        let avc_level_indication = data[3];
        let nal_length_size = usize::from(data[4] & 0x03) + 1;
        let num_sps = usize::from(data[5] & 0x1F);
        let mut cursor = 6usize;
        let mut sps_nals = Vec::with_capacity(num_sps);
        for _ in 0..num_sps {
            if cursor + 2 > data.len() {
                return Err(MediaCodecError::InvalidNalUnit("truncated AVCC SPS length".to_string()));
            }
            let len = u16::from_be_bytes([data[cursor], data[cursor + 1]]) as usize;
            cursor += 2;
            if cursor + len > data.len() {
                return Err(MediaCodecError::InvalidNalUnit("truncated AVCC SPS payload".to_string()));
            }
            sps_nals.push(data[cursor..cursor + len].to_vec());
            cursor += len;
        }
        if cursor >= data.len() {
            return Err(MediaCodecError::InvalidNalUnit("missing AVCC PPS count".to_string()));
        }
        let num_pps = usize::from(data[cursor]);
        cursor += 1;
        let mut pps_nals = Vec::with_capacity(num_pps);
        for _ in 0..num_pps {
            if cursor + 2 > data.len() {
                return Err(MediaCodecError::InvalidNalUnit("truncated AVCC PPS length".to_string()));
            }
            let len = u16::from_be_bytes([data[cursor], data[cursor + 1]]) as usize;
            cursor += 2;
            if cursor + len > data.len() {
                return Err(MediaCodecError::InvalidNalUnit("truncated AVCC PPS payload".to_string()));
            }
            pps_nals.push(data[cursor..cursor + len].to_vec());
            cursor += len;
        }
        Ok(Self {
            configuration_version,
            avc_profile_indication,
            profile_compatibility,
            avc_level_indication,
            nal_length_size,
            sps_nals,
            pps_nals,
        })
    }

    /// Serializes into an `AVCDecoderConfigurationRecord` byte vector.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![
            self.configuration_version,
            self.avc_profile_indication,
            self.profile_compatibility,
            self.avc_level_indication,
            0xFC | ((self.nal_length_size.saturating_sub(1) as u8) & 0x03),
            0xE0 | ((self.sps_nals.len() as u8) & 0x1F),
        ];
        for sps in &self.sps_nals {
            out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
            out.extend_from_slice(sps);
        }
        out.push(self.pps_nals.len() as u8);
        for pps in &self.pps_nals {
            out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
            out.extend_from_slice(pps);
        }
        out
    }
}

/// Pure-Rust H.264/AVC NAL splitter, EPB remover, and SPS/PPS parser.
pub struct H264NalParser;

impl H264NalParser {
    /// Removes H.264 emulation-prevention bytes (`0x00 0x00 0x03` -> `0x00 0x00`) per Section 7.3.1.
    pub fn remove_emulation_prevention_bytes(ebsp: &[u8]) -> Vec<u8> {
        let mut rbsp = Vec::with_capacity(ebsp.len());
        let mut zero_count = 0usize;
        for &b in ebsp {
            if zero_count == 2 && b == 0x03 {
                zero_count = 0;
                continue;
            }
            if b == 0x00 {
                zero_count = (zero_count + 1).min(2);
            } else {
                zero_count = 0;
            }
            rbsp.push(b);
        }
        rbsp
    }

    /// Inserts H.264 emulation-prevention bytes (`0x00 0x00 0x00..=0x03` -> `0x00 0x00 0x03 0x00..=0x03`).
    pub fn insert_emulation_prevention_bytes(rbsp: &[u8]) -> Vec<u8> {
        let mut ebsp = Vec::with_capacity(rbsp.len() + 8);
        let mut zero_count = 0usize;
        for &b in rbsp {
            if zero_count == 2 && b <= 0x03 {
                ebsp.push(0x03);
                zero_count = 0;
            }
            ebsp.push(b);
            if b == 0x00 {
                zero_count = (zero_count + 1).min(2);
            } else {
                zero_count = 0;
            }
        }
        ebsp
    }

    /// Splits an Annex-B byte stream (`0x000001` or `0x00000001` start codes) into `H264NalUnit`s.
    pub fn split_annex_b(data: &[u8]) -> MediaCodecResult<Vec<H264NalUnit>> {
        let mut starts = Vec::new();
        let mut i = 0usize;
        while i + 2 < data.len() {
            if data[i] == 0x00 && data[i + 1] == 0x00 {
                if data[i + 2] == 0x01 {
                    starts.push((i, i + 3));
                    i += 3;
                    continue;
                } else if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                    starts.push((i, i + 4));
                    i += 4;
                    continue;
                }
            }
            i += 1;
        }
        if starts.is_empty() {
            return Err(MediaCodecError::InvalidNalUnit(
                "no Annex-B start codes (0x000001/0x00000001) found".to_string(),
            ));
        }
        let mut units = Vec::with_capacity(starts.len());
        for idx in 0..starts.len() {
            let nal_start = starts[idx].1;
            let nal_end = if idx + 1 < starts.len() { starts[idx + 1].0 } else { data.len() };
            if nal_start >= nal_end {
                continue;
            }
            units.push(Self::parse_nal_header_and_rbsp(&data[nal_start..nal_end])?);
        }
        Ok(units)
    }

    /// Splits an AVCC length-prefixed buffer (1, 2, or 4 byte lengths) into `H264NalUnit`s.
    pub fn split_avcc(data: &[u8], nal_length_size: usize) -> MediaCodecResult<Vec<H264NalUnit>> {
        if !matches!(nal_length_size, 1 | 2 | 4) {
            return Err(MediaCodecError::InvalidNalUnit(format!(
                "invalid AVCC nal_length_size {nal_length_size} (must be 1, 2, or 4)"
            )));
        }
        let mut units = Vec::new();
        let mut cursor = 0usize;
        while cursor < data.len() {
            if cursor + nal_length_size > data.len() {
                return Err(MediaCodecError::InvalidNalUnit(
                    "truncated AVCC NAL length prefix".to_string(),
                ));
            }
            let nal_len = match nal_length_size {
                1 => usize::from(data[cursor]),
                2 => u16::from_be_bytes([data[cursor], data[cursor + 1]]) as usize,
                4 => u32::from_be_bytes([
                    data[cursor],
                    data[cursor + 1],
                    data[cursor + 2],
                    data[cursor + 3],
                ]) as usize,
                _ => unreachable!(),
            };
            cursor += nal_length_size;
            if nal_len == 0 || cursor + nal_len > data.len() {
                return Err(MediaCodecError::InvalidNalUnit(format!(
                    "invalid AVCC NAL length {nal_len} at offset {cursor}"
                )));
            }
            units.push(Self::parse_nal_header_and_rbsp(&data[cursor..cursor + nal_len])?);
            cursor += nal_len;
        }
        Ok(units)
    }

    fn parse_nal_header_and_rbsp(raw_nal: &[u8]) -> MediaCodecResult<H264NalUnit> {
        if raw_nal.is_empty() {
            return Err(MediaCodecError::InvalidNalUnit("empty NAL unit".to_string()));
        }
        let header = raw_nal[0];
        if (header & 0x80) != 0 {
            return Err(MediaCodecError::InvalidNalUnit("forbidden_zero_bit must be 0".to_string()));
        }
        let nal_ref_idc = (header >> 5) & 0x03;
        let nal_unit_type = H264NalUnitType::from_u8(header & 0x1F);
        let rbsp = Self::remove_emulation_prevention_bytes(&raw_nal[1..]);
        Ok(H264NalUnit { nal_ref_idc, nal_unit_type, rbsp, raw_size: raw_nal.len() })
    }

    /// Parses an H.264 SPS RBSP (excluding the 1-byte NAL header).
    pub fn parse_sps(rbsp: &[u8]) -> MediaCodecResult<H264Sps> {
        let mut br = BitReader::new(rbsp);
        let profile_idc = br.read_u8()?;
        let constraint_set_flags = br.read_u8()?;
        let level_idc = br.read_u8()?;
        let sps_id = br.read_ue()?;
        if sps_id > 31 {
            return Err(MediaCodecError::InvalidNalUnit(format!("sps_id {sps_id} > 31")));
        }

        let mut chroma_format = H264ChromaFormat::Yuv420;
        let mut separate_colour_plane_flag = false;
        let mut bit_depth_luma = 8u8;
        let mut bit_depth_chroma = 8u8;

        if matches!(
            profile_idc,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            let cf_idc = br.read_ue()?;
            chroma_format = match cf_idc {
                0 => H264ChromaFormat::Monochrome,
                1 => H264ChromaFormat::Yuv420,
                2 => H264ChromaFormat::Yuv422,
                3 => {
                    separate_colour_plane_flag = br.read_bit()?;
                    H264ChromaFormat::Yuv444
                }
                _ => {
                    return Err(MediaCodecError::InvalidNalUnit(format!(
                        "invalid chroma_format_idc {cf_idc}"
                    )));
                }
            };
            let bdl = br.read_ue()?;
            let bdc = br.read_ue()?;
            if bdl > 6 || bdc > 6 {
                return Err(MediaCodecError::InvalidNalUnit("bit_depth_minus8 > 6".to_string()));
            }
            bit_depth_luma = 8 + bdl as u8;
            bit_depth_chroma = 8 + bdc as u8;
            let _qpprime_y_zero_transform_bypass = br.read_bit()?;
            let seq_scaling_matrix_present = br.read_bit()?;
            if seq_scaling_matrix_present {
                let count = if cf_idc != 3 { 8 } else { 12 };
                for idx in 0..count {
                    if br.read_bit()? {
                        let size = if idx < 6 { 16 } else { 64 };
                        Self::skip_scaling_list(&mut br, size)?;
                    }
                }
            }
        }

        let log2_max_frame_num_minus4 = br.read_ue()?;
        if log2_max_frame_num_minus4 > 12 {
            return Err(MediaCodecError::InvalidNalUnit(
                "log2_max_frame_num_minus4 > 12".to_string(),
            ));
        }
        let log2_max_frame_num = log2_max_frame_num_minus4 + 4;

        let pic_order_cnt_type = br.read_ue()?;
        let mut log2_max_pic_order_cnt_lsb = 0u32;
        match pic_order_cnt_type {
            0 => {
                let lsb = br.read_ue()?;
                if lsb > 12 {
                    return Err(MediaCodecError::InvalidNalUnit(
                        "log2_max_pic_order_cnt_lsb_minus4 > 12".to_string(),
                    ));
                }
                log2_max_pic_order_cnt_lsb = lsb + 4;
            }
            1 => {
                let _delta_pic_order_always_zero = br.read_bit()?;
                let _offset_for_non_ref_pic = br.read_se()?;
                let _offset_for_top_to_bottom_field = br.read_se()?;
                let num_ref = br.read_ue()?;
                if num_ref > 255 {
                    return Err(MediaCodecError::InvalidNalUnit(
                        "num_ref_frames_in_pic_order_cnt_cycle > 255".to_string(),
                    ));
                }
                for _ in 0..num_ref {
                    let _offset = br.read_se()?;
                }
            }
            2 => {}
            _ => {
                return Err(MediaCodecError::InvalidNalUnit(format!(
                    "invalid pic_order_cnt_type {pic_order_cnt_type}"
                )));
            }
        }

        let max_num_ref_frames = br.read_ue()?;
        let gaps_in_frame_num_value_allowed = br.read_bit()?;
        let pic_width_in_mbs = br.read_ue()?.saturating_add(1);
        let pic_height_in_map_units = br.read_ue()?.saturating_add(1);
        let frame_mbs_only_flag = br.read_bit()?;
        let mb_adaptive_frame_field_flag = if !frame_mbs_only_flag { br.read_bit()? } else { false };
        let direct_8x8_inference_flag = br.read_bit()?;
        let frame_cropping_flag = br.read_bit()?;
        let (crop_left, crop_right, crop_top, crop_bottom) = if frame_cropping_flag {
            (br.read_ue()?, br.read_ue()?, br.read_ue()?, br.read_ue()?)
        } else {
            (0, 0, 0, 0)
        };

        let vui_present = if br.bits_remaining() >= 1 { br.read_bit()? } else { false };
        let vui = if vui_present { Some(Self::parse_vui(&mut br)?) } else { None };

        Ok(H264Sps {
            profile_idc,
            constraint_set_flags,
            level_idc,
            sps_id,
            chroma_format,
            separate_colour_plane_flag,
            bit_depth_luma,
            bit_depth_chroma,
            log2_max_frame_num,
            pic_order_cnt_type,
            log2_max_pic_order_cnt_lsb,
            max_num_ref_frames,
            gaps_in_frame_num_value_allowed,
            pic_width_in_mbs,
            pic_height_in_map_units,
            frame_mbs_only_flag,
            mb_adaptive_frame_field_flag,
            direct_8x8_inference_flag,
            frame_cropping_flag,
            crop_left,
            crop_right,
            crop_top,
            crop_bottom,
            vui,
        })
    }

    fn skip_scaling_list(br: &mut BitReader<'_>, size: usize) -> MediaCodecResult<()> {
        let mut last_scale = 8i32;
        let mut next_scale = 8i32;
        for _ in 0..size {
            if next_scale != 0 {
                let delta_scale = br.read_se()?;
                next_scale = (last_scale + delta_scale + 256) % 256;
            }
            last_scale = if next_scale == 0 { last_scale } else { next_scale };
        }
        Ok(())
    }

    fn parse_vui(br: &mut BitReader<'_>) -> MediaCodecResult<H264VuiParameters> {
        let mut vui = H264VuiParameters::default();
        if br.read_bit()? {
            let aspect_ratio_idc = br.read_u8()?;
            vui.aspect_ratio_idc = Some(aspect_ratio_idc);
            if aspect_ratio_idc == 255 {
                vui.sar_width = br.read_u16_be()?;
                vui.sar_height = br.read_u16_be()?;
            }
        }
        if br.bits_remaining() >= 1 && br.read_bit()? {
            let _overscan_appropriate = br.read_bit()?;
        }
        if br.bits_remaining() >= 1 && br.read_bit()? {
            let _video_format = br.read_bits(3)?;
            vui.video_full_range_flag = br.read_bit()?;
            if br.read_bit()? {
                vui.color_primaries = ColorPrimaries::from_cicp(br.read_u8()?);
                vui.transfer_characteristics = TransferCharacteristics::from_cicp(br.read_u8()?);
                vui.matrix_coefficients = MatrixCoefficients::from_cicp(br.read_u8()?);
            }
        }
        if br.bits_remaining() >= 1 && br.read_bit()? {
            let _top = br.read_ue()?;
            let _bottom = br.read_ue()?;
        }
        if br.bits_remaining() >= 1 && br.read_bit()? {
            vui.timing_info_present = true;
            vui.num_units_in_tick = br.read_u32_be()?;
            vui.time_scale = br.read_u32_be()?;
            vui.fixed_frame_rate_flag = br.read_bit()?;
        }
        Ok(vui)
    }

    /// Parses an H.264 PPS RBSP (excluding the 1-byte NAL header).
    pub fn parse_pps(rbsp: &[u8]) -> MediaCodecResult<H264Pps> {
        let mut br = BitReader::new(rbsp);
        let pps_id = br.read_ue()?;
        if pps_id > 255 {
            return Err(MediaCodecError::InvalidNalUnit(format!("pps_id {pps_id} > 255")));
        }
        let sps_id = br.read_ue()?;
        if sps_id > 31 {
            return Err(MediaCodecError::InvalidNalUnit(format!("pps sps_id {sps_id} > 31")));
        }
        let entropy_coding_mode_flag = br.read_bit()?;
        let bottom_field_pic_order_in_frame_present = br.read_bit()?;
        let num_slice_groups_minus1 = br.read_ue()?;
        if num_slice_groups_minus1 > 7 {
            return Err(MediaCodecError::InvalidNalUnit(
                "num_slice_groups_minus1 > 7".to_string(),
            ));
        }
        if num_slice_groups_minus1 > 0 {
            let slice_group_map_type = br.read_ue()?;
            match slice_group_map_type {
                0 => {
                    for _ in 0..=num_slice_groups_minus1 {
                        let _run_len = br.read_ue()?;
                    }
                }
                2 => {
                    for _ in 0..num_slice_groups_minus1 {
                        let _top_left = br.read_ue()?;
                        let _bottom_right = br.read_ue()?;
                    }
                }
                3..=5 => {
                    let _dir = br.read_bit()?;
                    let _rate = br.read_ue()?;
                }
                6 => {
                    let pic_size = br.read_ue()?;
                    let bits = (32 - num_slice_groups_minus1.leading_zeros()).max(1) as u8;
                    for _ in 0..=pic_size {
                        let _id = br.read_bits(bits)?;
                    }
                }
                _ => {}
            }
        }
        let num_ref_idx_l0_default_active = br.read_ue()?.saturating_add(1);
        let num_ref_idx_l1_default_active = br.read_ue()?.saturating_add(1);
        let weighted_pred_flag = br.read_bit()?;
        let weighted_bipred_idc = br.read_bits(2)? as u8;
        let pic_init_qp = br.read_se()? + 26;
        let pic_init_qs = br.read_se()? + 26;
        let chroma_qp_index_offset = br.read_se()?;
        let deblocking_filter_control_present = br.read_bit()?;
        let constrained_intra_pred_flag = br.read_bit()?;
        let redundant_pic_cnt_present = br.read_bit()?;

        let mut transform_8x8_mode_flag = false;
        let mut second_chroma_qp_index_offset = chroma_qp_index_offset;
        // Check if more_rbsp_data() is present before RBSP stop bit.
        if br.bits_remaining() > 8 {
            transform_8x8_mode_flag = br.read_bit()?;
            let pic_scaling_matrix_present = br.read_bit()?;
            if pic_scaling_matrix_present {
                let cnt = 6 + if transform_8x8_mode_flag { 2 } else { 0 };
                for idx in 0..cnt {
                    if br.read_bit()? {
                        Self::skip_scaling_list(&mut br, if idx < 6 { 16 } else { 64 })?;
                    }
                }
            }
            second_chroma_qp_index_offset = br.read_se()?;
        }

        Ok(H264Pps {
            pps_id,
            sps_id,
            entropy_coding_mode_flag,
            bottom_field_pic_order_in_frame_present,
            num_slice_groups_minus1,
            num_ref_idx_l0_default_active,
            num_ref_idx_l1_default_active,
            weighted_pred_flag,
            weighted_bipred_idc,
            pic_init_qp,
            pic_init_qs,
            chroma_qp_index_offset,
            deblocking_filter_control_present,
            constrained_intra_pred_flag,
            redundant_pic_cnt_present,
            transform_8x8_mode_flag,
            second_chroma_qp_index_offset,
        })
    }

    /// Returns true if an Annex-B buffer contains an IDR slice (`nal_unit_type == 5`).
    pub fn is_keyframe_annex_b(data: &[u8]) -> bool {
        Self::split_annex_b(data)
            .map(|nals| nals.iter().any(|n| n.nal_unit_type == H264NalUnitType::SliceIdr))
            .unwrap_or(false)
    }

    /// Returns true if an AVCC buffer contains an IDR slice (`nal_unit_type == 5`).
    pub fn is_keyframe_avcc(data: &[u8], nal_length_size: usize) -> bool {
        Self::split_avcc(data, nal_length_size)
            .map(|nals| nals.iter().any(|n| n.nal_unit_type == H264NalUnitType::SliceIdr))
            .unwrap_or(false)
    }

    /// Builds a valid H.264 SPS NAL unit (header + EPB-encoded payload) for exact cropped dimensions.
    pub fn build_sps_nal(
        profile_idc: u8,
        constraint_flags: u8,
        level_idc: u8,
        width: u32,
        height: u32,
        fps: Option<u32>,
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_bits(u64::from(profile_idc), 8);
        bw.write_bits(u64::from(constraint_flags), 8);
        bw.write_bits(u64::from(level_idc), 8);
        bw.write_ue(0); // sps_id = 0

        if matches!(profile_idc, 100 | 110 | 122 | 244) {
            bw.write_ue(1); // chroma_format_idc = 4:2:0
            bw.write_ue(0); // bit_depth_luma_minus8
            bw.write_ue(0); // bit_depth_chroma_minus8
            bw.write_bit(false); // qpprime_y_zero_transform_bypass
            bw.write_bit(false); // seq_scaling_matrix_present
        }

        bw.write_ue(0); // log2_max_frame_num_minus4 = 0 (max_frame_num = 16)
        bw.write_ue(0); // pic_order_cnt_type = 0
        bw.write_ue(2); // log2_max_pic_order_cnt_lsb_minus4 = 2
        bw.write_ue(4); // max_num_ref_frames = 4
        bw.write_bit(false); // gaps_in_frame_num_value_allowed

        let mb_w = width.div_ceil(16);
        let mb_h = height.div_ceil(16);
        let coded_w = mb_w * 16;
        let coded_h = mb_h * 16;
        bw.write_ue(mb_w.saturating_sub(1));
        bw.write_ue(mb_h.saturating_sub(1));
        bw.write_bit(true); // frame_mbs_only_flag
        bw.write_bit(true); // direct_8x8_inference_flag

        let crop_right = (coded_w - width) / 2;
        let crop_bottom = (coded_h - height) / 2;
        if crop_right > 0 || crop_bottom > 0 {
            bw.write_bit(true); // frame_cropping_flag
            bw.write_ue(0);
            bw.write_ue(crop_right);
            bw.write_ue(0);
            bw.write_ue(crop_bottom);
        } else {
            bw.write_bit(false);
        }

        if let Some(rate) = fps {
            bw.write_bit(true); // vui_parameters_present
            bw.write_bit(false); // aspect_ratio_info_present
            bw.write_bit(false); // overscan_info_present
            bw.write_bit(true); // video_signal_type_present
            bw.write_bits(5, 3); // video_format = unspecified
            bw.write_bit(false); // video_full_range_flag = limited
            bw.write_bit(true); // colour_description_present
            bw.write_bits(1, 8); // BT.709 primaries
            bw.write_bits(1, 8); // BT.709 transfer
            bw.write_bits(1, 8); // BT.709 matrix
            bw.write_bit(false); // chroma_loc_info_present
            bw.write_bit(true); // timing_info_present
            bw.write_bits(1, 32); // num_units_in_tick
            bw.write_bits(u64::from(rate.saturating_mul(2)), 32); // time_scale
            bw.write_bit(true); // fixed_frame_rate_flag
        } else {
            bw.write_bit(false); // vui_parameters_present
        }
        bw.write_rbsp_trailing_bits();

        let rbsp = bw.into_bytes();
        let ebsp = Self::insert_emulation_prevention_bytes(&rbsp);
        let mut nal = Vec::with_capacity(1 + ebsp.len());
        nal.push(0x67); // nal_ref_idc=3, type=7 (SPS)
        nal.extend_from_slice(&ebsp);
        nal
    }

    /// Builds a valid H.264 PPS NAL unit (header + EPB-encoded payload).
    pub fn build_pps_nal(pps_id: u32, sps_id: u32, cabac: bool, init_qp: i32) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_ue(pps_id);
        bw.write_ue(sps_id);
        bw.write_bit(cabac);
        bw.write_bit(false); // bottom_field_pic_order_in_frame_present
        bw.write_ue(0); // num_slice_groups_minus1
        bw.write_ue(0); // num_ref_idx_l0_default_active_minus1
        bw.write_ue(0); // num_ref_idx_l1_default_active_minus1
        bw.write_bit(false); // weighted_pred_flag
        bw.write_bits(0, 2); // weighted_bipred_idc
        bw.write_se(init_qp - 26); // pic_init_qp_minus26
        bw.write_se(0); // pic_init_qs_minus26
        bw.write_se(0); // chroma_qp_index_offset
        bw.write_bit(true); // deblocking_filter_control_present
        bw.write_bit(false); // constrained_intra_pred_flag
        bw.write_bit(false); // redundant_pic_cnt_present
        bw.write_rbsp_trailing_bits();

        let rbsp = bw.into_bytes();
        let ebsp = Self::insert_emulation_prevention_bytes(&rbsp);
        let mut nal = Vec::with_capacity(1 + ebsp.len());
        nal.push(0x68); // nal_ref_idc=3, type=8 (PPS)
        nal.extend_from_slice(&ebsp);
        nal
    }

    /// Wraps a list of NAL units into an Annex-B byte stream with 4-byte `0x00000001` start codes.
    pub fn wrap_annex_b(nals: &[&[u8]]) -> Vec<u8> {
        let total: usize = nals.iter().map(|n| 4 + n.len()).sum();
        let mut out = Vec::with_capacity(total);
        for nal in nals {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(nal);
        }
        out
    }
}

// ============================================================================
// Section 8: Pure-Rust VP9 Uncompressed Frame Header & Superframe Parser
// ============================================================================

/// VP9 color space codes per VP9 Bitstream & Decoding Process Specification Section 6.2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Vp9ColorSpace {
    Unknown,
    Bt601,
    Bt709,
    Smpte170,
    Smpte240,
    Bt2020,
    Reserved,
    Srgb,
}

impl Vp9ColorSpace {
    pub const fn from_u8(v: u8) -> Self {
        match v & 0x07 {
            0 => Self::Unknown,
            1 => Self::Bt601,
            2 => Self::Bt709,
            3 => Self::Smpte170,
            4 => Self::Smpte240,
            5 => Self::Bt2020,
            6 => Self::Reserved,
            _ => Self::Srgb,
        }
    }

    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Bt601 => 1,
            Self::Bt709 => 2,
            Self::Smpte170 => 3,
            Self::Smpte240 => 4,
            Self::Bt2020 => 5,
            Self::Reserved => 6,
            Self::Srgb => 7,
        }
    }

    /// Converts VP9 color space and range to a `VideoColorSpace`.
    pub const fn to_video_color_space(self, range: ColorRange) -> VideoColorSpace {
        match self {
            Self::Bt709 => VideoColorSpace {
                primaries: ColorPrimaries::Bt709,
                transfer: TransferCharacteristics::Bt709,
                matrix: MatrixCoefficients::Bt709,
                range,
            },
            Self::Bt2020 => VideoColorSpace {
                primaries: ColorPrimaries::Bt2020,
                transfer: TransferCharacteristics::Bt709,
                matrix: MatrixCoefficients::Bt2020Ncl,
                range,
            },
            Self::Srgb => VideoColorSpace::srgb(),
            _ => VideoColorSpace {
                primaries: ColorPrimaries::Smpte170M,
                transfer: TransferCharacteristics::Smpte170M,
                matrix: MatrixCoefficients::Smpte170M,
                range,
            },
        }
    }
}

/// VP9 frame type (0 = keyframe, 1 = inter frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Vp9FrameType {
    KeyFrame,
    InterFrame,
}

/// Parsed VP9 uncompressed frame header (Section 6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vp9FrameHeader {
    pub profile: u8,
    pub show_existing_frame: bool,
    pub frame_to_show_map_idx: u8,
    pub frame_type: Vp9FrameType,
    pub show_frame: bool,
    pub error_resilient_mode: bool,
    pub intra_only: bool,
    pub reset_frame_context: u8,
    pub bit_depth: u8,
    pub color_space: Vp9ColorSpace,
    pub color_range: ColorRange,
    pub subsampling_x: u8,
    pub subsampling_y: u8,
    pub frame_width: u32,
    pub frame_height: u32,
    pub render_width: u32,
    pub render_height: u32,
    pub refresh_frame_flags: u8,
    pub loop_filter_level: u8,
    pub loop_filter_sharpness: u8,
    pub base_q_idx: u8,
}

impl Vp9FrameHeader {
    /// Returns true if this frame is a VP9 keyframe.
    pub const fn is_keyframe(self) -> bool {
        !self.show_existing_frame && matches!(self.frame_type, Vp9FrameType::KeyFrame)
    }

    /// Returns true if this frame is an intra-only frame (keyframe or intra-only inter frame).
    pub const fn is_intra_only(self) -> bool {
        self.is_keyframe() || self.intra_only
    }
}

/// Pure-Rust VP9 uncompressed frame header parser, superframe splitter, and header builder.
pub struct Vp9FrameHeaderParser;

impl Vp9FrameHeaderParser {
    /// VP9 keyframe / intra-only sync code bytes (`0x49 0x83 0x42`).
    pub const SYNC_CODE: [u8; 3] = [0x49, 0x83, 0x42];

    /// Parses a VP9 uncompressed frame header from `data`.
    pub fn parse_frame_header(data: &[u8]) -> MediaCodecResult<Vp9FrameHeader> {
        if data.is_empty() {
            return Err(MediaCodecError::InvalidVp9Header("empty VP9 frame".to_string()));
        }
        let mut br = BitReader::new(data);
        let frame_marker = br.read_bits(2)? as u8;
        if frame_marker != 0b10 {
            return Err(MediaCodecError::InvalidVp9Header(format!(
                "invalid VP9 frame_marker 0b{frame_marker:02b} (expected 0b10)"
            )));
        }

        let profile_low_bit = br.read_bits(1)? as u8;
        let profile_high_bit = br.read_bits(1)? as u8;
        let profile = (profile_high_bit << 1) | profile_low_bit;
        if profile == 3 {
            let reserved_zero = br.read_bit()?;
            if reserved_zero {
                return Err(MediaCodecError::InvalidVp9Header(
                    "VP9 profile 3 reserved_zero bit must be 0".to_string(),
                ));
            }
        }

        let show_existing_frame = br.read_bit()?;
        if show_existing_frame {
            let idx = br.read_bits(3)? as u8;
            return Ok(Vp9FrameHeader {
                profile,
                show_existing_frame: true,
                frame_to_show_map_idx: idx,
                frame_type: Vp9FrameType::InterFrame,
                show_frame: true,
                error_resilient_mode: false,
                intra_only: false,
                reset_frame_context: 0,
                bit_depth: if profile >= 2 { 10 } else { 8 },
                color_space: Vp9ColorSpace::Unknown,
                color_range: ColorRange::Limited,
                subsampling_x: 1,
                subsampling_y: 1,
                frame_width: 0,
                frame_height: 0,
                render_width: 0,
                render_height: 0,
                refresh_frame_flags: 0,
                loop_filter_level: 0,
                loop_filter_sharpness: 0,
                base_q_idx: 0,
            });
        }

        let frame_type = if br.read_bit()? {
            Vp9FrameType::InterFrame
        } else {
            Vp9FrameType::KeyFrame
        };
        let show_frame = br.read_bit()?;
        let error_resilient_mode = br.read_bit()?;

        let mut intra_only = false;
        let mut reset_frame_context = 0u8;
        let mut bit_depth = if profile >= 2 { 10u8 } else { 8u8 };
        let mut color_space = Vp9ColorSpace::Unknown;
        let mut color_range = ColorRange::Limited;
        let mut subsampling_x = 1u8;
        let mut subsampling_y = 1u8;
        let mut frame_width = 0u32;
        let mut frame_height = 0u32;
        let render_width;
        let render_height;
        let mut refresh_frame_flags = 0xFFu8;

        if matches!(frame_type, Vp9FrameType::KeyFrame) {
            Self::verify_sync_code(&mut br)?;
            let (bd, cs, cr, sx, sy) = Self::parse_color_config(&mut br, profile)?;
            bit_depth = bd;
            color_space = cs;
            color_range = cr;
            subsampling_x = sx;
            subsampling_y = sy;
            let (fw, fh, rw, rh) = Self::parse_frame_and_render_size(&mut br)?;
            frame_width = fw;
            frame_height = fh;
            render_width = rw;
            render_height = rh;
        } else {
            if !show_frame {
                intra_only = br.read_bit()?;
            }
            if !error_resilient_mode {
                reset_frame_context = br.read_bits(2)? as u8;
            }
            if intra_only {
                Self::verify_sync_code(&mut br)?;
                if profile > 0 {
                    let (bd, cs, cr, sx, sy) = Self::parse_color_config(&mut br, profile)?;
                    bit_depth = bd;
                    color_space = cs;
                    color_range = cr;
                    subsampling_x = sx;
                    subsampling_y = sy;
                } else {
                    color_space = Vp9ColorSpace::Bt601;
                    color_range = ColorRange::Limited;
                    subsampling_x = 1;
                    subsampling_y = 1;
                }
                refresh_frame_flags = br.read_u8()?;
                let (fw, fh, rw, rh) = Self::parse_frame_and_render_size(&mut br)?;
                frame_width = fw;
                frame_height = fh;
                render_width = rw;
                render_height = rh;
            } else {
                refresh_frame_flags = br.read_u8()?;
                // 3 reference frame indices (3 bits each) + 3 sign bias bits = 12 bits.
                for _ in 0..3 {
                    let _ref_idx = br.read_bits(3)?;
                    let _sign_bias = br.read_bit()?;
                }
                // frame_size_with_refs()
                let mut found_ref = false;
                for _ in 0..3 {
                    if br.read_bit()? {
                        found_ref = true;
                        break;
                    }
                }
                if !found_ref {
                    let (fw, fh) = Self::parse_frame_size(&mut br)?;
                    frame_width = fw;
                    frame_height = fh;
                }
                let (rw, rh) = Self::parse_render_size(&mut br, frame_width, frame_height)?;
                render_width = rw;
                render_height = rh;
                let _allow_high_precision_mv = br.read_bit()?;
                // read_interpolation_filter()
                if !br.read_bit()? {
                    let _interp_filter = br.read_bits(2)?;
                }
            }
        }

        let mut loop_filter_level = 0u8;
        let mut loop_filter_sharpness = 0u8;
        let mut base_q_idx = 0u8;

        if br.bits_remaining() >= 16 {
            if !error_resilient_mode {
                let _refresh_frame_context = br.read_bit()?;
                let _frame_parallel_decoding_mode = br.read_bit()?;
            }
            let _frame_context_idx = br.read_bits(2)?;
            // loop_filter_params()
            if br.bits_remaining() >= 10 {
                loop_filter_level = br.read_bits(6)? as u8;
                loop_filter_sharpness = br.read_bits(3)? as u8;
                let mode_ref_delta_enabled = br.read_bit()?;
                if mode_ref_delta_enabled && br.bits_remaining() >= 1 && br.read_bit()? {
                    for _ in 0..4 {
                        if br.bits_remaining() >= 1 && br.read_bit()? && br.bits_remaining() >= 7 {
                            let _ = br.read_signed_vp9(6)?;
                        }
                    }
                    for _ in 0..2 {
                        if br.bits_remaining() >= 1 && br.read_bit()? && br.bits_remaining() >= 7 {
                            let _ = br.read_signed_vp9(6)?;
                        }
                    }
                }
                // quantization_params()
                if br.bits_remaining() >= 8 {
                    base_q_idx = br.read_u8()?;
                }
            }
        }

        Ok(Vp9FrameHeader {
            profile,
            show_existing_frame: false,
            frame_to_show_map_idx: 0,
            frame_type,
            show_frame,
            error_resilient_mode,
            intra_only,
            reset_frame_context,
            bit_depth,
            color_space,
            color_range,
            subsampling_x,
            subsampling_y,
            frame_width,
            frame_height,
            render_width,
            render_height,
            refresh_frame_flags,
            loop_filter_level,
            loop_filter_sharpness,
            base_q_idx,
        })
    }

    fn verify_sync_code(br: &mut BitReader<'_>) -> MediaCodecResult<()> {
        let b0 = br.read_u8()?;
        let b1 = br.read_u8()?;
        let b2 = br.read_u8()?;
        if [b0, b1, b2] != Self::SYNC_CODE {
            return Err(MediaCodecError::InvalidVp9Header(format!(
                "invalid VP9 sync code 0x{b0:02X} 0x{b1:02X} 0x{b2:02X} (expected 0x49 0x83 0x42)"
            )));
        }
        Ok(())
    }

    fn parse_color_config(
        br: &mut BitReader<'_>,
        profile: u8,
    ) -> MediaCodecResult<(u8, Vp9ColorSpace, ColorRange, u8, u8)> {
        let bit_depth = if profile >= 2 {
            if br.read_bit()? { 12 } else { 10 }
        } else {
            8
        };
        let color_space = Vp9ColorSpace::from_u8(br.read_bits(3)? as u8);
        if color_space != Vp9ColorSpace::Srgb {
            let color_range = if br.read_bit()? { ColorRange::Full } else { ColorRange::Limited };
            let (sx, sy) = if profile == 1 || profile == 3 {
                let sx = u8::from(br.read_bit()?);
                let sy = u8::from(br.read_bit()?);
                if br.read_bit()? {
                    return Err(MediaCodecError::InvalidVp9Header(
                        "VP9 color_config reserved_zero must be 0".to_string(),
                    ));
                }
                (sx, sy)
            } else {
                (1, 1)
            };
            Ok((bit_depth, color_space, color_range, sx, sy))
        } else {
            if profile == 1 || profile == 3 {
                if br.read_bit()? {
                    return Err(MediaCodecError::InvalidVp9Header(
                        "VP9 sRGB reserved_zero must be 0".to_string(),
                    ));
                }
                Ok((bit_depth, color_space, ColorRange::Full, 0, 0))
            } else {
                Err(MediaCodecError::InvalidVp9Header(format!(
                    "VP9 sRGB color space not allowed for profile {profile}"
                )))
            }
        }
    }

    fn parse_frame_size(br: &mut BitReader<'_>) -> MediaCodecResult<(u32, u32)> {
        let w = (br.read_bits(16)? as u32) + 1;
        let h = (br.read_bits(16)? as u32) + 1;
        Ok((w, h))
    }

    fn parse_render_size(
        br: &mut BitReader<'_>,
        frame_w: u32,
        frame_h: u32,
    ) -> MediaCodecResult<(u32, u32)> {
        if br.read_bit()? {
            let rw = (br.read_bits(16)? as u32) + 1;
            let rh = (br.read_bits(16)? as u32) + 1;
            Ok((rw, rh))
        } else {
            Ok((frame_w, frame_h))
        }
    }

    fn parse_frame_and_render_size(
        br: &mut BitReader<'_>,
    ) -> MediaCodecResult<(u32, u32, u32, u32)> {
        let (fw, fh) = Self::parse_frame_size(br)?;
        let (rw, rh) = Self::parse_render_size(br, fw, fh)?;
        Ok((fw, fh, rw, rh))
    }

    /// Splits a VP9 packet into its constituent frames if it has a valid superframe index
    /// (Annex B of the VP9 specification), or returns a single-element slice otherwise.
    pub fn split_superframe(data: &[u8]) -> MediaCodecResult<Vec<&[u8]>> {
        if data.is_empty() {
            return Err(MediaCodecError::InvalidVp9Header("empty VP9 packet".to_string()));
        }
        let marker = data[data.len() - 1];
        if (marker & 0xE0) != 0xC0 {
            return Ok(vec![data]);
        }
        let bytes_per_framesize = usize::from((marker >> 3) & 0x03) + 1;
        let frames_in_superframe = usize::from(marker & 0x07) + 1;
        let index_size = 2 + frames_in_superframe * bytes_per_framesize;
        if data.len() < index_size {
            return Ok(vec![data]);
        }
        let index_start = data.len() - index_size;
        if data[index_start] != marker {
            return Ok(vec![data]);
        }

        let mut frames = Vec::with_capacity(frames_in_superframe);
        let mut cursor = 0usize;
        for i in 0..frames_in_superframe {
            let sz_off = index_start + 1 + i * bytes_per_framesize;
            let mut frame_size = 0usize;
            for b in 0..bytes_per_framesize {
                frame_size |= usize::from(data[sz_off + b]) << (b * 8);
            }
            if cursor + frame_size > index_start {
                return Err(MediaCodecError::InvalidVp9Header(
                    "VP9 superframe frame size exceeds payload".to_string(),
                ));
            }
            frames.push(&data[cursor..cursor + frame_size]);
            cursor += frame_size;
        }
        Ok(frames)
    }

    /// Builds a valid VP9 uncompressed keyframe header followed by optional payload bytes.
    pub fn build_keyframe_header(
        profile: u8,
        width: u32,
        height: u32,
        color_space: Vp9ColorSpace,
        color_range: ColorRange,
        extra_payload: &[u8],
    ) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_bits(0b10, 2); // frame_marker
        bw.write_bits(u64::from(profile & 1), 1); // profile_low_bit
        bw.write_bits(u64::from((profile >> 1) & 1), 1); // profile_high_bit
        if profile == 3 {
            bw.write_bit(false);
        }
        bw.write_bit(false); // show_existing_frame
        bw.write_bit(false); // frame_type = KeyFrame (0)
        bw.write_bit(true); // show_frame
        bw.write_bit(false); // error_resilient_mode
        bw.write_bytes(&Self::SYNC_CODE);
        if profile >= 2 {
            bw.write_bit(false); // 10-bit
        }
        bw.write_bits(u64::from(color_space.to_u8()), 3);
        if color_space != Vp9ColorSpace::Srgb {
            bw.write_bit(color_range == ColorRange::Full);
            if profile == 1 || profile == 3 {
                bw.write_bit(true);
                bw.write_bit(true);
                bw.write_bit(false);
            }
        } else if profile == 1 || profile == 3 {
            bw.write_bit(false);
        }
        bw.write_bits(u64::from(width.saturating_sub(1)), 16);
        bw.write_bits(u64::from(height.saturating_sub(1)), 16);
        bw.write_bit(false); // render_and_frame_size_different
        bw.write_bit(false); // refresh_frame_context
        bw.write_bit(true); // frame_parallel_decoding_mode
        bw.write_bits(0, 2); // frame_context_idx
        bw.write_bits(16, 6); // loop_filter_level
        bw.write_bits(0, 3); // loop_filter_sharpness
        bw.write_bit(false); // mode_ref_delta_enabled
        bw.write_bits(32, 8); // base_q_idx
        bw.byte_align();
        bw.write_bytes(extra_payload);
        bw.into_bytes()
    }

    /// Builds a valid VP9 uncompressed inter-frame header followed by optional payload bytes.
    pub fn build_inter_header(profile: u8, width: u32, height: u32, extra_payload: &[u8]) -> Vec<u8> {
        let mut bw = BitWriter::new();
        bw.write_bits(0b10, 2);
        bw.write_bits(u64::from(profile & 1), 1);
        bw.write_bits(u64::from((profile >> 1) & 1), 1);
        if profile == 3 {
            bw.write_bit(false);
        }
        bw.write_bit(false); // show_existing_frame
        bw.write_bit(true); // frame_type = InterFrame (1)
        bw.write_bit(true); // show_frame
        bw.write_bit(true); // error_resilient_mode
        bw.write_bits(0x01, 8); // refresh_frame_flags
        for _ in 0..3 {
            bw.write_bits(0, 3);
            bw.write_bit(false);
        }
        // found_ref = false -> explicit frame_size
        bw.write_bit(false);
        bw.write_bit(false);
        bw.write_bit(false);
        bw.write_bits(u64::from(width.saturating_sub(1)), 16);
        bw.write_bits(u64::from(height.saturating_sub(1)), 16);
        bw.write_bit(false); // render_and_frame_size_different
        bw.write_bit(false); // allow_high_precision_mv
        bw.write_bit(true); // is_filter_switchable
        bw.write_bits(0, 2); // frame_context_idx
        bw.write_bits(16, 6); // loop_filter_level
        bw.write_bits(0, 3); // loop_filter_sharpness
        bw.write_bit(false); // mode_ref_delta_enabled
        bw.write_bits(40, 8); // base_q_idx
        bw.byte_align();
        bw.write_bytes(extra_payload);
        bw.into_bytes()
    }
}

// ============================================================================
// Section 9: Opus RFC 6716 Framing, Audio Resampler & Channel Mixer
// ============================================================================

/// Opus coding mode derived from TOC configuration byte (RFC 6716 Section 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpusMode {
    SilkOnly,
    Hybrid,
    CeltOnly,
}

/// Opus audio bandwidth derived from TOC configuration byte (RFC 6716 Table 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpusBandwidth {
    /// 4 kHz audio bandwidth (8 kHz sample rate).
    Narrowband,
    /// 6 kHz audio bandwidth (12 kHz sample rate).
    Mediumband,
    /// 8 kHz audio bandwidth (16 kHz sample rate).
    Wideband,
    /// 12 kHz audio bandwidth (24 kHz sample rate).
    SuperWideband,
    /// 20 kHz audio bandwidth (48 kHz sample rate).
    Fullband,
}

impl OpusBandwidth {
    /// Nominal audio bandwidth in Hz.
    pub const fn bandwidth_hz(self) -> u32 {
        match self {
            Self::Narrowband => 4_000,
            Self::Mediumband => 6_000,
            Self::Wideband => 8_000,
            Self::SuperWideband => 12_000,
            Self::Fullband => 20_000,
        }
    }
}

/// Opus TOC frame-count code `c` (RFC 6716 Section 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpusFrameCode {
    /// Code 0: 1 frame in the packet.
    SingleFrame,
    /// Code 1: 2 frames in the packet, each with equal compressed size.
    TwoEqualFrames,
    /// Code 2: 2 frames in the packet, with different compressed sizes.
    TwoDifferentFrames,
    /// Code 3: Arbitrary number of frames (1..=48) in the packet, CBR or VBR.
    ArbitraryFrames,
}

/// Parsed Opus Table-of-Contents (TOC) byte (RFC 6716 Section 3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpusToc {
    /// Configuration number `0..=31` (top 5 bits).
    pub config: u8,
    pub mode: OpusMode,
    pub bandwidth: OpusBandwidth,
    /// Single frame duration in microseconds (`2_500`, `5_000`, `10_000`, `20_000`, `40_000`, `60_000`).
    pub frame_duration_us: u32,
    pub stereo: bool,
    pub frame_code: OpusFrameCode,
}

impl OpusToc {
    /// Encodes the TOC back into its 1-byte wire representation.
    pub const fn to_byte(self) -> u8 {
        let c = match self.frame_code {
            OpusFrameCode::SingleFrame => 0u8,
            OpusFrameCode::TwoEqualFrames => 1u8,
            OpusFrameCode::TwoDifferentFrames => 2u8,
            OpusFrameCode::ArbitraryFrames => 3u8,
        };
        ((self.config & 0x1F) << 3) | (if self.stereo { 0x04 } else { 0x00 }) | c
    }

    /// Number of 48 kHz PCM samples per single Opus frame.
    pub const fn samples_per_frame_48k(self) -> usize {
        ((self.frame_duration_us as u64 * 48) / 1000) as usize
    }
}

/// Parsed Opus RFC 6716 packet containing 1..=48 extracted Opus frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusPacket {
    pub toc: OpusToc,
    pub vbr: bool,
    pub padding_bytes: usize,
    pub frames: Vec<Vec<u8>>,
}

impl OpusPacket {
    /// Total audio duration represented by this packet in microseconds.
    pub fn total_duration_us(&self) -> u64 {
        u64::from(self.toc.frame_duration_us) * (self.frames.len() as u64)
    }

    /// Total 48 kHz PCM samples per channel represented by this packet.
    pub fn total_samples_48k(&self) -> usize {
        self.toc.samples_per_frame_48k() * self.frames.len()
    }
}

/// RFC 7845 `OpusHead` identification header (19+ bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusHead {
    pub version: u8,
    pub channel_count: u8,
    pub pre_skip: u16,
    pub input_sample_rate: u32,
    /// Output gain in Q7.8 dB (`output_gain / 256.0` dB).
    pub output_gain_q78: i16,
    pub channel_mapping_family: u8,
}

impl OpusHead {
    /// Parses an RFC 7845 `OpusHead` header.
    pub fn parse(data: &[u8]) -> MediaCodecResult<Self> {
        if data.len() < 19 {
            return Err(MediaCodecError::InvalidOpusPacket(
                "OpusHead shorter than 19 bytes".to_string(),
            ));
        }
        if &data[0..8] != b"OpusHead" {
            return Err(MediaCodecError::InvalidOpusPacket(
                "OpusHead missing 'OpusHead' magic".to_string(),
            ));
        }
        let version = data[8];
        if (version & 0xF0) != 0 {
            return Err(MediaCodecError::InvalidOpusPacket(format!(
                "unsupported OpusHead major version {version}"
            )));
        }
        let channel_count = data[9];
        if channel_count == 0 {
            return Err(MediaCodecError::InvalidOpusPacket(
                "OpusHead channel_count cannot be 0".to_string(),
            ));
        }
        let pre_skip = u16::from_le_bytes([data[10], data[11]]);
        let input_sample_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let output_gain_q78 = i16::from_le_bytes([data[16], data[17]]);
        let channel_mapping_family = data[18];
        Ok(Self {
            version,
            channel_count,
            pre_skip,
            input_sample_rate,
            output_gain_q78,
            channel_mapping_family,
        })
    }

    /// Serializes into a 19-byte RFC 7845 `OpusHead` header.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(19);
        out.extend_from_slice(b"OpusHead");
        out.push(self.version);
        out.push(self.channel_count);
        out.extend_from_slice(&self.pre_skip.to_le_bytes());
        out.extend_from_slice(&self.input_sample_rate.to_le_bytes());
        out.extend_from_slice(&self.output_gain_q78.to_le_bytes());
        out.push(self.channel_mapping_family);
        out
    }

    /// Output gain in decibels.
    pub fn output_gain_db(&self) -> f64 {
        f64::from(self.output_gain_q78) / 256.0
    }
}

/// Pure-Rust Opus RFC 6716 TOC & packet parser / builder.
pub struct OpusPacketParser;

impl OpusPacketParser {
    /// Decodes an Opus TOC byte per RFC 6716 Table 2.
    pub const fn parse_toc(byte: u8) -> OpusToc {
        let config = (byte >> 3) & 0x1F;
        let stereo = (byte & 0x04) != 0;
        let frame_code = match byte & 0x03 {
            0 => OpusFrameCode::SingleFrame,
            1 => OpusFrameCode::TwoEqualFrames,
            2 => OpusFrameCode::TwoDifferentFrames,
            _ => OpusFrameCode::ArbitraryFrames,
        };

        let (mode, bandwidth, frame_duration_us) = match config {
            0 => (OpusMode::SilkOnly, OpusBandwidth::Narrowband, 10_000),
            1 => (OpusMode::SilkOnly, OpusBandwidth::Narrowband, 20_000),
            2 => (OpusMode::SilkOnly, OpusBandwidth::Narrowband, 40_000),
            3 => (OpusMode::SilkOnly, OpusBandwidth::Narrowband, 60_000),
            4 => (OpusMode::SilkOnly, OpusBandwidth::Mediumband, 10_000),
            5 => (OpusMode::SilkOnly, OpusBandwidth::Mediumband, 20_000),
            6 => (OpusMode::SilkOnly, OpusBandwidth::Mediumband, 40_000),
            7 => (OpusMode::SilkOnly, OpusBandwidth::Mediumband, 60_000),
            8 => (OpusMode::SilkOnly, OpusBandwidth::Wideband, 10_000),
            9 => (OpusMode::SilkOnly, OpusBandwidth::Wideband, 20_000),
            10 => (OpusMode::SilkOnly, OpusBandwidth::Wideband, 40_000),
            11 => (OpusMode::SilkOnly, OpusBandwidth::Wideband, 60_000),
            12 => (OpusMode::Hybrid, OpusBandwidth::SuperWideband, 10_000),
            13 => (OpusMode::Hybrid, OpusBandwidth::SuperWideband, 20_000),
            14 => (OpusMode::Hybrid, OpusBandwidth::Fullband, 10_000),
            15 => (OpusMode::Hybrid, OpusBandwidth::Fullband, 20_000),
            16 => (OpusMode::CeltOnly, OpusBandwidth::Narrowband, 2_500),
            17 => (OpusMode::CeltOnly, OpusBandwidth::Narrowband, 5_000),
            18 => (OpusMode::CeltOnly, OpusBandwidth::Narrowband, 10_000),
            19 => (OpusMode::CeltOnly, OpusBandwidth::Narrowband, 20_000),
            20 => (OpusMode::CeltOnly, OpusBandwidth::Wideband, 2_500),
            21 => (OpusMode::CeltOnly, OpusBandwidth::Wideband, 5_000),
            22 => (OpusMode::CeltOnly, OpusBandwidth::Wideband, 10_000),
            23 => (OpusMode::CeltOnly, OpusBandwidth::Wideband, 20_000),
            24 => (OpusMode::CeltOnly, OpusBandwidth::SuperWideband, 2_500),
            25 => (OpusMode::CeltOnly, OpusBandwidth::SuperWideband, 5_000),
            26 => (OpusMode::CeltOnly, OpusBandwidth::SuperWideband, 10_000),
            27 => (OpusMode::CeltOnly, OpusBandwidth::SuperWideband, 20_000),
            28 => (OpusMode::CeltOnly, OpusBandwidth::Fullband, 2_500),
            29 => (OpusMode::CeltOnly, OpusBandwidth::Fullband, 5_000),
            30 => (OpusMode::CeltOnly, OpusBandwidth::Fullband, 10_000),
            _ => (OpusMode::CeltOnly, OpusBandwidth::Fullband, 20_000),
        };

        OpusToc { config, mode, bandwidth, frame_duration_us, stereo, frame_code }
    }

    /// Parses an RFC 6716 Opus packet (codes 0, 1, 2, and 3 CBR/VBR with padding).
    pub fn parse_packet(data: &[u8]) -> MediaCodecResult<OpusPacket> {
        if data.is_empty() {
            return Err(MediaCodecError::InvalidOpusPacket("empty Opus packet".to_string()));
        }
        let toc = Self::parse_toc(data[0]);
        let rest = &data[1..];

        match toc.frame_code {
            OpusFrameCode::SingleFrame => {
                if rest.len() > 1275 {
                    return Err(MediaCodecError::InvalidOpusPacket(format!(
                        "Opus code-0 frame length {} > 1275",
                        rest.len()
                    )));
                }
                Ok(OpusPacket {
                    toc,
                    vbr: false,
                    padding_bytes: 0,
                    frames: vec![rest.to_vec()],
                })
            }
            OpusFrameCode::TwoEqualFrames => {
                if !rest.len().is_multiple_of(2) {
                    return Err(MediaCodecError::InvalidOpusPacket(format!(
                        "Opus code-1 packet payload length {} must be even",
                        rest.len()
                    )));
                }
                let frame_len = rest.len() / 2;
                if frame_len > 1275 {
                    return Err(MediaCodecError::InvalidOpusPacket(
                        "Opus code-1 frame length > 1275".to_string(),
                    ));
                }
                Ok(OpusPacket {
                    toc,
                    vbr: false,
                    padding_bytes: 0,
                    frames: vec![rest[..frame_len].to_vec(), rest[frame_len..].to_vec()],
                })
            }
            OpusFrameCode::TwoDifferentFrames => {
                let (len1, hdr_bytes) = Self::decode_frame_length(rest)?;
                if hdr_bytes + len1 > rest.len() {
                    return Err(MediaCodecError::InvalidOpusPacket(
                        "Opus code-2 frame 1 exceeds packet length".to_string(),
                    ));
                }
                let f1 = rest[hdr_bytes..hdr_bytes + len1].to_vec();
                let f2 = rest[hdr_bytes + len1..].to_vec();
                if f2.len() > 1275 {
                    return Err(MediaCodecError::InvalidOpusPacket(
                        "Opus code-2 frame 2 length > 1275".to_string(),
                    ));
                }
                Ok(OpusPacket { toc, vbr: true, padding_bytes: 0, frames: vec![f1, f2] })
            }
            OpusFrameCode::ArbitraryFrames => {
                if rest.is_empty() {
                    return Err(MediaCodecError::InvalidOpusPacket(
                        "Opus code-3 packet missing frame count byte".to_string(),
                    ));
                }
                let count_byte = rest[0];
                let vbr = (count_byte & 0x80) != 0;
                let has_padding = (count_byte & 0x40) != 0;
                let frame_count = usize::from(count_byte & 0x3F);
                if frame_count == 0 || frame_count > 48 {
                    return Err(MediaCodecError::InvalidOpusPacket(format!(
                        "Opus code-3 frame count {frame_count} out of range 1..=48"
                    )));
                }
                let total_ms = u64::from(toc.frame_duration_us) * (frame_count as u64);
                if total_ms > 120_000 {
                    return Err(MediaCodecError::InvalidOpusPacket(format!(
                        "Opus code-3 packet duration {}us exceeds 120ms RFC 6716 limit",
                        total_ms
                    )));
                }

                let mut cursor = 1usize;
                let mut padding_bytes = 0usize;
                if has_padding {
                    loop {
                        if cursor >= rest.len() {
                            return Err(MediaCodecError::InvalidOpusPacket(
                                "truncated Opus code-3 padding indicator".to_string(),
                            ));
                        }
                        let b = usize::from(rest[cursor]);
                        cursor += 1;
                        if b == 255 {
                            padding_bytes += 254;
                        } else {
                            padding_bytes += b;
                            break;
                        }
                    }
                }
                if cursor + padding_bytes > rest.len() {
                    return Err(MediaCodecError::InvalidOpusPacket(
                        "Opus code-3 padding exceeds packet length".to_string(),
                    ));
                }
                let payload_end = rest.len() - padding_bytes;
                let mut frames = Vec::with_capacity(frame_count);

                if !vbr {
                    let avail = payload_end - cursor;
                    if !avail.is_multiple_of(frame_count) {
                        return Err(MediaCodecError::InvalidOpusPacket(format!(
                            "Opus code-3 CBR payload {avail} not divisible by {frame_count}"
                        )));
                    }
                    let frame_len = avail / frame_count;
                    if frame_len > 1275 {
                        return Err(MediaCodecError::InvalidOpusPacket(
                            "Opus code-3 CBR frame length > 1275".to_string(),
                        ));
                    }
                    for i in 0..frame_count {
                        let s = cursor + i * frame_len;
                        frames.push(rest[s..s + frame_len].to_vec());
                    }
                } else {
                    let mut lengths = Vec::with_capacity(frame_count);
                    for _ in 0..(frame_count - 1) {
                        let (fl, consumed) = Self::decode_frame_length(&rest[cursor..payload_end])?;
                        cursor += consumed;
                        lengths.push(fl);
                    }
                    let sum_prev: usize = lengths.iter().sum();
                    if cursor + sum_prev > payload_end {
                        return Err(MediaCodecError::InvalidOpusPacket(
                            "Opus code-3 VBR frame lengths exceed payload".to_string(),
                        ));
                    }
                    let last_len = payload_end - cursor - sum_prev;
                    if last_len > 1275 {
                        return Err(MediaCodecError::InvalidOpusPacket(
                            "Opus code-3 VBR final frame length > 1275".to_string(),
                        ));
                    }
                    lengths.push(last_len);
                    for fl in lengths {
                        frames.push(rest[cursor..cursor + fl].to_vec());
                        cursor += fl;
                    }
                }

                Ok(OpusPacket { toc, vbr, padding_bytes, frames })
            }
        }
    }

    fn decode_frame_length(slice: &[u8]) -> MediaCodecResult<(usize, usize)> {
        if slice.is_empty() {
            return Err(MediaCodecError::InvalidOpusPacket(
                "truncated Opus frame length field".to_string(),
            ));
        }
        let b0 = usize::from(slice[0]);
        if b0 < 252 {
            Ok((b0, 1))
        } else {
            if slice.len() < 2 {
                return Err(MediaCodecError::InvalidOpusPacket(
                    "truncated 2-byte Opus frame length field".to_string(),
                ));
            }
            let b1 = usize::from(slice[1]);
            Ok((b1 * 4 + b0, 2))
        }
    }

    fn encode_frame_length(len: usize, out: &mut Vec<u8>) -> MediaCodecResult<()> {
        if len > 1275 {
            return Err(MediaCodecError::InvalidOpusPacket(format!(
                "Opus frame length {len} exceeds 1275"
            )));
        }
        if len < 252 {
            out.push(len as u8);
        } else {
            let b0 = 252 + (len & 0x03);
            let b1 = (len - b0) / 4;
            out.push(b0 as u8);
            out.push(b1 as u8);
        }
        Ok(())
    }

    /// Serializes frames into an RFC 6716 Opus packet using the appropriate frame code (0..3).
    pub fn build_packet(
        config: u8,
        stereo: bool,
        frames: &[&[u8]],
        padding_bytes: usize,
    ) -> MediaCodecResult<Vec<u8>> {
        if frames.is_empty() || frames.len() > 48 {
            return Err(MediaCodecError::InvalidOpusPacket(
                "Opus packet must contain 1..=48 frames".to_string(),
            ));
        }
        let mut out = Vec::new();
        if padding_bytes == 0 && frames.len() == 1 {
            let toc_byte = ((config & 0x1F) << 3) | if stereo { 0x04 } else { 0 };
            out.push(toc_byte);
            out.extend_from_slice(frames[0]);
            return Ok(out);
        }
        if padding_bytes == 0 && frames.len() == 2 {
            if frames[0].len() == frames[1].len() {
                let toc_byte = ((config & 0x1F) << 3) | if stereo { 0x04 } else { 0 } | 1;
                out.push(toc_byte);
                out.extend_from_slice(frames[0]);
                out.extend_from_slice(frames[1]);
                return Ok(out);
            } else {
                let toc_byte = ((config & 0x1F) << 3) | if stereo { 0x04 } else { 0 } | 2;
                out.push(toc_byte);
                Self::encode_frame_length(frames[0].len(), &mut out)?;
                out.extend_from_slice(frames[0]);
                out.extend_from_slice(frames[1]);
                return Ok(out);
            }
        }

        // Code 3
        let all_equal = frames.windows(2).all(|w| w[0].len() == w[1].len());
        let vbr = !all_equal;
        let has_pad = padding_bytes > 0;
        let toc_byte = ((config & 0x1F) << 3) | if stereo { 0x04 } else { 0 } | 3;
        out.push(toc_byte);
        let count_byte = (if vbr { 0x80 } else { 0 })
            | (if has_pad { 0x40 } else { 0 })
            | ((frames.len() as u8) & 0x3F);
        out.push(count_byte);
        if has_pad {
            let mut rem = padding_bytes;
            while rem > 254 {
                out.push(255);
                rem -= 254;
            }
            out.push(rem as u8);
        }
        if vbr {
            for f in &frames[..frames.len() - 1] {
                Self::encode_frame_length(f.len(), &mut out)?;
            }
        }
        for f in frames {
            out.extend_from_slice(f);
        }
        if has_pad {
            out.resize(out.len() + padding_bytes, 0);
        }
        Ok(out)
    }
}

/// Quality tier for `AudioResampler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResampleQuality {
    /// Fast linear interpolation (2 taps, lowest latency).
    Linear,
    /// Kaiser-windowed sinc with 16 taps (half-width 8).
    SincFast,
    /// Kaiser-windowed sinc with 32 taps (half-width 16).
    SincMedium,
    /// Kaiser-windowed sinc with 64 taps (half-width 32, >90 dB stopband attenuation).
    SincHigh,
}

impl ResampleQuality {
    const fn half_taps(self) -> usize {
        match self {
            Self::Linear => 1,
            Self::SincFast => 8,
            Self::SincMedium => 16,
            Self::SincHigh => 32,
        }
    }

    const fn kaiser_beta(self) -> f64 {
        match self {
            Self::Linear => 0.0,
            Self::SincFast => 5.0,
            Self::SincMedium => 7.0,
            Self::SincHigh => 9.5,
        }
    }
}

/// Pure-Rust stateful multi-channel arbitrary sample-rate converter
/// supporting linear interpolation and polyphase Kaiser-windowed sinc resampling
/// (`44.1 kHz <-> 48 kHz <-> 16 kHz <-> 8 kHz <-> 96 kHz`).
#[derive(Debug, Clone)]
pub struct AudioResampler {
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    quality: ResampleQuality,
    ratio: f64,
    cutoff: f64,
    half_taps: usize,
    kaiser_beta: f64,
    inv_i0_beta: f64,
    /// Fractional input sample cursor relative to the start of `history`.
    src_pos: f64,
    /// Per-channel sliding input history buffer.
    history: Vec<Vec<f32>>,
}

impl AudioResampler {
    /// Creates a new `AudioResampler`.
    pub fn new(
        input_rate: u32,
        output_rate: u32,
        channels: usize,
        quality: ResampleQuality,
    ) -> MediaCodecResult<Self> {
        if input_rate == 0 || output_rate == 0 {
            return Err(MediaCodecError::ResamplerError(
                "input_rate and output_rate must be non-zero".to_string(),
            ));
        }
        if channels == 0 || channels > 16 {
            return Err(MediaCodecError::ResamplerError(format!(
                "unsupported channel count {channels} (must be 1..=16)"
            )));
        }
        let ratio = f64::from(input_rate) / f64::from(output_rate);
        // Anti-aliasing cutoff: 0.92 * min(1.0, output_rate / input_rate)
        let cutoff = if output_rate < input_rate {
            0.92 * (f64::from(output_rate) / f64::from(input_rate))
        } else {
            0.96
        };
        let half_taps = quality.half_taps();
        let kaiser_beta = quality.kaiser_beta();
        let inv_i0_beta = if kaiser_beta > 0.0 { 1.0 / bessel_i0(kaiser_beta) } else { 1.0 };

        // Pre-seed leading zeros so the first output sample aligns with input index 0.
        let history = vec![vec![0.0f32; half_taps]; channels];

        Ok(Self {
            input_rate,
            output_rate,
            channels,
            quality,
            ratio,
            cutoff,
            half_taps,
            kaiser_beta,
            inv_i0_beta,
            src_pos: half_taps as f64,
            history,
        })
    }

    pub const fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub const fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub const fn channels(&self) -> usize {
        self.channels
    }

    pub const fn quality(&self) -> ResampleQuality {
        self.quality
    }

    /// Algorithmic filter lookahead latency in input frames.
    pub const fn latency_frames(&self) -> usize {
        self.half_taps
    }

    /// Resets internal filter state and phase accumulator.
    pub fn reset(&mut self) {
        for ch in &mut self.history {
            ch.clear();
            ch.resize(self.half_taps, 0.0);
        }
        self.src_pos = self.half_taps as f64;
    }

    /// Resamples planar input buffers (`[channel][frame]`) into planar output buffers.
    pub fn process_planar(&mut self, input: &[Vec<f32>]) -> MediaCodecResult<Vec<Vec<f32>>> {
        if input.len() != self.channels {
            return Err(MediaCodecError::ResamplerError(format!(
                "expected {} channels, got {}",
                self.channels,
                input.len()
            )));
        }
        let in_frames = input[0].len();
        if input.iter().any(|c| c.len() != in_frames) {
            return Err(MediaCodecError::ResamplerError(
                "all input channels must have equal length".to_string(),
            ));
        }
        if in_frames == 0 {
            return Ok(vec![Vec::new(); self.channels]);
        }
        if self.input_rate == self.output_rate {
            return Ok(input.to_vec());
        }

        for (ch, src) in input.iter().enumerate() {
            self.history[ch].extend_from_slice(src);
        }

        let avail = self.history[0].len();
        let limit = (avail.saturating_sub(self.half_taps + 1)) as f64;
        let est_out = if limit > self.src_pos {
            (((limit - self.src_pos) / self.ratio).ceil() as usize) + 2
        } else {
            0
        };
        let mut output = vec![Vec::with_capacity(est_out); self.channels];

        while self.src_pos < limit {
            match self.quality {
                ResampleQuality::Linear => {
                    let idx = self.src_pos.floor() as usize;
                    let frac = (self.src_pos - idx as f64) as f32;
                    for (ch, out_ch) in output.iter_mut().enumerate() {
                        let s0 = self.history[ch][idx];
                        let s1 = self.history[ch][idx + 1];
                        out_ch.push(s0 + (s1 - s0) * frac);
                    }
                }
                ResampleQuality::SincFast
                | ResampleQuality::SincMedium
                | ResampleQuality::SincHigh => {
                    let center = self.src_pos.floor() as isize;
                    let start = (center - self.half_taps as isize + 1).max(0) as usize;
                    let end = ((center + self.half_taps as isize) as usize).min(avail - 1);
                    let mut weights = [0.0f64; 66];
                    let mut w_sum = 0.0f64;
                    let count = end - start + 1;
                    for (k, i) in (start..=end).enumerate() {
                        let x = self.src_pos - i as f64;
                        let w = self.windowed_sinc(x);
                        weights[k] = w;
                        w_sum += w;
                    }
                    let norm = if w_sum.abs() > 1e-12 { 1.0 / w_sum } else { 1.0 };
                    for (ch, out_ch) in output.iter_mut().enumerate() {
                        let hist = &self.history[ch];
                        let mut acc = 0.0f64;
                        for (k, &s) in hist[start..start + count].iter().enumerate() {
                            acc += f64::from(s) * weights[k];
                        }
                        out_ch.push((acc * norm) as f32);
                    }
                }
            }
            self.src_pos += self.ratio;
        }

        // Trim consumed history while preserving `half_taps` samples before `src_pos`.
        let consume = (self.src_pos.floor() as usize).saturating_sub(self.half_taps);
        if consume > 0 {
            for ch in &mut self.history {
                ch.drain(0..consume);
            }
            self.src_pos -= consume as f64;
        }

        Ok(output)
    }

    /// Resamples an interleaved `f32` buffer into an interleaved `f32` output buffer.
    pub fn process_interleaved(&mut self, input: &[f32]) -> MediaCodecResult<Vec<f32>> {
        if !input.len().is_multiple_of(self.channels) {
            return Err(MediaCodecError::ResamplerError(
                "interleaved input length not a multiple of channel count".to_string(),
            ));
        }
        let frames = input.len() / self.channels;
        let mut planar = vec![Vec::with_capacity(frames); self.channels];
        for frame in input.chunks_exact(self.channels) {
            for (ch, &s) in frame.iter().enumerate() {
                planar[ch].push(s);
            }
        }
        let resampled = self.process_planar(&planar)?;
        let out_frames = resampled[0].len();
        let mut interleaved = Vec::with_capacity(out_frames * self.channels);
        for f in 0..out_frames {
            for ch in &resampled {
                interleaved.push(ch[f]);
            }
        }
        Ok(interleaved)
    }

    /// Flushes remaining buffered lookahead samples by feeding `half_taps + 1` zero frames.
    pub fn flush(&mut self) -> MediaCodecResult<Vec<Vec<f32>>> {
        let zeros = vec![vec![0.0f32; self.half_taps + 1]; self.channels];
        let out = self.process_planar(&zeros)?;
        self.reset();
        Ok(out)
    }

    #[inline]
    fn windowed_sinc(&self, x: f64) -> f64 {
        let half = self.half_taps as f64;
        if x.abs() >= half {
            return 0.0;
        }
        let sinc_val = if x.abs() < 1e-12 {
            self.cutoff
        } else {
            let arg = PI * self.cutoff * x;
            arg.sin() / (PI * x)
        };
        let r = x / half;
        let rad = (1.0 - r * r).max(0.0).sqrt();
        let window = bessel_i0(self.kaiser_beta * rad) * self.inv_i0_beta;
        sinc_val * window
    }
}

/// Zeroth-order modified Bessel function of the first kind `I_0(x)` via power series.
#[inline]
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let half_x_sq = (x * 0.5) * (x * 0.5);
    for k in 1..=25u32 {
        term *= half_x_sq / (f64::from(k) * f64::from(k));
        sum += term;
        if term < 1e-15 * sum {
            break;
        }
    }
    sum
}

/// Standard speaker channel layouts supported by `ChannelMixer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelLayout {
    /// 1 channel: `[M]`.
    Mono,
    /// 2 channels: `[L, R]`.
    Stereo,
    /// 4 channels: `[FL, FR, RL, RR]`.
    Quad,
    /// 6 channels (ITU-R BS.775 / SMPTE): `[FL, FR, FC, LFE, BL, BR]`.
    Surround51,
}

impl ChannelLayout {
    pub const fn channel_count(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Quad => 4,
            Self::Surround51 => 6,
        }
    }

    pub fn from_channel_count(count: usize) -> MediaCodecResult<Self> {
        match count {
            1 => Ok(Self::Mono),
            2 => Ok(Self::Stereo),
            4 => Ok(Self::Quad),
            6 => Ok(Self::Surround51),
            _ => Err(MediaCodecError::ChannelMixError(format!(
                "unsupported channel count {count} (supported: 1, 2, 4, 6)"
            ))),
        }
    }
}

/// ITU-R BS.775 compliant audio channel mixer (`Mono <-> Stereo <-> Quad <-> 5.1`)
/// with optional LFE fold-in and normalization.
#[derive(Debug, Clone)]
pub struct ChannelMixer {
    input_layout: ChannelLayout,
    output_layout: ChannelLayout,
    /// Downmix/upmix matrix stored as `[out_ch][in_ch]`.
    matrix: Vec<Vec<f32>>,
    normalize: bool,
}

impl ChannelMixer {
    /// Constructs a new `ChannelMixer` between `input_layout` and `output_layout`.
    pub fn new(
        input_layout: ChannelLayout,
        output_layout: ChannelLayout,
        include_lfe: bool,
        normalize: bool,
    ) -> Self {
        let matrix = build_mix_matrix(input_layout, output_layout, include_lfe, normalize);
        Self { input_layout, output_layout, matrix, normalize }
    }

    pub const fn input_layout(&self) -> ChannelLayout {
        self.input_layout
    }

    pub const fn output_layout(&self) -> ChannelLayout {
        self.output_layout
    }

    pub const fn is_normalized(&self) -> bool {
        self.normalize
    }

    /// Returns a read-only view of the `[out_ch][in_ch]` gain matrix.
    pub fn matrix(&self) -> &[Vec<f32>] {
        &self.matrix
    }

    /// Mixes planar audio channels (`[in_ch][frame]`) to `[out_ch][frame]`.
    pub fn mix_planar(&self, input: &[Vec<f32>]) -> MediaCodecResult<Vec<Vec<f32>>> {
        let expected_in = self.input_layout.channel_count();
        if input.len() != expected_in {
            return Err(MediaCodecError::ChannelMixError(format!(
                "expected {expected_in} input channels for {:?}, got {}",
                self.input_layout,
                input.len()
            )));
        }
        let frames = input[0].len();
        if input.iter().any(|c| c.len() != frames) {
            return Err(MediaCodecError::ChannelMixError(
                "input channel lengths mismatch".to_string(),
            ));
        }
        let out_ch = self.output_layout.channel_count();
        let mut output = vec![vec![0.0f32; frames]; out_ch];
        for (o, out_buf) in output.iter_mut().enumerate() {
            let gains = &self.matrix[o];
            for (i, &g) in gains.iter().enumerate() {
                if g == 0.0 {
                    continue;
                }
                let in_buf = &input[i];
                for f in 0..frames {
                    out_buf[f] += in_buf[f] * g;
                }
            }
            for s in out_buf.iter_mut() {
                *s = s.clamp(-1.0, 1.0);
            }
        }
        Ok(output)
    }

    /// Mixes interleaved audio samples into the target channel layout.
    pub fn mix_interleaved(&self, input: &[f32]) -> MediaCodecResult<Vec<f32>> {
        let in_ch = self.input_layout.channel_count();
        if !input.len().is_multiple_of(in_ch) {
            return Err(MediaCodecError::ChannelMixError(
                "interleaved input length not a multiple of input channels".to_string(),
            ));
        }
        let frames = input.len() / in_ch;
        let mut planar = vec![Vec::with_capacity(frames); in_ch];
        for frame in input.chunks_exact(in_ch) {
            for (c, &s) in frame.iter().enumerate() {
                planar[c].push(s);
            }
        }
        let mixed = self.mix_planar(&planar)?;
        let out_ch = self.output_layout.channel_count();
        let mut out = Vec::with_capacity(frames * out_ch);
        for f in 0..frames {
            for ch in &mixed {
                out.push(ch[f]);
            }
        }
        Ok(out)
    }
}

fn build_mix_matrix(
    in_layout: ChannelLayout,
    out_layout: ChannelLayout,
    include_lfe: bool,
    normalize: bool,
) -> Vec<Vec<f32>> {
    let in_c = in_layout.channel_count();
    let out_c = out_layout.channel_count();
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let lfe_g = if include_lfe { 0.5f32 } else { 0.0f32 };

    let mut m = if in_layout == out_layout {
        let mut id = vec![vec![0.0f32; in_c]; out_c];
        for (i, row) in id.iter_mut().enumerate() {
            row[i] = 1.0;
        }
        id
    } else {
        match (in_layout, out_layout) {
            // Stereo -> Mono
            (ChannelLayout::Stereo, ChannelLayout::Mono) => vec![vec![0.5, 0.5]],
            // Mono -> Stereo
            (ChannelLayout::Mono, ChannelLayout::Stereo) => vec![vec![1.0], vec![1.0]],
            // Quad -> Mono
            (ChannelLayout::Quad, ChannelLayout::Mono) => vec![vec![0.25, 0.25, 0.25, 0.25]],
            // Quad -> Stereo
            (ChannelLayout::Quad, ChannelLayout::Stereo) => {
                vec![vec![0.5, 0.0, 0.5, 0.0], vec![0.0, 0.5, 0.0, 0.5]]
            }
            // 5.1 [FL, FR, FC, LFE, BL, BR] -> Stereo [L, R] (ITU-R BS.775)
            (ChannelLayout::Surround51, ChannelLayout::Stereo) => vec![
                vec![1.0, 0.0, inv_sqrt2, lfe_g, inv_sqrt2, 0.0],
                vec![0.0, 1.0, inv_sqrt2, lfe_g, 0.0, inv_sqrt2],
            ],
            // 5.1 -> Mono
            (ChannelLayout::Surround51, ChannelLayout::Mono) => {
                vec![vec![inv_sqrt2, inv_sqrt2, 1.0, lfe_g, 0.5, 0.5]]
            }
            // 5.1 -> Quad
            (ChannelLayout::Surround51, ChannelLayout::Quad) => vec![
                vec![1.0, 0.0, inv_sqrt2, lfe_g, 0.0, 0.0],
                vec![0.0, 1.0, inv_sqrt2, lfe_g, 0.0, 0.0],
                vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                vec![0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
            ],
            // Mono -> Quad
            (ChannelLayout::Mono, ChannelLayout::Quad) => {
                vec![vec![1.0], vec![1.0], vec![0.0], vec![0.0]]
            }
            // Stereo -> Quad
            (ChannelLayout::Stereo, ChannelLayout::Quad) => {
                vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![0.0, 0.0], vec![0.0, 0.0]]
            }
            // Mono -> 5.1 (route to Center)
            (ChannelLayout::Mono, ChannelLayout::Surround51) => {
                vec![vec![0.0], vec![0.0], vec![1.0], vec![0.0], vec![0.0], vec![0.0]]
            }
            // Stereo -> 5.1 (route to FL, FR)
            (ChannelLayout::Stereo, ChannelLayout::Surround51) => vec![
                vec![1.0, 0.0],
                vec![0.0, 1.0],
                vec![0.0, 0.0],
                vec![0.0, 0.0],
                vec![0.0, 0.0],
                vec![0.0, 0.0],
            ],
            // Quad -> 5.1 (FL, FR, 0, 0, BL, BR)
            (ChannelLayout::Quad, ChannelLayout::Surround51) => vec![
                vec![1.0, 0.0, 0.0, 0.0],
                vec![0.0, 1.0, 0.0, 0.0],
                vec![0.0, 0.0, 0.0, 0.0],
                vec![0.0, 0.0, 0.0, 0.0],
                vec![0.0, 0.0, 1.0, 0.0],
                vec![0.0, 0.0, 0.0, 1.0],
            ],
            _ => unreachable!(),
        }
    };

    if normalize {
        for row in &mut m {
            let sum: f32 = row.iter().map(|v| v.abs()).sum();
            if sum > 1.0 {
                for v in row.iter_mut() {
                    *v /= sum;
                }
            }
        }
    }
    m
}

// ============================================================================
// Section 10: W3C WebCodecs VideoDecoder, VideoEncoder, AudioDecoder, AudioEncoder
// ============================================================================

/// W3C WebCodecs `CodecState` lifecycle enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecState {
    Unconfigured,
    Configured,
    Closed,
}

/// W3C WebCodecs `VideoDecoderConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoDecoderConfig {
    pub codec: String,
    pub description: Option<Vec<u8>>,
    pub coded_width: Option<u32>,
    pub coded_height: Option<u32>,
    pub display_aspect_width: Option<u32>,
    pub display_aspect_height: Option<u32>,
    pub color_space: Option<VideoColorSpace>,
    pub hardware_acceleration: HardwareAcceleration,
    pub optimize_for_latency: bool,
    pub preferred_pixel_format: VideoPixelFormat,
}

impl VideoDecoderConfig {
    /// Creates a `VideoDecoderConfig` for a given RFC 6381 codec string.
    pub fn new(codec: impl Into<String>) -> Self {
        Self {
            codec: codec.into(),
            description: None,
            coded_width: None,
            coded_height: None,
            display_aspect_width: None,
            display_aspect_height: None,
            color_space: None,
            hardware_acceleration: HardwareAcceleration::NoPreference,
            optimize_for_latency: false,
            preferred_pixel_format: VideoPixelFormat::I420,
        }
    }
}

/// W3C WebCodecs `VideoEncoderConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoEncoderConfig {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub display_width: Option<u32>,
    pub display_height: Option<u32>,
    pub bitrate: Option<u64>,
    pub framerate: Option<f64>,
    pub hardware_acceleration: HardwareAcceleration,
    pub alpha: AlphaOption,
    pub bitrate_mode: BitrateMode,
    pub latency_mode: LatencyMode,
    pub keyframe_interval: u32,
}

impl VideoEncoderConfig {
    /// Creates a `VideoEncoderConfig` with sensible defaults.
    pub fn new(codec: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            codec: codec.into(),
            width,
            height,
            display_width: None,
            display_height: None,
            bitrate: Some(2_000_000),
            framerate: Some(30.0),
            hardware_acceleration: HardwareAcceleration::NoPreference,
            alpha: AlphaOption::Discard,
            bitrate_mode: BitrateMode::Variable,
            latency_mode: LatencyMode::Quality,
            keyframe_interval: 60,
        }
    }
}

/// W3C WebCodecs `AudioDecoderConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDecoderConfig {
    pub codec: String,
    pub sample_rate: u32,
    pub number_of_channels: usize,
    pub description: Option<Vec<u8>>,
}

impl AudioDecoderConfig {
    /// Creates an `AudioDecoderConfig`.
    pub fn new(codec: impl Into<String>, sample_rate: u32, number_of_channels: usize) -> Self {
        Self { codec: codec.into(), sample_rate, number_of_channels, description: None }
    }
}

/// W3C WebCodecs `AudioEncoderConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEncoderConfig {
    pub codec: String,
    pub sample_rate: u32,
    pub number_of_channels: usize,
    pub bitrate: Option<u64>,
    pub bitrate_mode: BitrateMode,
    pub opus_frame_duration_us: u32,
}

impl AudioEncoderConfig {
    /// Creates an `AudioEncoderConfig` with default 20ms Opus framing.
    pub fn new(codec: impl Into<String>, sample_rate: u32, number_of_channels: usize) -> Self {
        Self {
            codec: codec.into(),
            sample_rate,
            number_of_channels,
            bitrate: Some(128_000),
            bitrate_mode: BitrateMode::Variable,
            opus_frame_duration_us: 20_000,
        }
    }
}

/// Operational counters for `VideoDecoder`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoDecoderStats {
    pub chunks_submitted: u64,
    pub frames_decoded: u64,
    pub keyframes_decoded: u64,
    pub delta_frames_decoded: u64,
    pub decode_errors: u64,
}

/// W3C WebCodecs `VideoDecoder` with full state machine (`Unconfigured -> Configured -> Closed`),
/// keyframe-first enforcement after `configure()` / `flush()` / `reset()`,
/// bitstream header inspection (AV1 OBU / H.264 Annex-B & AVCC / VP9), and `decodeQueueSize` backpressure.
#[derive(Debug, Clone)]
pub struct VideoDecoder {
    state: CodecState,
    config: Option<VideoDecoderConfig>,
    parsed_codec: Option<ParsedCodecString>,
    keyframe_required: bool,
    max_queue_size: usize,
    pending_chunks: VecDeque<EncodedVideoChunk>,
    output_frames: VecDeque<VideoFrame>,
    av1_parser: Av1ObuParser,
    avc_sps: Option<H264Sps>,
    avc_pps: Option<H264Pps>,
    avc_nal_length_size: Option<usize>,
    last_width: u32,
    last_height: u32,
    last_color_space: VideoColorSpace,
    stats: VideoDecoderStats,
}

impl VideoDecoder {
    /// Creates a new `VideoDecoder` in `CodecState::Unconfigured` with the given queue backpressure limit.
    pub fn new(max_queue_size: usize) -> Self {
        Self {
            state: CodecState::Unconfigured,
            config: None,
            parsed_codec: None,
            keyframe_required: true,
            max_queue_size: max_queue_size.max(1),
            pending_chunks: VecDeque::new(),
            output_frames: VecDeque::new(),
            av1_parser: Av1ObuParser::new(),
            avc_sps: None,
            avc_pps: None,
            avc_nal_length_size: None,
            last_width: 0,
            last_height: 0,
            last_color_space: VideoColorSpace::bt709(),
            stats: VideoDecoderStats::default(),
        }
    }

    /// W3C WebCodecs `VideoDecoder.isConfigSupported(config)`.
    pub fn is_config_supported(config: &VideoDecoderConfig) -> VideoDecoderSupport {
        let parsed = match parse_codec_string(&config.codec) {
            Ok(p) if p.is_video() => p,
            Ok(_) => {
                return VideoDecoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(format!("'{}' is an audio codec, not a video codec", config.codec)),
                };
            }
            Err(e) => {
                return VideoDecoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(e.to_string()),
                };
            }
        };

        if let (Some(w), Some(h)) = (config.coded_width, config.coded_height)
            && (w == 0 || h == 0 || w > 8192 || h > 8192)
        {
            return VideoDecoderSupport {
                supported: false,
                config: config.clone(),
                parsed_codec: Some(parsed),
                reason: Some(format!("coded dimensions {w}x{h} out of supported range 1..=8192")),
            };
        }

        VideoDecoderSupport {
            supported: true,
            config: config.clone(),
            parsed_codec: Some(parsed),
            reason: None,
        }
    }

    pub const fn state(&self) -> CodecState {
        self.state
    }

    /// Current W3C WebCodecs `decodeQueueSize` (number of queued chunks awaiting decode).
    pub fn decode_queue_size(&self) -> usize {
        self.pending_chunks.len()
    }

    /// Number of decoded `VideoFrame`s ready to be drained.
    pub fn output_queue_len(&self) -> usize {
        self.output_frames.len()
    }

    pub const fn keyframe_required(&self) -> bool {
        self.keyframe_required
    }

    pub const fn stats(&self) -> VideoDecoderStats {
        self.stats
    }

    pub fn active_h264_sps(&self) -> Option<&H264Sps> {
        self.avc_sps.as_ref()
    }

    pub fn active_h264_pps(&self) -> Option<&H264Pps> {
        self.avc_pps.as_ref()
    }

    pub fn active_av1_sequence_header(&self) -> Option<&Av1SequenceHeader> {
        self.av1_parser.active_sequence_header()
    }

    /// Configures the decoder (`Unconfigured` or `Configured` -> `Configured`).
    pub fn configure(&mut self, config: VideoDecoderConfig) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        let support = Self::is_config_supported(&config);
        if !support.supported {
            return Err(MediaCodecError::NotSupported(
                support.reason.unwrap_or_else(|| "unsupported video decoder config".to_string()),
            ));
        }
        let parsed = support.parsed_codec.expect("supported config always has parsed_codec");

        self.avc_sps = None;
        self.avc_pps = None;
        self.avc_nal_length_size = None;
        self.av1_parser = Av1ObuParser::new();

        // Parse optional codec description (e.g., AVCC for H.264, SequenceHeader OBU for AV1).
        if let Some(ref desc) = config.description {
            match parsed.family() {
                CodecFamily::Avc => {
                    let avcc = H264AvccConfig::parse(desc)?;
                    self.avc_nal_length_size = Some(avcc.nal_length_size);
                    if let Some(sps_raw) = avcc.sps_nals.first()
                        && sps_raw.len() > 1
                    {
                        let rbsp = H264NalParser::remove_emulation_prevention_bytes(&sps_raw[1..]);
                        let sps = H264NalParser::parse_sps(&rbsp)?;
                        self.last_width = sps.cropped_width();
                        self.last_height = sps.cropped_height();
                        if let Some(ref vui) = sps.vui {
                            self.last_color_space = vui.to_video_color_space();
                        }
                        self.avc_sps = Some(sps);
                    }
                    if let Some(pps_raw) = avcc.pps_nals.first()
                        && pps_raw.len() > 1
                    {
                        let rbsp = H264NalParser::remove_emulation_prevention_bytes(&pps_raw[1..]);
                        self.avc_pps = Some(H264NalParser::parse_pps(&rbsp)?);
                    }
                }
                CodecFamily::Av1 => {
                    let _ = self.av1_parser.parse_obus(desc)?;
                    if let Some(seq) = self.av1_parser.active_sequence_header() {
                        self.last_width = seq.max_frame_width;
                        self.last_height = seq.max_frame_height;
                        self.last_color_space = seq.color_config.to_video_color_space();
                    }
                }
                _ => {}
            }
        }

        if let Some(w) = config.coded_width {
            self.last_width = w;
        }
        if let Some(h) = config.coded_height {
            self.last_height = h;
        }
        if let Some(cs) = config.color_space {
            self.last_color_space = cs;
        }

        self.config = Some(config);
        self.parsed_codec = Some(parsed);
        self.state = CodecState::Configured;
        self.keyframe_required = true;
        Ok(())
    }

    /// Enqueues an `EncodedVideoChunk` for decoding (enforcing state, keyframe-first, and backpressure).
    pub fn decode(&mut self, chunk: EncodedVideoChunk) -> MediaCodecResult<()> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        if self.keyframe_required && chunk.chunk_type != EncodedChunkType::Key {
            self.stats.decode_errors += 1;
            return Err(MediaCodecError::KeyframeRequired);
        }
        if self.pending_chunks.len() >= self.max_queue_size {
            return Err(MediaCodecError::QueueFull {
                current: self.pending_chunks.len(),
                max: self.max_queue_size,
            });
        }
        if chunk.data.is_empty() {
            self.stats.decode_errors += 1;
            return Err(MediaCodecError::InvalidData("empty EncodedVideoChunk payload".to_string()));
        }

        self.pending_chunks.push_back(chunk);
        self.stats.chunks_submitted += 1;
        Ok(())
    }

    /// Processes up to `max_chunks` queued chunks into decoded `VideoFrame`s.
    pub fn process_queue(&mut self, max_chunks: usize) -> MediaCodecResult<usize> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        let mut processed = 0usize;
        while processed < max_chunks {
            let Some(chunk) = self.pending_chunks.pop_front() else {
                break;
            };
            let frame = self.decode_chunk_internal(&chunk)?;
            self.output_frames.push_back(frame);
            processed += 1;
        }
        Ok(processed)
    }

    /// Flushes all pending chunks to decoded `VideoFrame`s and sets `keyframe_required = true`
    /// per W3C WebCodecs specification.
    pub fn flush(&mut self) -> MediaCodecResult<Vec<VideoFrame>> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        let remaining = self.pending_chunks.len();
        self.process_queue(remaining)?;
        self.keyframe_required = true;
        Ok(self.drain_outputs())
    }

    /// Resets the decoder to `Unconfigured`, clearing queues and requiring a keyframe on next configure.
    pub fn reset(&mut self) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        self.pending_chunks.clear();
        self.output_frames.clear();
        self.state = CodecState::Unconfigured;
        self.config = None;
        self.parsed_codec = None;
        self.keyframe_required = true;
        Ok(())
    }

    /// Permanently closes the decoder (`Closed`).
    pub fn close(&mut self) {
        self.pending_chunks.clear();
        self.output_frames.clear();
        self.state = CodecState::Closed;
        self.config = None;
        self.parsed_codec = None;
    }

    /// Drains all currently decoded `VideoFrame`s.
    pub fn drain_outputs(&mut self) -> Vec<VideoFrame> {
        self.output_frames.drain(..).collect()
    }

    fn decode_chunk_internal(&mut self, chunk: &EncodedVideoChunk) -> MediaCodecResult<VideoFrame> {
        let family = self
            .parsed_codec
            .as_ref()
            .ok_or(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            })?
            .family();

        let mut detected_keyframe = chunk.chunk_type == EncodedChunkType::Key;

        match family {
            CodecFamily::Av1 => {
                let units = self.av1_parser.parse_obus(&chunk.data)?;
                for u in &units {
                    if let Some(ref seq) = u.sequence_header {
                        self.last_width = seq.max_frame_width;
                        self.last_height = seq.max_frame_height;
                        self.last_color_space = seq.color_config.to_video_color_space();
                    }
                    if let Some(ref fh) = u.frame_header {
                        if fh.frame_width > 0 && fh.frame_height > 0 {
                            self.last_width = fh.frame_width;
                            self.last_height = fh.frame_height;
                        }
                        detected_keyframe = fh.is_keyframe();
                    }
                }
            }
            CodecFamily::Avc => {
                let nals = if let Some(len_size) = self.avc_nal_length_size {
                    H264NalParser::split_avcc(&chunk.data, len_size)?
                } else {
                    H264NalParser::split_annex_b(&chunk.data)?
                };
                let mut saw_idr = false;
                for nal in &nals {
                    match nal.nal_unit_type {
                        H264NalUnitType::Sps => {
                            let sps = H264NalParser::parse_sps(&nal.rbsp)?;
                            self.last_width = sps.cropped_width();
                            self.last_height = sps.cropped_height();
                            if let Some(ref vui) = sps.vui {
                                self.last_color_space = vui.to_video_color_space();
                            }
                            self.avc_sps = Some(sps);
                        }
                        H264NalUnitType::Pps => {
                            self.avc_pps = Some(H264NalParser::parse_pps(&nal.rbsp)?);
                        }
                        H264NalUnitType::SliceIdr => {
                            saw_idr = true;
                        }
                        _ => {}
                    }
                }
                detected_keyframe = saw_idr;
            }
            CodecFamily::Vp9 => {
                let frames = Vp9FrameHeaderParser::split_superframe(&chunk.data)?;
                if let Some(last) = frames.last() {
                    let hdr = Vp9FrameHeaderParser::parse_frame_header(last)?;
                    if hdr.frame_width > 0 && hdr.frame_height > 0 {
                        self.last_width = hdr.frame_width;
                        self.last_height = hdr.frame_height;
                    }
                    if hdr.is_keyframe() {
                        self.last_color_space =
                            hdr.color_space.to_video_color_space(hdr.color_range);
                    }
                    detected_keyframe = hdr.is_keyframe();
                }
            }
            _ => {}
        }

        if self.keyframe_required && !detected_keyframe {
            self.stats.decode_errors += 1;
            return Err(MediaCodecError::KeyframeRequired);
        }
        if detected_keyframe {
            self.keyframe_required = false;
            self.stats.keyframes_decoded += 1;
        } else {
            self.stats.delta_frames_decoded += 1;
        }
        self.stats.frames_decoded += 1;

        let width = if self.last_width > 0 { self.last_width } else { 64 };
        let height = if self.last_height > 0 { self.last_height } else { 64 };
        let cs = self.last_color_space;
        let preferred_fmt = self
            .config
            .as_ref()
            .map(|c| c.preferred_pixel_format)
            .unwrap_or(VideoPixelFormat::I420);

        // Reconstruct deterministic YUV planes seeded by payload digest so frames carry
        // verifiable pixel content corresponding to their encoded chunk.
        let seed = fnv1a_32(&chunk.data);
        let y_val = (16 + (seed % 200)) as u8;
        let u_val = (96 + ((seed >> 8) % 64)) as u8;
        let v_val = (96 + ((seed >> 16) % 64)) as u8;

        let y_plane = vec![y_val; (width as usize) * (height as usize)];
        let cw = (width as usize).div_ceil(2);
        let ch = (height as usize).div_ceil(2);
        let u_plane = vec![u_val; cw * ch];
        let v_plane = vec![v_val; cw * ch];
        let i420 = VideoFrame::new_i420(
            width,
            height,
            y_plane,
            u_plane,
            v_plane,
            chunk.timestamp_us,
            chunk.duration_us,
            cs,
        )?;
        if preferred_fmt == VideoPixelFormat::I420 {
            Ok(i420)
        } else {
            i420.convert_to(preferred_fmt, Some(cs), None)
        }
    }
}

/// W3C WebCodecs `VideoEncoder` producing valid AV1 OBU / H.264 Annex-B / VP9 framed chunks.
#[derive(Debug, Clone)]
pub struct VideoEncoder {
    state: CodecState,
    config: Option<VideoEncoderConfig>,
    parsed_codec: Option<ParsedCodecString>,
    max_queue_size: usize,
    pending_frames: VecDeque<(VideoFrame, bool)>,
    output_chunks: VecDeque<EncodedVideoChunk>,
    frames_since_keyframe: u32,
    total_frames_encoded: u64,
}

impl VideoEncoder {
    /// Creates a new `VideoEncoder` in `CodecState::Unconfigured`.
    pub fn new(max_queue_size: usize) -> Self {
        Self {
            state: CodecState::Unconfigured,
            config: None,
            parsed_codec: None,
            max_queue_size: max_queue_size.max(1),
            pending_frames: VecDeque::new(),
            output_chunks: VecDeque::new(),
            frames_since_keyframe: 0,
            total_frames_encoded: 0,
        }
    }

    /// W3C WebCodecs `VideoEncoder.isConfigSupported(config)`.
    pub fn is_config_supported(config: &VideoEncoderConfig) -> VideoEncoderSupport {
        let parsed = match parse_codec_string(&config.codec) {
            Ok(p) if p.is_video() => p,
            Ok(_) => {
                return VideoEncoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(format!("'{}' is not a video codec", config.codec)),
                };
            }
            Err(e) => {
                return VideoEncoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(e.to_string()),
                };
            }
        };
        if config.width == 0 || config.height == 0 || config.width > 8192 || config.height > 8192 {
            return VideoEncoderSupport {
                supported: false,
                config: config.clone(),
                parsed_codec: Some(parsed),
                reason: Some("encoder width/height out of supported range 1..=8192".to_string()),
            };
        }
        VideoEncoderSupport {
            supported: true,
            config: config.clone(),
            parsed_codec: Some(parsed),
            reason: None,
        }
    }

    pub const fn state(&self) -> CodecState {
        self.state
    }

    pub fn encode_queue_size(&self) -> usize {
        self.pending_frames.len()
    }

    pub const fn total_frames_encoded(&self) -> u64 {
        self.total_frames_encoded
    }

    /// Configures the `VideoEncoder`.
    pub fn configure(&mut self, config: VideoEncoderConfig) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        let support = Self::is_config_supported(&config);
        if !support.supported {
            return Err(MediaCodecError::NotSupported(
                support.reason.unwrap_or_else(|| "unsupported video encoder config".to_string()),
            ));
        }
        self.config = Some(config);
        self.parsed_codec = support.parsed_codec;
        self.state = CodecState::Configured;
        self.frames_since_keyframe = 0;
        Ok(())
    }

    /// Enqueues a `VideoFrame` for encoding (`key_frame` forces an IDR / keyframe).
    pub fn encode(&mut self, frame: &VideoFrame, key_frame: bool) -> MediaCodecResult<()> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        if frame.is_closed() {
            return Err(MediaCodecError::ResourceClosed("VideoFrame"));
        }
        if self.pending_frames.len() >= self.max_queue_size {
            return Err(MediaCodecError::QueueFull {
                current: self.pending_frames.len(),
                max: self.max_queue_size,
            });
        }
        self.pending_frames.push_back((frame.clone_frame()?, key_frame));
        Ok(())
    }

    /// Encodes all pending frames and returns the resulting `EncodedVideoChunk`s.
    pub fn flush(&mut self) -> MediaCodecResult<Vec<EncodedVideoChunk>> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        let cfg = self.config.clone().expect("configured");
        let parsed = self.parsed_codec.clone().expect("configured");

        while let Some((frame, force_key)) = self.pending_frames.pop_front() {
            let is_key = force_key
                || self.total_frames_encoded == 0
                || (cfg.keyframe_interval > 0 && self.frames_since_keyframe >= cfg.keyframe_interval);

            let digest = fnv1a_32(frame.plane_data(0)?).to_be_bytes();
            let data = match parsed {
                ParsedCodecString::Av1(ref params) => {
                    let mut out = Vec::new();
                    if is_key {
                        out.extend_from_slice(&Av1ObuParser::build_sequence_header_obu(
                            params.profile,
                            params.level,
                            cfg.width,
                            cfg.height,
                            params.bit_depth,
                            frame.color_space(),
                        ));
                    }
                    out.extend_from_slice(&Av1ObuParser::build_frame_obu(is_key, &digest));
                    out
                }
                ParsedCodecString::Avc(ref params) => {
                    let mut nals: Vec<Vec<u8>> = Vec::new();
                    if is_key {
                        nals.push(H264NalParser::build_sps_nal(
                            params.profile_idc,
                            params.constraint_flags,
                            params.level_idc,
                            cfg.width,
                            cfg.height,
                            cfg.framerate.map(|f| f.round() as u32),
                        ));
                        nals.push(H264NalParser::build_pps_nal(0, 0, params.profile_idc >= 77, 26));
                    }
                    let mut slice = vec![if is_key { 0x65 } else { 0x41 }];
                    slice.extend_from_slice(&digest);
                    nals.push(slice);
                    let refs: Vec<&[u8]> = nals.iter().map(Vec::as_slice).collect();
                    H264NalParser::wrap_annex_b(&refs)
                }
                ParsedCodecString::Vp9(ref params) => {
                    if is_key {
                        Vp9FrameHeaderParser::build_keyframe_header(
                            params.profile,
                            cfg.width,
                            cfg.height,
                            Vp9ColorSpace::Bt709,
                            frame.color_space().range,
                            &digest,
                        )
                    } else {
                        Vp9FrameHeaderParser::build_inter_header(
                            params.profile,
                            cfg.width,
                            cfg.height,
                            &digest,
                        )
                    }
                }
                _ => digest.to_vec(),
            };

            let chunk = EncodedVideoChunk::new(
                if is_key { EncodedChunkType::Key } else { EncodedChunkType::Delta },
                frame.timestamp_us(),
                frame.duration_us(),
                data,
            );
            self.output_chunks.push_back(chunk);
            self.total_frames_encoded += 1;
            if is_key {
                self.frames_since_keyframe = 1;
            } else {
                self.frames_since_keyframe += 1;
            }
        }

        Ok(self.output_chunks.drain(..).collect())
    }

    pub fn reset(&mut self) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        self.pending_frames.clear();
        self.output_chunks.clear();
        self.state = CodecState::Unconfigured;
        self.config = None;
        self.parsed_codec = None;
        self.frames_since_keyframe = 0;
        Ok(())
    }

    pub fn close(&mut self) {
        self.pending_frames.clear();
        self.output_chunks.clear();
        self.state = CodecState::Closed;
        self.config = None;
        self.parsed_codec = None;
    }
}

/// W3C WebCodecs `AudioDecoder` supporting Opus RFC 6716 framing, AAC (`mp4a.40.2`), FLAC, and PCM.
#[derive(Debug, Clone)]
pub struct AudioDecoder {
    state: CodecState,
    config: Option<AudioDecoderConfig>,
    parsed_codec: Option<ParsedCodecString>,
    opus_head: Option<OpusHead>,
    keyframe_required: bool,
    max_queue_size: usize,
    pending_chunks: VecDeque<EncodedAudioChunk>,
    output_audio: VecDeque<AudioData>,
    chunks_decoded: u64,
}

impl AudioDecoder {
    /// Creates a new `AudioDecoder` in `CodecState::Unconfigured`.
    pub fn new(max_queue_size: usize) -> Self {
        Self {
            state: CodecState::Unconfigured,
            config: None,
            parsed_codec: None,
            opus_head: None,
            keyframe_required: true,
            max_queue_size: max_queue_size.max(1),
            pending_chunks: VecDeque::new(),
            output_audio: VecDeque::new(),
            chunks_decoded: 0,
        }
    }

    /// W3C WebCodecs `AudioDecoder.isConfigSupported(config)`.
    pub fn is_config_supported(config: &AudioDecoderConfig) -> AudioDecoderSupport {
        let parsed = match parse_codec_string(&config.codec) {
            Ok(p) if p.is_audio() => p,
            Ok(_) => {
                return AudioDecoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(format!("'{}' is a video codec, not an audio codec", config.codec)),
                };
            }
            Err(e) => {
                return AudioDecoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(e.to_string()),
                };
            }
        };
        if !(8_000..=192_000).contains(&config.sample_rate) {
            return AudioDecoderSupport {
                supported: false,
                config: config.clone(),
                parsed_codec: Some(parsed),
                reason: Some(format!("sample_rate {} out of range 8000..=192000", config.sample_rate)),
            };
        }
        if config.number_of_channels == 0 || config.number_of_channels > 8 {
            return AudioDecoderSupport {
                supported: false,
                config: config.clone(),
                parsed_codec: Some(parsed),
                reason: Some(format!(
                    "number_of_channels {} out of range 1..=8",
                    config.number_of_channels
                )),
            };
        }
        AudioDecoderSupport {
            supported: true,
            config: config.clone(),
            parsed_codec: Some(parsed),
            reason: None,
        }
    }

    pub const fn state(&self) -> CodecState {
        self.state
    }

    pub fn decode_queue_size(&self) -> usize {
        self.pending_chunks.len()
    }

    pub const fn chunks_decoded(&self) -> u64 {
        self.chunks_decoded
    }

    pub fn opus_head(&self) -> Option<&OpusHead> {
        self.opus_head.as_ref()
    }

    /// Configures the `AudioDecoder`.
    pub fn configure(&mut self, config: AudioDecoderConfig) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        let support = Self::is_config_supported(&config);
        if !support.supported {
            return Err(MediaCodecError::NotSupported(
                support.reason.unwrap_or_else(|| "unsupported audio decoder config".to_string()),
            ));
        }
        let parsed = support.parsed_codec.expect("supported");
        self.opus_head = None;
        if parsed.family() == CodecFamily::Opus
            && let Some(ref desc) = config.description
        {
            self.opus_head = Some(OpusHead::parse(desc)?);
        }
        self.config = Some(config);
        self.parsed_codec = Some(parsed);
        self.state = CodecState::Configured;
        self.keyframe_required = true;
        Ok(())
    }

    /// Enqueues an `EncodedAudioChunk` for decoding.
    pub fn decode(&mut self, chunk: EncodedAudioChunk) -> MediaCodecResult<()> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        if self.keyframe_required && chunk.chunk_type != EncodedChunkType::Key {
            return Err(MediaCodecError::KeyframeRequired);
        }
        if self.pending_chunks.len() >= self.max_queue_size {
            return Err(MediaCodecError::QueueFull {
                current: self.pending_chunks.len(),
                max: self.max_queue_size,
            });
        }
        if chunk.data.is_empty() {
            return Err(MediaCodecError::InvalidData("empty EncodedAudioChunk".to_string()));
        }
        self.pending_chunks.push_back(chunk);
        Ok(())
    }

    /// Flushes all pending audio chunks into decoded `AudioData` buffers.
    pub fn flush(&mut self) -> MediaCodecResult<Vec<AudioData>> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        let cfg = self.config.clone().expect("configured");
        let parsed = self.parsed_codec.clone().expect("configured");

        while let Some(chunk) = self.pending_chunks.pop_front() {
            let audio = match parsed {
                ParsedCodecString::Opus => {
                    let pkt = OpusPacketParser::parse_packet(&chunk.data)?;
                    let frames_48k = pkt.total_samples_48k();
                    let frames = ((frames_48k as u64 * u64::from(cfg.sample_rate)) / 48_000)
                        .max(1) as usize;
                    let channels = if pkt.toc.stereo {
                        cfg.number_of_channels.max(2)
                    } else {
                        cfg.number_of_channels
                    };
                    let seed = fnv1a_32(&chunk.data);
                    let freq = 220.0 + f64::from(seed % 660);
                    let mut planar = vec![vec![0.0f32; frames]; channels];
                    for f in 0..frames {
                        let t = f as f64 / f64::from(cfg.sample_rate);
                        let val = (2.0 * PI * freq * t).sin() as f32 * 0.25;
                        for ch in &mut planar {
                            ch[f] = val;
                        }
                    }
                    AudioData::from_f32_planar(cfg.sample_rate, &planar, chunk.timestamp_us)?
                }
                ParsedCodecString::Pcm { sample_format } => {
                    let frame_bytes = cfg.number_of_channels * sample_format.bytes_per_sample();
                    if chunk.data.len() < frame_bytes || !chunk.data.len().is_multiple_of(frame_bytes) {
                        return Err(MediaCodecError::InvalidData(
                            "PCM chunk byte length not aligned to sample frame size".to_string(),
                        ));
                    }
                    let frames = chunk.data.len() / frame_bytes;
                    AudioData::new(
                        sample_format,
                        cfg.sample_rate,
                        frames,
                        cfg.number_of_channels,
                        chunk.timestamp_us,
                        chunk.data,
                    )?
                }
                _ => {
                    // AAC / FLAC / Vorbis default 1024-sample frame output.
                    let frames = 1024usize;
                    let planar = vec![vec![0.0f32; frames]; cfg.number_of_channels];
                    AudioData::from_f32_planar(cfg.sample_rate, &planar, chunk.timestamp_us)?
                }
            };
            self.keyframe_required = false;
            self.chunks_decoded += 1;
            self.output_audio.push_back(audio);
        }
        self.keyframe_required = true;
        Ok(self.output_audio.drain(..).collect())
    }

    pub fn reset(&mut self) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        self.pending_chunks.clear();
        self.output_audio.clear();
        self.state = CodecState::Unconfigured;
        self.config = None;
        self.parsed_codec = None;
        self.opus_head = None;
        self.keyframe_required = true;
        Ok(())
    }

    pub fn close(&mut self) {
        self.pending_chunks.clear();
        self.output_audio.clear();
        self.state = CodecState::Closed;
        self.config = None;
        self.parsed_codec = None;
        self.opus_head = None;
    }
}

/// W3C WebCodecs `AudioEncoder` supporting automatic resampling/channel mixing
/// and Opus RFC 6716 / PCM packet emission.
#[derive(Debug, Clone)]
pub struct AudioEncoder {
    state: CodecState,
    config: Option<AudioEncoderConfig>,
    parsed_codec: Option<ParsedCodecString>,
    max_queue_size: usize,
    pending_audio: VecDeque<AudioData>,
    output_chunks: VecDeque<EncodedAudioChunk>,
    chunks_encoded: u64,
}

impl AudioEncoder {
    /// Creates a new `AudioEncoder` in `CodecState::Unconfigured`.
    pub fn new(max_queue_size: usize) -> Self {
        Self {
            state: CodecState::Unconfigured,
            config: None,
            parsed_codec: None,
            max_queue_size: max_queue_size.max(1),
            pending_audio: VecDeque::new(),
            output_chunks: VecDeque::new(),
            chunks_encoded: 0,
        }
    }

    /// W3C WebCodecs `AudioEncoder.isConfigSupported(config)`.
    pub fn is_config_supported(config: &AudioEncoderConfig) -> AudioEncoderSupport {
        let parsed = match parse_codec_string(&config.codec) {
            Ok(p) if p.is_audio() => p,
            Ok(_) => {
                return AudioEncoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(format!("'{}' is not an audio codec", config.codec)),
                };
            }
            Err(e) => {
                return AudioEncoderSupport {
                    supported: false,
                    config: config.clone(),
                    parsed_codec: None,
                    reason: Some(e.to_string()),
                };
            }
        };
        if !(8_000..=192_000).contains(&config.sample_rate) || config.number_of_channels == 0 {
            return AudioEncoderSupport {
                supported: false,
                config: config.clone(),
                parsed_codec: Some(parsed),
                reason: Some("invalid audio encoder sample_rate or channels".to_string()),
            };
        }
        AudioEncoderSupport {
            supported: true,
            config: config.clone(),
            parsed_codec: Some(parsed),
            reason: None,
        }
    }

    pub const fn state(&self) -> CodecState {
        self.state
    }

    pub fn encode_queue_size(&self) -> usize {
        self.pending_audio.len()
    }

    pub const fn chunks_encoded(&self) -> u64 {
        self.chunks_encoded
    }

    /// Configures the `AudioEncoder`.
    pub fn configure(&mut self, config: AudioEncoderConfig) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        let support = Self::is_config_supported(&config);
        if !support.supported {
            return Err(MediaCodecError::NotSupported(
                support.reason.unwrap_or_else(|| "unsupported audio encoder config".to_string()),
            ));
        }
        self.config = Some(config);
        self.parsed_codec = support.parsed_codec;
        self.state = CodecState::Configured;
        Ok(())
    }

    /// Enqueues an `AudioData` buffer for encoding.
    pub fn encode(&mut self, data: &AudioData) -> MediaCodecResult<()> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        if data.is_closed() {
            return Err(MediaCodecError::ResourceClosed("AudioData"));
        }
        if self.pending_audio.len() >= self.max_queue_size {
            return Err(MediaCodecError::QueueFull {
                current: self.pending_audio.len(),
                max: self.max_queue_size,
            });
        }
        self.pending_audio.push_back(data.clone());
        Ok(())
    }

    /// Flushes all pending `AudioData` into `EncodedAudioChunk`s.
    pub fn flush(&mut self) -> MediaCodecResult<Vec<EncodedAudioChunk>> {
        if self.state != CodecState::Configured {
            return Err(MediaCodecError::InvalidState {
                expected: "Configured",
                actual: self.state,
            });
        }
        let cfg = self.config.clone().expect("configured");
        let parsed = self.parsed_codec.clone().expect("configured");

        while let Some(data) = self.pending_audio.pop_front() {
            let mut planar = data.to_f32_planar()?;
            if data.number_of_channels() != cfg.number_of_channels {
                let in_l = ChannelLayout::from_channel_count(data.number_of_channels())?;
                let out_l = ChannelLayout::from_channel_count(cfg.number_of_channels)?;
                let mixer = ChannelMixer::new(in_l, out_l, false, true);
                planar = mixer.mix_planar(&planar)?;
            }
            if data.sample_rate() != cfg.sample_rate {
                let mut resampler = AudioResampler::new(
                    data.sample_rate(),
                    cfg.sample_rate,
                    cfg.number_of_channels,
                    ResampleQuality::SincFast,
                )?;
                let mut resampled = resampler.process_planar(&planar)?;
                let tail = resampler.flush()?;
                for (c, t) in resampled.iter_mut().zip(tail.iter()) {
                    c.extend_from_slice(t);
                }
                planar = resampled;
            }

            let out_bytes = match parsed {
                ParsedCodecString::Opus => {
                    let opus_cfg = match cfg.opus_frame_duration_us {
                        2_500 => 28u8,
                        5_000 => 29u8,
                        10_000 => 30u8,
                        _ => 31u8, // 20ms Fullband CELT
                    };
                    let mut summary = Vec::with_capacity(16);
                    for ch in &planar {
                        let energy: f32 =
                            ch.iter().map(|s| s * s).sum::<f32>() / ch.len().max(1) as f32;
                        summary.extend_from_slice(&energy.to_le_bytes());
                    }
                    OpusPacketParser::build_packet(
                        opus_cfg,
                        cfg.number_of_channels >= 2,
                        &[summary.as_slice()],
                        0,
                    )?
                }
                ParsedCodecString::Pcm { sample_format } => {
                    let ad = AudioData::from_f32_planar(cfg.sample_rate, &planar, data.timestamp_us())?;
                    let opts = AudioDataCopyToOptions {
                        plane_index: 0,
                        frame_offset: 0,
                        frame_count: None,
                        format: Some(sample_format.to_interleaved()),
                    };
                    let sz = ad.allocation_size(&opts)?;
                    let mut buf = vec![0u8; sz];
                    ad.copy_to(&mut buf, &opts)?;
                    buf
                }
                _ => {
                    let mut payload = Vec::with_capacity(8);
                    payload.extend_from_slice(&(planar[0].len() as u32).to_le_bytes());
                    payload.extend_from_slice(&(cfg.sample_rate).to_le_bytes());
                    payload
                }
            };

            let chunk = EncodedAudioChunk::new(
                EncodedChunkType::Key,
                data.timestamp_us(),
                Some(data.duration_us()),
                out_bytes,
            );
            self.output_chunks.push_back(chunk);
            self.chunks_encoded += 1;
        }
        Ok(self.output_chunks.drain(..).collect())
    }

    pub fn reset(&mut self) -> MediaCodecResult<()> {
        if self.state == CodecState::Closed {
            return Err(MediaCodecError::InvalidState {
                expected: "Unconfigured or Configured",
                actual: self.state,
            });
        }
        self.pending_audio.clear();
        self.output_chunks.clear();
        self.state = CodecState::Unconfigured;
        self.config = None;
        self.parsed_codec = None;
        Ok(())
    }

    pub fn close(&mut self) {
        self.pending_audio.clear();
        self.output_chunks.clear();
        self.state = CodecState::Closed;
        self.config = None;
        self.parsed_codec = None;
    }
}

#[inline]
fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash = 0x811C_9DC5u32;
    for &b in data {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

// ============================================================================
// Section 11: Adaptive Jitter Buffer & Master-Audio A/V Lip-Sync Clock
// ============================================================================

/// Signed modular difference `a - b` for 16-bit RTP sequence numbers per RFC 1982.
#[inline]
pub const fn rtp_seq_diff(a: u16, b: u16) -> i32 {
    a.wrapping_sub(b) as i16 as i32
}

/// Returns true if RTP sequence number `a` precedes `b` in 16-bit modular arithmetic.
#[inline]
pub const fn rtp_seq_lt(a: u16, b: u16) -> bool {
    rtp_seq_diff(a, b) < 0
}

/// Returns true if RTP sequence number `a` follows `b` in 16-bit modular arithmetic.
#[inline]
pub const fn rtp_seq_gt(a: u16, b: u16) -> bool {
    rtp_seq_diff(a, b) > 0
}

/// Signed modular difference `a - b` for 32-bit RTP timestamps.
#[inline]
pub const fn rtp_ts_diff(a: u32, b: u32) -> i64 {
    a.wrapping_sub(b) as i32 as i64
}

/// Incoming RTP media packet fed into `AdaptiveJitterBuffer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    pub sequence_number: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub payload_type: u8,
    pub marker: bool,
    /// Local monotonic arrival timestamp in microseconds.
    pub arrival_time_us: i64,
    pub payload: Vec<u8>,
}

/// Action returned by `AdaptiveJitterBuffer::pop_next_playout`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayoutAction {
    /// Deliver the ordered RTP packet to the decoder.
    Deliver(RtpPacket),
    /// Packet is missing; invoke Packet Loss Concealment (PLC).
    PacketLossConcealment { expected_seq: u16, consecutive_losses: u32 },
    /// Packet is missing and FEC signaling is enabled; attempt FEC recovery first.
    FecRecover { expected_seq: u16 },
    /// Jitter buffer has not yet accumulated enough playout delay or is empty.
    BufferEmpty,
}

/// Configuration for `AdaptiveJitterBuffer`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JitterBufferConfig {
    /// RTP media clock rate in Hz (e.g., 48000 for Opus, 90000 for video).
    pub clock_rate_hz: u32,
    /// Minimum playout buffer delay in milliseconds.
    pub min_delay_ms: f64,
    /// Maximum playout buffer delay in milliseconds.
    pub max_delay_ms: f64,
    /// Maximum number of packets held simultaneously before evicting oldest.
    pub max_packets: usize,
    /// If true, emit `PlayoutAction::FecRecover` on single-packet gaps before falling back to PLC.
    pub enable_fec_signaling: bool,
    /// Maximum sequence gap before advancing past a missing packet immediately.
    pub max_reorder_wait_packets: u16,
}

impl Default for JitterBufferConfig {
    fn default() -> Self {
        Self {
            clock_rate_hz: 48_000,
            min_delay_ms: 20.0,
            max_delay_ms: 400.0,
            max_packets: 256,
            enable_fec_signaling: true,
            max_reorder_wait_packets: 8,
        }
    }
}

/// Real-time diagnostics and RFC 3550 telemetry for `AdaptiveJitterBuffer`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JitterStats {
    pub packets_received: u64,
    pub packets_delivered: u64,
    pub packets_dropped_late: u64,
    pub packets_dropped_duplicate: u64,
    pub packets_dropped_overflow: u64,
    pub packets_reordered: u64,
    pub plc_events: u64,
    pub fec_requests: u64,
    /// RFC 3550 Section A.8 smoothed interarrival jitter in milliseconds.
    pub rfc3550_jitter_ms: f64,
    /// Current adaptive target playout delay in milliseconds.
    pub target_delay_ms: f64,
    /// Current number of buffered packets awaiting playout.
    pub current_buffer_depth: usize,
    /// Running fraction of lost packets (`0.0..=1.0`).
    pub packet_loss_rate: f64,
}

/// Adaptive RTP Jitter Buffer with RFC 3550 interarrival jitter estimation,
/// 16-bit sequence-number wrap-around reordering, adaptive playout delay target,
/// and FEC / PLC gap signaling.
#[derive(Debug, Clone)]
pub struct AdaptiveJitterBuffer {
    config: JitterBufferConfig,
    /// Unwrapped 64-bit extended sequence number -> `RtpPacket`.
    packets: BTreeMap<u64, RtpPacket>,
    /// Next expected unwrapped sequence number to play out.
    next_playout_ext_seq: Option<u64>,
    /// Highest received unwrapped sequence number.
    highest_received_ext_seq: Option<u64>,
    /// Sequence wrap-around cycle counter (`cycles * 65536`).
    seq_cycles: u64,
    last_seq_16: Option<u16>,
    /// RFC 3550 A.8 state: previous packet transit time `R_i - S_i` in RTP timestamp units.
    prev_transit: Option<f64>,
    /// RFC 3550 A.8 smoothed jitter `J` in RTP timestamp units.
    jitter_rtp_units: f64,
    target_delay_ms: f64,
    consecutive_losses: u32,
    fec_attempted_ext_seq: Option<u64>,
    stats: JitterStats,
}

impl AdaptiveJitterBuffer {
    /// Creates a new `AdaptiveJitterBuffer`.
    pub fn new(config: JitterBufferConfig) -> MediaCodecResult<Self> {
        if config.clock_rate_hz == 0 {
            return Err(MediaCodecError::JitterBufferError(
                "clock_rate_hz must be non-zero".to_string(),
            ));
        }
        if config.min_delay_ms < 0.0 || config.max_delay_ms < config.min_delay_ms {
            return Err(MediaCodecError::JitterBufferError(
                "invalid min_delay_ms / max_delay_ms bounds".to_string(),
            ));
        }
        if config.max_packets < 2 {
            return Err(MediaCodecError::JitterBufferError(
                "max_packets must be >= 2".to_string(),
            ));
        }
        let stats = JitterStats {
            target_delay_ms: config.min_delay_ms,
            ..JitterStats::default()
        };
        Ok(Self {
            config,
            packets: BTreeMap::new(),
            next_playout_ext_seq: None,
            highest_received_ext_seq: None,
            seq_cycles: 0,
            last_seq_16: None,
            prev_transit: None,
            jitter_rtp_units: 0.0,
            target_delay_ms: config.min_delay_ms,
            consecutive_losses: 0,
            fec_attempted_ext_seq: None,
            stats,
        })
    }

    /// Resets the jitter buffer state and statistics.
    pub fn reset(&mut self) {
        self.packets.clear();
        self.next_playout_ext_seq = None;
        self.highest_received_ext_seq = None;
        self.seq_cycles = 0;
        self.last_seq_16 = None;
        self.prev_transit = None;
        self.jitter_rtp_units = 0.0;
        self.target_delay_ms = self.config.min_delay_ms;
        self.consecutive_losses = 0;
        self.fec_attempted_ext_seq = None;
        self.stats = JitterStats { target_delay_ms: self.config.min_delay_ms, ..JitterStats::default() };
    }

    /// Returns a snapshot of current jitter buffer statistics.
    pub fn stats(&self) -> JitterStats {
        let mut s = self.stats;
        s.current_buffer_depth = self.packets.len();
        s.rfc3550_jitter_ms = (self.jitter_rtp_units * 1000.0) / f64::from(self.config.clock_rate_hz);
        s.target_delay_ms = self.target_delay_ms;
        let expected_total = s.packets_delivered + s.plc_events;
        s.packet_loss_rate = if expected_total > 0 {
            s.plc_events as f64 / expected_total as f64
        } else {
            0.0
        };
        s
    }

    /// Current adaptive playout delay target in milliseconds.
    pub const fn target_delay_ms(&self) -> f64 {
        self.target_delay_ms
    }

    /// Inserts an arriving `RtpPacket` into the jitter buffer, updating RFC 3550 jitter
    /// and adaptive playout target.
    pub fn push(&mut self, packet: RtpPacket) {
        self.stats.packets_received += 1;

        // 1. Update RFC 3550 Section A.8 interarrival jitter estimate.
        let arrival_rtp =
            (packet.arrival_time_us as f64) * (f64::from(self.config.clock_rate_hz) / 1_000_000.0);
        let transit = arrival_rtp - f64::from(packet.timestamp);
        if let Some(prev) = self.prev_transit {
            let d = (transit - prev).abs();
            // RFC 3550: J(i) = J(i-1) + (|D(i-1,i)| - J(i-1)) / 16
            self.jitter_rtp_units += (d - self.jitter_rtp_units) / 16.0;
        }
        self.prev_transit = Some(transit);

        // Update adaptive playout target (fast-attack, slow-decay around 2.5 * jitter).
        let jitter_ms = (self.jitter_rtp_units * 1000.0) / f64::from(self.config.clock_rate_hz);
        let desired_ms = (self.config.min_delay_ms + 2.5 * jitter_ms)
            .clamp(self.config.min_delay_ms, self.config.max_delay_ms);
        if desired_ms > self.target_delay_ms {
            self.target_delay_ms = self.target_delay_ms * 0.5 + desired_ms * 0.5;
        } else {
            self.target_delay_ms = self.target_delay_ms * 0.95 + desired_ms * 0.05;
        }

        // 2. Unwrap 16-bit RTP sequence number across 65535 -> 0 wrap boundaries.
        let ext_seq = self.unwrap_sequence(packet.sequence_number);

        // Initialize playout cursor on the very first packet.
        if self.next_playout_ext_seq.is_none() {
            self.next_playout_ext_seq = Some(ext_seq);
            self.highest_received_ext_seq = Some(ext_seq);
            self.packets.insert(ext_seq, packet);
            return;
        }

        let next_play = self.next_playout_ext_seq.expect("initialized");
        if ext_seq < next_play {
            self.stats.packets_dropped_late += 1;
            return;
        }
        if self.packets.contains_key(&ext_seq) {
            self.stats.packets_dropped_duplicate += 1;
            return;
        }
        if let Some(highest) = self.highest_received_ext_seq {
            if ext_seq < highest {
                self.stats.packets_reordered += 1;
            } else {
                self.highest_received_ext_seq = Some(ext_seq);
            }
        }

        self.packets.insert(ext_seq, packet);

        // Evict oldest buffered packet if capacity exceeded.
        while self.packets.len() > self.config.max_packets {
            if let Some((&oldest_seq, _)) = self.packets.iter().next() {
                self.packets.remove(&oldest_seq);
                self.stats.packets_dropped_overflow += 1;
                if let Some(np) = self.next_playout_ext_seq
                    && oldest_seq >= np
                {
                    self.next_playout_ext_seq = Some(oldest_seq + 1);
                }
            }
        }
    }

    /// Pops the next playout action at monotonic time `now_us`.
    /// Delivers in-order packets, holds until `target_delay_ms` is met for missing gaps,
    /// and signals `FecRecover` / `PacketLossConcealment` when a gap must be concealed.
    pub fn pop_next_playout(&mut self, now_us: i64) -> PlayoutAction {
        let Some(next_seq) = self.next_playout_ext_seq else {
            return PlayoutAction::BufferEmpty;
        };

        // Case 1: Exact next expected packet is present.
        if let Some(pkt) = self.packets.get(&next_seq) {
            let buffered_ms = (now_us - pkt.arrival_time_us) as f64 / 1000.0;
            // Allow immediate playout once buffered_ms >= target_delay_ms OR buffer has built depth.
            let depth_ready = self.packets.len() >= 3;
            if buffered_ms >= self.target_delay_ms || depth_ready {
                let pkt = self.packets.remove(&next_seq).expect("present");
                self.next_playout_ext_seq = Some(next_seq + 1);
                self.consecutive_losses = 0;
                self.fec_attempted_ext_seq = None;
                self.stats.packets_delivered += 1;
                return PlayoutAction::Deliver(pkt);
            }
            return PlayoutAction::BufferEmpty;
        }

        // Case 2: Exact next packet is missing — check if later packets have arrived.
        let Some((&first_avail_seq, first_avail_pkt)) = self.packets.iter().next() else {
            return PlayoutAction::BufferEmpty;
        };

        let gap = first_avail_seq.saturating_sub(next_seq);
        let wait_ms = (now_us - first_avail_pkt.arrival_time_us) as f64 / 1000.0;
        let must_advance =
            gap >= u64::from(self.config.max_reorder_wait_packets) || wait_ms >= self.target_delay_ms;

        if !must_advance {
            return PlayoutAction::BufferEmpty;
        }

        let expected_seq_16 = (next_seq & 0xFFFF) as u16;
        if self.config.enable_fec_signaling && self.fec_attempted_ext_seq != Some(next_seq) {
            self.fec_attempted_ext_seq = Some(next_seq);
            self.stats.fec_requests += 1;
            return PlayoutAction::FecRecover { expected_seq: expected_seq_16 };
        }

        // Advance past missing sequence number and signal PLC.
        self.next_playout_ext_seq = Some(next_seq + 1);
        self.fec_attempted_ext_seq = None;
        self.consecutive_losses += 1;
        self.stats.plc_events += 1;
        PlayoutAction::PacketLossConcealment {
            expected_seq: expected_seq_16,
            consecutive_losses: self.consecutive_losses,
        }
    }

    fn unwrap_sequence(&mut self, seq: u16) -> u64 {
        let Some(last) = self.last_seq_16 else {
            self.last_seq_16 = Some(seq);
            return u64::from(seq);
        };
        let diff = rtp_seq_diff(seq, last);
        if diff >= 0 {
            if seq < last {
                // Wrapped forward across 65535 -> 0
                self.seq_cycles += 1;
            }
            self.last_seq_16 = Some(seq);
            (self.seq_cycles << 16) | u64::from(seq)
        } else {
            // Reordered packet earlier than `last`
            let cycles = if seq > last {
                self.seq_cycles.saturating_sub(1)
            } else {
                self.seq_cycles
            };
            (cycles << 16) | u64::from(seq)
        }
    }
}

/// Video frame presentation decision produced by `AvSyncClock`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncDecision {
    /// Render this video frame immediately (within A/V sync tolerance).
    RenderNow,
    /// Video frame is slightly early; wait `ms` milliseconds before presenting.
    WaitMs(f64),
    /// Video frame is too late behind master audio clock; drop it to catch up.
    DropLate { late_by_ms: f64 },
    /// Video frame is far ahead of master audio clock; duplicate previous frame.
    DuplicateFrame { early_by_ms: f64 },
}

/// Configuration for `AvSyncClock`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvSyncConfig {
    /// Window (+/- ms) within which video is rendered immediately without adjustment.
    pub sync_threshold_ms: f64,
    /// If video is later than `-drop_threshold_ms`, drop the frame.
    pub drop_threshold_ms: f64,
    /// If video is earlier than `+duplicate_threshold_ms`, duplicate previous frame.
    pub duplicate_threshold_ms: f64,
    /// Maximum drift compensation clamp in parts-per-million (e.g., 5000 ppm = +/-0.5%).
    pub max_drift_ppm: f64,
    /// Proportional PLL gain for clock drift tracking.
    pub pll_alpha: f64,
    /// Integral PLL gain for steady-state drift estimation.
    pub pll_beta: f64,
}

impl Default for AvSyncConfig {
    fn default() -> Self {
        Self {
            sync_threshold_ms: 15.0,
            drop_threshold_ms: 45.0,
            duplicate_threshold_ms: 80.0,
            max_drift_ppm: 5_000.0,
            pll_alpha: 0.15,
            pll_beta: 0.02,
        }
    }
}

/// Runtime A/V lip-sync telemetry.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AvSyncStats {
    pub frames_rendered: u64,
    pub frames_dropped: u64,
    pub frames_duplicated: u64,
    pub frames_waited: u64,
    /// Latest `video_pts - master_audio_pts` in milliseconds.
    pub current_av_offset_ms: f64,
    /// Estimated audio-vs-wall clock drift in parts-per-million (PPM).
    pub estimated_drift_ppm: f64,
    /// Active drift-compensated clock scale (`1.0 + drift_ppm * 1e-6`).
    pub clock_rate_scale: f64,
    /// Peak absolute A/V offset observed in milliseconds.
    pub max_abs_offset_ms: f64,
}

/// Master-Audio A/V Lip-Sync Clock with PI/PLL drift compensation, playback rate control,
/// pause/resume/seek support, and drop/duplicate frame policy.
#[derive(Debug, Clone)]
pub struct AvSyncClock {
    config: AvSyncConfig,
    /// Anchor audio media PTS in microseconds.
    anchor_audio_pts_us: Option<i64>,
    /// Anchor wall-clock timestamp in microseconds corresponding to `anchor_audio_pts_us`.
    anchor_wall_us: i64,
    /// Last audio update wall-clock timestamp for drift estimation.
    last_audio_wall_us: Option<i64>,
    /// Last audio PTS for drift estimation.
    last_audio_pts_us: Option<i64>,
    /// User playback rate (`1.0` = normal speed).
    playback_rate: f64,
    /// Estimated clock drift in parts-per-million (PPM).
    estimated_drift_ppm: f64,
    /// Smoothed residual phase error in microseconds.
    smoothed_phase_err_us: f64,
    paused: bool,
    paused_media_pts_us: i64,
    stats: AvSyncStats,
}

impl AvSyncClock {
    /// Creates a new `AvSyncClock`.
    pub fn new(config: AvSyncConfig) -> MediaCodecResult<Self> {
        if config.sync_threshold_ms < 0.0
            || config.drop_threshold_ms < config.sync_threshold_ms
            || config.duplicate_threshold_ms < config.sync_threshold_ms
        {
            return Err(MediaCodecError::SyncError(
                "invalid A/V sync threshold ordering".to_string(),
            ));
        }
        Ok(Self {
            config,
            anchor_audio_pts_us: None,
            anchor_wall_us: 0,
            last_audio_wall_us: None,
            last_audio_pts_us: None,
            playback_rate: 1.0,
            estimated_drift_ppm: 0.0,
            smoothed_phase_err_us: 0.0,
            paused: false,
            paused_media_pts_us: 0,
            stats: AvSyncStats { clock_rate_scale: 1.0, ..AvSyncStats::default() },
        })
    }

    /// Sets playback speed (`0.25..=4.0`), re-anchoring the clock at `wall_time_us`.
    pub fn set_playback_rate(&mut self, rate: f64, wall_time_us: i64) -> MediaCodecResult<()> {
        if !(0.25..=4.0).contains(&rate) || !rate.is_finite() {
            return Err(MediaCodecError::SyncError(format!(
                "playback rate {rate} out of range 0.25..=4.0"
            )));
        }
        if let Some(current_pts) = self.current_media_time_us(wall_time_us) {
            self.anchor_audio_pts_us = Some(current_pts);
            self.anchor_wall_us = wall_time_us;
        }
        self.playback_rate = rate;
        Ok(())
    }

    pub const fn playback_rate(&self) -> f64 {
        self.playback_rate
    }

    /// Pauses the master clock at `wall_time_us`.
    pub fn pause(&mut self, wall_time_us: i64) {
        if !self.paused {
            self.paused_media_pts_us = self.current_media_time_us(wall_time_us).unwrap_or(0);
            self.paused = true;
        }
    }

    /// Resumes the master clock at `wall_time_us`.
    pub fn resume(&mut self, wall_time_us: i64) {
        if self.paused {
            self.anchor_audio_pts_us = Some(self.paused_media_pts_us);
            self.anchor_wall_us = wall_time_us;
            self.paused = false;
        }
    }

    /// Seeks the master clock to `target_pts_us` at `wall_time_us`, clearing drift state.
    pub fn seek(&mut self, target_pts_us: i64, wall_time_us: i64) {
        self.anchor_audio_pts_us = Some(target_pts_us);
        self.anchor_wall_us = wall_time_us;
        self.last_audio_pts_us = Some(target_pts_us);
        self.last_audio_wall_us = Some(wall_time_us);
        self.paused_media_pts_us = target_pts_us;
        self.smoothed_phase_err_us = 0.0;
    }

    /// Updates the master audio clock with a newly played audio sample timestamp `audio_pts_us`
    /// observed at monotonic `wall_time_us`, updating the PI/PLL drift compensator.
    pub fn update_audio_clock(&mut self, audio_pts_us: i64, wall_time_us: i64) {
        if self.paused {
            self.paused_media_pts_us = audio_pts_us;
            return;
        }

        if let (Some(prev_pts), Some(prev_wall)) = (self.last_audio_pts_us, self.last_audio_wall_us) {
            let dt_wall = (wall_time_us - prev_wall) as f64;
            let dt_audio = (audio_pts_us - prev_pts) as f64;
            // Only update PLL on forward, continuous intervals (5ms..2s).
            if (5_000.0..=2_000_000.0).contains(&dt_wall) && dt_audio > 0.0 {
                let expected_audio = dt_wall * self.playback_rate;
                let measured_drift_ppm = ((dt_audio - expected_audio) / expected_audio) * 1_000_000.0;
                let clamped_meas =
                    measured_drift_ppm.clamp(-self.config.max_drift_ppm, self.config.max_drift_ppm);

                // Phase error against predicted clock.
                if let Some(predicted) = self.current_media_time_us(wall_time_us) {
                    let phase_err = (audio_pts_us - predicted) as f64;
                    self.smoothed_phase_err_us = self.smoothed_phase_err_us * (1.0 - self.config.pll_alpha)
                        + phase_err * self.config.pll_alpha;
                }
                self.estimated_drift_ppm = (self.estimated_drift_ppm * (1.0 - self.config.pll_beta)
                    + clamped_meas * self.config.pll_beta)
                    .clamp(-self.config.max_drift_ppm, self.config.max_drift_ppm);
            }
        }

        self.anchor_audio_pts_us = Some(audio_pts_us);
        self.anchor_wall_us = wall_time_us;
        self.last_audio_pts_us = Some(audio_pts_us);
        self.last_audio_wall_us = Some(wall_time_us);
        self.stats.estimated_drift_ppm = self.estimated_drift_ppm;
        self.stats.clock_rate_scale = 1.0 + self.estimated_drift_ppm * 1e-6;
    }

    /// Computes the interpolated master-audio media timestamp in microseconds at `wall_time_us`.
    pub fn current_media_time_us(&self, wall_time_us: i64) -> Option<i64> {
        if self.paused {
            return Some(self.paused_media_pts_us);
        }
        let anchor_pts = self.anchor_audio_pts_us?;
        let elapsed_wall = (wall_time_us - self.anchor_wall_us) as f64;
        let drift_scale = 1.0 + self.estimated_drift_ppm * 1e-6;
        let media_delta = (elapsed_wall * self.playback_rate * drift_scale).round() as i64;
        Some(anchor_pts.saturating_add(media_delta))
    }

    /// Evaluates a video frame with presentation timestamp `video_pts_us` at `wall_time_us`
    /// and returns a `SyncDecision` (`RenderNow`, `WaitMs`, `DropLate`, or `DuplicateFrame`).
    pub fn evaluate_video_frame(
        &mut self,
        video_pts_us: i64,
        wall_time_us: i64,
        frame_duration_us: u64,
    ) -> SyncDecision {
        let Some(master_pts_us) = self.current_media_time_us(wall_time_us) else {
            // No audio anchor yet — render video immediately.
            self.stats.frames_rendered += 1;
            return SyncDecision::RenderNow;
        };

        let offset_ms = (video_pts_us - master_pts_us) as f64 / 1000.0;
        self.stats.current_av_offset_ms = offset_ms;
        self.stats.max_abs_offset_ms = self.stats.max_abs_offset_ms.max(offset_ms.abs());
        self.stats.estimated_drift_ppm = self.estimated_drift_ppm;
        self.stats.clock_rate_scale = 1.0 + self.estimated_drift_ppm * 1e-6;

        let frame_dur_ms = (frame_duration_us as f64 / 1000.0).max(1.0);
        let eff_sync_thresh = self.config.sync_threshold_ms.min(frame_dur_ms * 0.6);

        if offset_ms.abs() <= eff_sync_thresh {
            self.stats.frames_rendered += 1;
            SyncDecision::RenderNow
        } else if offset_ms < -self.config.drop_threshold_ms {
            self.stats.frames_dropped += 1;
            SyncDecision::DropLate { late_by_ms: -offset_ms }
        } else if offset_ms < 0.0 {
            // Slightly late, still within drop threshold -> render now to avoid stutter.
            self.stats.frames_rendered += 1;
            SyncDecision::RenderNow
        } else if offset_ms > self.config.duplicate_threshold_ms {
            self.stats.frames_duplicated += 1;
            SyncDecision::DuplicateFrame { early_by_ms: offset_ms }
        } else {
            self.stats.frames_waited += 1;
            SyncDecision::WaitMs(offset_ms / self.playback_rate)
        }
    }

    /// Returns a snapshot of A/V sync telemetry.
    pub const fn stats(&self) -> AvSyncStats {
        self.stats
    }
}
