#![forbid(unsafe_code)]

//! Mobile OOM-Safe Image Sniffer, Display-Size Downsampling Decoder, Animated Frame Byte
//! Governor, Corrupt-Header Recovery & Dominant-Color Placeholder System.
//!
//! Designed for mobile and memory-constrained browser tabs (`nirvana_android`, `nirvana_gfx`),
//! this module ensures that untrusted image payloads on image-heavy and infinite-scroll pages
//! never allocate unbounded pixel buffers:
//!
//! 1. **Zero-Allocation Container Header Dimension Sniffer** ([`sniff_image_header`]):
//!    Parses PNG (`IHDR`/`acTL`), JPEG (`SOF0`..`SOF15` + `APP1` EXIF orientation `0x0112`),
//!    GIF (`GIF87a`/`GIF89a` logical screen + bounded frame scan), WebP (`VP8 `/`VP8L`/`VP8X` +
//!    `ANIM`/`ANMF`), BMP (`BITMAPINFOHEADER`..`BITMAPV5HEADER`), ICO/CUR (sharpest directory
//!    entry selector), AVIF/HEIF (ISO-BMFF `ftyp`/`meta`/`iprp`/`ipco`/`ispe` without touching
//!    `mdat`), TIFF/BigTIFF (`II`/`MM` IFD width/length), JPEG XL, and SVG root bounds before
//!    allocating any pixel buffer.
//! 2. **Decode-at-Display-Size & Mobile RAM Memory Governor** ([`TabImageMemoryGovernor`]):
//!    Enforces global (e.g. 96 MiB mobile cap), per-tab, and single-asset byte budgets,
//!    computes pressure levels ([`MemoryPressureLevel`]), blocks 50-MP+ / decompression-bomb
//!    inputs before decoding, governs animated image byte footprints (e.g. 12 MiB cap, frame
//!    decimation stride, and >= 16 ms frame delay clamping), and tracks evictable assets via
//!    [`DecodedAssetRegistry`].
//! 3. **High-Speed Separable Fixed-Point/Gamma-Aware Downscaler & Safe Wrappers**
//!    ([`RgbaDownscaleKernel`], [`safe_decode_bounded`], [`safe_prepare_animated_frames`]):
//!    Premultiplied-alpha separable horizontal/vertical resampling (2x..16x fast box, bilinear,
//!    Lanczos2, Lanczos3) with optional linear-light LUTs to eliminate transparent-edge halos.
//! 4. **BlurHash-Style Dominant-Color Placeholder, Corrupt Recovery & Telemetry**
//!    ([`DomPlaceholderSwatch`], [`recover_corrupt_image_bytes`], [`ImageDecodeStatsReport`]):
//!    Computes instant CLS-zero aspect-ratio boxes, 3x3 gradient swatches, graceful partial or
//!    truncated container repair, and structured metrics for host telemetry.

use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;

use crate::codec;
use crate::image::{self, AnimatedImage, DecodedImage, ImageError};
use crate::svg;

// ─────────────────────────────────────────────────────────────────────────────
// Budget & Safety Constants
// ─────────────────────────────────────────────────────────────────────────────

/// Default global decoded bitmap RAM budget for mobile devices (96 MiB).
pub const DEFAULT_MOBILE_GLOBAL_BUDGET_BYTES: usize = 96 * 1024 * 1024;

/// Low-RAM mobile device global decoded bitmap budget (64 MiB).
pub const DEFAULT_LOW_RAM_MOBILE_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Standard desktop global decoded bitmap budget (256 MiB).
pub const DEFAULT_DESKTOP_BUDGET_BYTES: usize = 256 * 1024 * 1024;

/// Default soft per-tab decoded image memory limit (32 MiB).
pub const DEFAULT_TAB_SOFT_CAP_BYTES: usize = 32 * 1024 * 1024;

/// Default hard per-tab decoded image memory limit (48 MiB).
pub const DEFAULT_TAB_HARD_CAP_BYTES: usize = 48 * 1024 * 1024;

/// Default maximum total RGBA8 bytes allowed for a single animated image (12 MiB).
pub const DEFAULT_MAX_ANIMATED_TOTAL_BYTES: usize = 12 * 1024 * 1024;

/// Default maximum RGBA8 bytes allowed for a single decoded still image (16 MiB).
pub const DEFAULT_MAX_SINGLE_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Default minimum animation frame delay in milliseconds (60 Hz ceiling).
pub const DEFAULT_MIN_ANIM_FRAME_DELAY_MS: u32 = 16;

/// Default maximum decoded side length on mobile displays (2048 px).
pub const DEFAULT_MAX_DECODED_DIMENSION_PX: u32 = 2048;

/// Absolute hard width or height rejected prior to any codec allocation (65536 px).
pub const ABSOLUTE_MAX_IMAGE_DIMENSION_PX: u32 = 65_536;

/// Absolute hard raw pixel count rejected prior to codec allocation (100 MP).
pub const ABSOLUTE_MAX_DECODE_PIXELS: u64 = 100_000_000;

/// Default maximum bytes scanned during zero-allocation header sniffing (512 KiB).
pub const DEFAULT_SNIFF_SCAN_BYTES: usize = 512 * 1024;

/// Fixed-point shift for separable Q12 resampling weights (4096 = 1.0).
const WEIGHT_Q12_SHIFT: i64 = 12;
const WEIGHT_Q12_ONE: i64 = 1 << WEIGHT_Q12_SHIFT;
const WEIGHT_Q12_HALF: i64 = WEIGHT_Q12_ONE / 2;

// ─────────────────────────────────────────────────────────────────────────────
// Container Format, Color Space, Orientation & Diagnostic Types
// ─────────────────────────────────────────────────────────────────────────────

/// Container and bitstream family identified by [`sniff_image_header`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageContainerFormat {
    Png,
    Apng,
    Jpeg,
    Gif87a,
    Gif89a,
    WebPVp8,
    WebPVp8L,
    WebPVp8X,
    Bmp,
    Ico,
    Cur,
    Avif,
    Heif,
    Jxl,
    TiffLittleEndian,
    TiffBigEndian,
    Svg,
    #[default]
    Unknown,
}

impl ImageContainerFormat {
    /// Returns `true` if this container format can carry multiple animation frames.
    #[inline]
    pub const fn is_animated_capable(self) -> bool {
        matches!(
            self,
            Self::Apng | Self::Gif87a | Self::Gif89a | Self::WebPVp8X | Self::Avif | Self::Heif
        )
    }

    /// Returns `true` if the format natively supports an alpha channel.
    #[inline]
    pub const fn supports_alpha(self) -> bool {
        matches!(
            self,
            Self::Png
                | Self::Apng
                | Self::Gif87a
                | Self::Gif89a
                | Self::WebPVp8
                | Self::WebPVp8L
                | Self::WebPVp8X
                | Self::Bmp
                | Self::Ico
                | Self::Cur
                | Self::Avif
                | Self::Heif
                | Self::Jxl
                | Self::TiffLittleEndian
                | Self::TiffBigEndian
                | Self::Svg
        )
    }

    /// Returns `true` for vector formats whose natural bounds scale cleanly.
    #[inline]
    pub const fn is_vector(self) -> bool {
        matches!(self, Self::Svg)
    }

    /// Returns the canonical MIME type string for this container format.
    #[inline]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png | Self::Apng => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif87a | Self::Gif89a => "image/gif",
            Self::WebPVp8 | Self::WebPVp8L | Self::WebPVp8X => "image/webp",
            Self::Bmp => "image/bmp",
            Self::Ico | Self::Cur => "image/x-icon",
            Self::Avif => "image/avif",
            Self::Heif => "image/heif",
            Self::Jxl => "image/jxl",
            Self::TiffLittleEndian | Self::TiffBigEndian => "image/tiff",
            Self::Svg => "image/svg+xml",
            Self::Unknown => "application/octet-stream",
        }
    }

    /// Returns the typical lowercase file extension without leading dot.
    #[inline]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Apng => "apng",
            Self::Jpeg => "jpg",
            Self::Gif87a | Self::Gif89a => "gif",
            Self::WebPVp8 | Self::WebPVp8L | Self::WebPVp8X => "webp",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Cur => "cur",
            Self::Avif => "avif",
            Self::Heif => "heif",
            Self::Jxl => "jxl",
            Self::TiffLittleEndian | Self::TiffBigEndian => "tiff",
            Self::Svg => "svg",
            Self::Unknown => "bin",
        }
    }

    /// Maps this detailed container format to `crate::codec::Format` when supported by
    /// the built-in raster codecs.
    #[inline]
    pub const fn to_codec_format(self) -> Option<codec::Format> {
        match self {
            Self::Png | Self::Apng => Some(codec::Format::Png),
            Self::Jpeg => Some(codec::Format::Jpeg),
            Self::Gif87a | Self::Gif89a => Some(codec::Format::Gif),
            Self::WebPVp8 | Self::WebPVp8L | Self::WebPVp8X => Some(codec::Format::WebP),
            Self::Bmp => Some(codec::Format::Bmp),
            Self::Ico | Self::Cur => Some(codec::Format::Ico),
            Self::Avif => Some(codec::Format::Avif),
            Self::Jxl => Some(codec::Format::Jxl),
            Self::TiffLittleEndian | Self::TiffBigEndian => Some(codec::Format::Tiff),
            Self::Heif | Self::Svg | Self::Unknown => None,
        }
    }
}

/// PNG `IHDR` color type field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PngColorType {
    Grayscale,
    Rgb,
    Indexed,
    GrayscaleAlpha,
    Rgba,
    Unknown(u8),
}

impl PngColorType {
    /// Parses a raw PNG `IHDR` color-type byte.
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Grayscale,
            2 => Self::Rgb,
            3 => Self::Indexed,
            4 => Self::GrayscaleAlpha,
            6 => Self::Rgba,
            other => Self::Unknown(other),
        }
    }

    /// Returns the number of channels per pixel before palette expansion.
    #[inline]
    pub const fn channels(self) -> u8 {
        match self {
            Self::Grayscale | Self::Indexed => 1,
            Self::GrayscaleAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
            Self::Unknown(_) => 4,
        }
    }

    /// Returns `true` if the color type itself contains an alpha channel.
    #[inline]
    pub const fn has_intrinsic_alpha(self) -> bool {
        matches!(self, Self::GrayscaleAlpha | Self::Rgba)
    }

    /// Validates whether `bit_depth` is legal for this PNG color type per ISO/IEC 15948.
    #[inline]
    pub const fn is_valid_bit_depth(self, bit_depth: u8) -> bool {
        match self {
            Self::Grayscale => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
            Self::Indexed => matches!(bit_depth, 1 | 2 | 4 | 8),
            Self::Rgb | Self::GrayscaleAlpha | Self::Rgba => matches!(bit_depth, 8 | 16),
            Self::Unknown(_) => false,
        }
    }
}

/// JPEG Start-Of-Frame coding mode (`SOF0`..`SOF15`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JpegScanMode {
    BaselineDct,
    ExtendedSequentialDct,
    ProgressiveDct,
    Lossless,
    Differential,
    Arithmetic,
    Unknown(u8),
}

impl JpegScanMode {
    /// Classifies a JPEG `SOFn` marker second byte (`0xC0`..`0xCF`, excluding DHT/DAC/JPG).
    #[inline]
    pub const fn from_marker(marker: u8) -> Self {
        match marker {
            0xC0 => Self::BaselineDct,
            0xC1 => Self::ExtendedSequentialDct,
            0xC2 => Self::ProgressiveDct,
            0xC3 => Self::Lossless,
            0xC5..=0xC7 => Self::Differential,
            0xC9..=0xCB | 0xCD..=0xCF => Self::Arithmetic,
            other => Self::Unknown(other),
        }
    }

    /// Returns `true` if the JPEG uses progressive multi-scan coding.
    #[inline]
    pub const fn is_progressive(self) -> bool {
        matches!(self, Self::ProgressiveDct)
    }
}

/// EXIF orientation tag (`0x0112`) values 1..=8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExifOrientation {
    /// 1: Normal (0 deg rotation).
    #[default]
    TopLeft = 1,
    /// 2: Mirror horizontal.
    TopRight = 2,
    /// 3: Rotate 180 deg.
    BottomRight = 3,
    /// 4: Mirror vertical.
    BottomLeft = 4,
    /// 5: Mirror horizontal and rotate 270 deg CW (transpose).
    LeftTop = 5,
    /// 6: Rotate 90 deg CW.
    RightTop = 6,
    /// 7: Mirror horizontal and rotate 90 deg CW (transverse).
    RightBottom = 7,
    /// 8: Rotate 270 deg CW (90 deg CCW).
    LeftBottom = 8,
}

impl ExifOrientation {
    /// Converts a raw EXIF `0x0112` tag integer into an [`ExifOrientation`].
    #[inline]
    pub const fn from_u16(val: u16) -> Option<Self> {
        match val {
            1 => Some(Self::TopLeft),
            2 => Some(Self::TopRight),
            3 => Some(Self::BottomRight),
            4 => Some(Self::BottomLeft),
            5 => Some(Self::LeftTop),
            6 => Some(Self::RightTop),
            7 => Some(Self::RightBottom),
            8 => Some(Self::LeftBottom),
            _ => None,
        }
    }

    /// Returns `true` if applying this orientation swaps image width and height.
    #[inline]
    pub const fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::LeftTop | Self::RightTop | Self::RightBottom | Self::LeftBottom
        )
    }

    /// Returns the display dimensions `(width, height)` after applying orientation.
    #[inline]
    pub const fn oriented_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Returns `true` if no pixel transformation is needed.
    #[inline]
    pub const fn is_identity(self) -> bool {
        matches!(self, Self::TopLeft)
    }
}

/// Applies an [`ExifOrientation`] transform to a tightly packed RGBA8 buffer.
///
/// Returns `(out_width, out_height, out_pixels)`. If the buffer length does not match
/// `width * height * 4` or dimensions are zero, returns the input unchanged.
pub fn apply_exif_orientation_rgba8(
    pixels: &[u8],
    width: u32,
    height: u32,
    orientation: ExifOrientation,
) -> (u32, u32, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    let Some(expected) = w.checked_mul(h).and_then(|n| n.checked_mul(4)) else {
        return (width, height, pixels.to_vec());
    };
    if w == 0 || h == 0 || pixels.len() != expected || orientation.is_identity() {
        return (width, height, pixels.to_vec());
    }

    let (ow, oh) = orientation.oriented_dimensions(width, height);
    let ow_u = ow as usize;
    let mut out = vec![0u8; expected];

    for sy in 0..h {
        let src_row = sy * w * 4;
        for sx in 0..w {
            let (dx, dy) = match orientation {
                ExifOrientation::TopLeft => (sx, sy),
                ExifOrientation::TopRight => (w - 1 - sx, sy),
                ExifOrientation::BottomRight => (w - 1 - sx, h - 1 - sy),
                ExifOrientation::BottomLeft => (sx, h - 1 - sy),
                ExifOrientation::LeftTop => (sy, sx),
                ExifOrientation::RightTop => (h - 1 - sy, sx),
                ExifOrientation::RightBottom => (h - 1 - sy, w - 1 - sx),
                ExifOrientation::LeftBottom => (sy, w - 1 - sx),
            };
            let si = src_row + sx * 4;
            let di = (dy * ow_u + dx) * 4;
            out[di..di + 4].copy_from_slice(&pixels[si..si + 4]);
        }
    }

    (ow, oh, out)
}

/// Best-effort color space hint extracted from container chunks/APP markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorSpaceHint {
    #[default]
    Unknown,
    Srgb,
    DisplayP3,
    AdobeRgb,
    Cmyk,
    YCbCr,
    Grayscale,
}

/// Single entry inside an ICO (`type == 1`) or CUR (`type == 2`) directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcoDirectoryEntry {
    pub index: usize,
    pub width: u32,
    pub height: u32,
    pub color_count: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub bytes_in_res: u32,
    pub image_offset: u32,
    pub is_png_payload: bool,
    pub payload_valid: bool,
}

impl IcoDirectoryEntry {
    /// Pixel area (`width * height`).
    #[inline]
    pub const fn pixel_area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Longest edge in pixels.
    #[inline]
    pub const fn max_side(&self) -> u32 {
        if self.width >= self.height {
            self.width
        } else {
            self.height
        }
    }
}

/// Strategy explanation for how an ICO/CUR entry was picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IcoSelectionReason {
    ExactMatch,
    SharpestWithinTarget,
    SmallestLargerThanTarget,
    LargestAvailable,
    SingleEntry,
}

/// Selected entry returned by [`select_best_ico_entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoSelectionResult {
    pub chosen_index: usize,
    pub entry: IcoDirectoryEntry,
    pub all_entries_count: usize,
    pub reason: IcoSelectionReason,
}

/// Parsed ISO-BMFF box header (`ftyp`, `meta`, `iprp`, `ipco`, `ispe`, `mdat`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoBmffBoxHeader {
    pub box_type: [u8; 4],
    pub header_size: usize,
    pub total_size: u64,
    pub payload_offset: usize,
    pub payload_len: usize,
}

/// Non-fatal anomalies detected while sniffing an image header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SniffWarning {
    TruncatedHeader,
    ZeroDimension,
    ExcessiveDimensions,
    DecompressionBombRisk,
    CorruptChunkLength,
    MissingIendOrEoi,
    MalformedExifOrientation,
    InvalidGifScreenDescriptor,
    OutOfBoundsIcoEntry,
    ExtremeAspectRatio,
    SuspiciousFrameCount,
}

/// Fatal errors preventing header identification or dimension extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderSniffError {
    EmptyInput,
    TooShort,
    UnrecognizedMagic,
    CorruptHeader(String),
    DimensionOverflow,
    UnsupportedVariant(String),
}

impl fmt::Display for HeaderSniffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => f.write_str("empty image payload"),
            Self::TooShort => f.write_str("image payload too short for container header"),
            Self::UnrecognizedMagic => f.write_str("unrecognized image container signature"),
            Self::CorruptHeader(msg) => write!(f, "corrupt image header: {msg}"),
            Self::DimensionOverflow => f.write_str("image dimensions overflow safe pixel bounds"),
            Self::UnsupportedVariant(msg) => write!(f, "unsupported image variant: {msg}"),
        }
    }
}

impl std::error::Error for HeaderSniffError {}

/// Tunable bounds for [`sniff_image_header_with_options`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SniffOptions {
    /// Target display size in pixels used when picking the sharpest ICO/CUR entry.
    pub target_icon_size: u32,
    /// Maximum prefix bytes scanned when walking chunks/markers/frames.
    pub max_scan_bytes: usize,
    /// Maximum GIF/WebP/APNG frames counted during header sniffing.
    pub max_frames_to_scan: u32,
    /// Maximum TIFF/EXIF IFD entries inspected per IFD.
    pub max_ifd_entries: u16,
    /// Maximum ISO-BMFF recursion depth.
    pub max_isobmff_depth: u8,
    /// Compression expansion ratio (`raw_rgba_bytes / compressed_len`) above which an
    /// image is flagged as a decompression bomb suspect.
    pub bomb_ratio_threshold: f32,
    /// Dimension threshold above which [`SniffWarning::ExcessiveDimensions`] is emitted.
    pub max_safe_dimension: u32,
}

impl Default for SniffOptions {
    fn default() -> Self {
        Self {
            target_icon_size: 64,
            max_scan_bytes: DEFAULT_SNIFF_SCAN_BYTES,
            max_frames_to_scan: 2_048,
            max_ifd_entries: 128,
            max_isobmff_depth: 10,
            bomb_ratio_threshold: 400.0,
            max_safe_dimension: ABSOLUTE_MAX_IMAGE_DIMENSION_PX,
        }
    }
}

/// Metadata extracted by the zero-allocation binary header sniffer before pixel decode.
#[derive(Debug, Clone, PartialEq)]
pub struct SniffedImageHeader {
    pub format: ImageContainerFormat,
    pub width: u32,
    pub height: u32,
    pub oriented_width: u32,
    pub oriented_height: u32,
    pub bit_depth: u8,
    pub channels: u8,
    pub has_alpha: bool,
    pub is_animated: bool,
    pub frame_count_hint: Option<u32>,
    pub loop_count_hint: Option<u16>,
    pub jpeg_mode: Option<JpegScanMode>,
    pub exif_orientation: Option<ExifOrientation>,
    pub png_color_type: Option<PngColorType>,
    pub is_interlaced: bool,
    pub ico_selected: Option<IcoSelectionResult>,
    pub color_space_hint: ColorSpaceHint,
    pub raw_pixel_count: u64,
    pub estimated_rgba8_bytes: u64,
    pub compression_ratio_hint: f32,
    pub is_bomb_suspect: bool,
    pub warnings: Vec<SniffWarning>,
    pub bytes_inspected: usize,
}

impl SniffedImageHeader {
    fn base(format: ImageContainerFormat, width: u32, height: u32, input_len: usize) -> Self {
        let raw_pixel_count = (width as u64).saturating_mul(height as u64);
        let estimated_rgba8_bytes = raw_pixel_count.saturating_mul(4);
        let compression_ratio_hint = if input_len == 0 {
            0.0
        } else {
            estimated_rgba8_bytes as f32 / input_len as f32
        };
        Self {
            format,
            width,
            height,
            oriented_width: width,
            oriented_height: height,
            bit_depth: 8,
            channels: 4,
            has_alpha: format.supports_alpha(),
            is_animated: false,
            frame_count_hint: None,
            loop_count_hint: None,
            jpeg_mode: None,
            exif_orientation: None,
            png_color_type: None,
            is_interlaced: false,
            ico_selected: None,
            color_space_hint: ColorSpaceHint::Unknown,
            raw_pixel_count,
            estimated_rgba8_bytes,
            compression_ratio_hint,
            is_bomb_suspect: false,
            warnings: Vec::new(),
            bytes_inspected: 0,
        }
    }

    fn finalize_metrics(&mut self, input_len: usize, options: &SniffOptions) {
        self.raw_pixel_count = (self.width as u64).saturating_mul(self.height as u64);
        self.estimated_rgba8_bytes = self.raw_pixel_count.saturating_mul(4);
        let (ow, oh) = match self.exif_orientation {
            Some(orient) => orient.oriented_dimensions(self.width, self.height),
            None => (self.width, self.height),
        };
        self.oriented_width = ow;
        self.oriented_height = oh;
        self.compression_ratio_hint = if input_len == 0 {
            0.0
        } else {
            self.estimated_rgba8_bytes as f32 / input_len as f32
        };

        if self.width == 0 || self.height == 0 {
            self.push_warning(SniffWarning::ZeroDimension);
        }
        if self.width > options.max_safe_dimension || self.height > options.max_safe_dimension {
            self.push_warning(SniffWarning::ExcessiveDimensions);
            self.is_bomb_suspect = true;
        }
        if self.raw_pixel_count > ABSOLUTE_MAX_DECODE_PIXELS {
            self.push_warning(SniffWarning::DecompressionBombRisk);
            self.is_bomb_suspect = true;
        }
        // Only flag compression ratio bombs when uncompressed image is meaningfully large (>= 4 MiB)
        // so tiny solid-color PNGs/GIFs (e.g. 64x64) are not false-flagged.
        if !self.format.is_vector()
            && self.estimated_rgba8_bytes >= 4 * 1024 * 1024
            && self.compression_ratio_hint >= options.bomb_ratio_threshold
        {
            self.push_warning(SniffWarning::DecompressionBombRisk);
            self.is_bomb_suspect = true;
        }
        if self.width > 0 && self.height > 0 {
            let ratio = self.width.max(self.height) as f32 / self.width.min(self.height) as f32;
            if ratio > 64.0 {
                self.push_warning(SniffWarning::ExtremeAspectRatio);
            }
        }
        if let Some(frames) = self.frame_count_hint
            && frames > 600
        {
            self.push_warning(SniffWarning::SuspiciousFrameCount);
        }
    }

    fn push_warning(&mut self, w: SniffWarning) {
        if !self.warnings.contains(&w) {
            self.warnings.push(w);
        }
    }

    /// Intrinsic aspect ratio `width / height` (returns `1.0` if height is zero).
    #[inline]
    pub fn aspect_ratio(&self) -> f32 {
        if self.height == 0 {
            1.0
        } else {
            self.width as f32 / self.height as f32
        }
    }

    /// Oriented aspect ratio `oriented_width / oriented_height`.
    #[inline]
    pub fn oriented_aspect_ratio(&self) -> f32 {
        if self.oriented_height == 0 {
            1.0
        } else {
            self.oriented_width as f32 / self.oriented_height as f32
        }
    }

    /// Megapixels (`raw_pixel_count / 1_000_000.0`).
    #[inline]
    pub fn megapixels(&self) -> f64 {
        self.raw_pixel_count as f64 / 1_000_000.0
    }

    /// Returns `true` if raw pixel count is non-zero and `<= max_pixels`.
    #[inline]
    pub const fn fits_within_pixels(&self, max_pixels: u64) -> bool {
        self.raw_pixel_count > 0 && self.raw_pixel_count <= max_pixels
    }

    /// Returns `true` if estimated RGBA8 memory (accounting for animations) exceeds `budget_bytes`.
    #[inline]
    pub fn is_high_risk_for_budget(&self, budget_bytes: usize) -> bool {
        let frames = self.frame_count_hint.unwrap_or(1).max(1) as u64;
        let total = if self.is_animated {
            self.estimated_rgba8_bytes.saturating_mul(frames.min(16))
        } else {
            self.estimated_rgba8_bytes
        };
        self.is_bomb_suspect || total > budget_bytes as u64
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Bounds-Checked Zero-Allocation Slice & Bit Readers
// ─────────────────────────────────────────────────────────────────────────────

struct SliceCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceCursor<'a> {
    #[inline]
    const fn with_offset(data: &'a [u8], pos: usize) -> Self {
        let clamped = if pos > data.len() { data.len() } else { pos };
        Self { data, pos: clamped }
    }

    #[inline]
    fn read_u8(&mut self) -> Option<u8> {
        let v = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    #[inline]
    fn read_u16_be(&mut self) -> Option<u16> {
        let s = self.data.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_be_bytes([s[0], s[1]]))
    }

    #[inline]
    fn read_u16_le(&mut self) -> Option<u16> {
        let s = self.data.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }

    #[inline]
    fn read_u32_be(&mut self) -> Option<u32> {
        let s = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    #[inline]
    fn read_u32_le(&mut self) -> Option<u32> {
        let s = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    #[inline]
    fn read_bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let s = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(s)
    }

    #[inline]
    fn skip(&mut self, len: usize) -> bool {
        if let Some(end) = self.pos.checked_add(len)
            && end <= self.data.len()
        {
            self.pos = end;
            return true;
        }
        false
    }
}

/// LSB-first bit reader for JPEG XL bare codestreams and compact headers.
struct LsbBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> LsbBitReader<'a> {
    #[inline]
    const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    #[inline]
    fn read_bits(&mut self, count: u8) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if count > 32 {
            return None;
        }
        let mut out = 0u32;
        for i in 0..count {
            let byte = *self.data.get(self.byte_pos)?;
            let bit = (byte >> self.bit_pos) & 1;
            out |= u32::from(bit) << i;
            self.bit_pos += 1;
            if self.bit_pos == 8 {
                self.bit_pos = 0;
                self.byte_pos += 1;
            }
        }
        Some(out)
    }

    #[inline]
    fn read_bool(&mut self) -> Option<bool> {
        self.read_bits(1).map(|v| v != 0)
    }
}

#[inline]
fn read_u16_endian(slice: &[u8], little_endian: bool) -> Option<u16> {
    if slice.len() < 2 {
        return None;
    }
    Some(if little_endian {
        u16::from_le_bytes([slice[0], slice[1]])
    } else {
        u16::from_be_bytes([slice[0], slice[1]])
    })
}

#[inline]
fn read_u32_endian(slice: &[u8], little_endian: bool) -> Option<u32> {
    if slice.len() < 4 {
        return None;
    }
    Some(if little_endian {
        u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
    } else {
        u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
    })
}

#[inline]
fn read_u64_endian(slice: &[u8], little_endian: bool) -> Option<u64> {
    if slice.len() < 8 {
        return None;
    }
    let arr: [u8; 8] = slice[..8].try_into().ok()?;
    Some(if little_endian {
        u64::from_le_bytes(arr)
    } else {
        u64::from_be_bytes(arr)
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Top-Level Zero-Allocation Sniff Entry Points
// ─────────────────────────────────────────────────────────────────────────────

/// Sniffs an image container header using default [`SniffOptions`] without allocating
/// any pixel buffer.
pub fn sniff_image_header(bytes: &[u8]) -> Result<SniffedImageHeader, HeaderSniffError> {
    sniff_image_header_with_options(bytes, &SniffOptions::default())
}

/// Sniffs an image container header with explicit [`SniffOptions`] without allocating
/// any pixel buffer.
pub fn sniff_image_header_with_options(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.is_empty() {
        return Err(HeaderSniffError::EmptyInput);
    }

    let mut hdr = if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        sniff_png_header(bytes, options)?
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        sniff_jpeg_header(bytes, options)?
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        sniff_gif_header(bytes, options)?
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        sniff_webp_header(bytes, options)?
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        sniff_bmp_header(bytes)?
    } else if is_ico_or_cur_magic(bytes) {
        sniff_ico_cur_header(bytes, options)?
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        if is_jxl_isobmff_magic(bytes) {
            sniff_jxl_header(bytes, options)?
        } else {
            sniff_avif_heif_header(bytes, options)?
        }
    } else if is_jxl_codestream_magic(bytes) || is_jxl_isobmff_magic(bytes) {
        sniff_jxl_header(bytes, options)?
    } else if is_tiff_magic(bytes) {
        sniff_tiff_header(bytes, options)?
    } else if svg::is_svg_bytes(bytes) {
        sniff_svg_header(bytes, options)?
    } else if bytes.len() < 8 {
        return Err(HeaderSniffError::TooShort);
    } else {
        return Err(HeaderSniffError::UnrecognizedMagic);
    };

    hdr.finalize_metrics(bytes.len(), options);
    Ok(hdr)
}

#[inline]
fn is_ico_or_cur_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 6
        && bytes[0] == 0
        && bytes[1] == 0
        && matches!(bytes[2], 1 | 2)
        && bytes[3] == 0
        && u16::from_le_bytes([bytes[4], bytes[5]]) > 0
}

#[inline]
fn is_tiff_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0")
        || bytes.starts_with(b"MM\0*")
        || bytes.starts_with(b"II+\0")
        || bytes.starts_with(b"MM\0+")
}

#[inline]
fn is_jxl_codestream_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0x0A])
}

#[inline]
fn is_jxl_isobmff_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(&[
        0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
    ])
}

// ─────────────────────────────────────────────────────────────────────────────
// 1A. PNG / APNG Zero-Allocation Header Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_png_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 29 {
        return Err(HeaderSniffError::TooShort);
    }
    let mut cur = SliceCursor::with_offset(bytes, 8);
    let scan_limit = bytes.len().min(options.max_scan_bytes);

    let mut header_seen = false;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 8u8;
    let mut png_color = PngColorType::Rgba;
    let mut interlaced = false;
    let mut has_trns = false;
    let mut is_apng = false;
    let mut frame_count: Option<u32> = None;
    let mut loop_count: Option<u16> = None;
    let mut fctl_count = 0u32;
    let mut idat_bytes_total = 0usize;
    let mut color_space = ColorSpaceHint::Unknown;
    let mut saw_iend = false;
    let mut warnings = Vec::new();
    let mut chunks_visited = 0u32;

    while cur.pos + 8 <= scan_limit && chunks_visited < 4096 {
        chunks_visited += 1;
        let Some(chunk_len) = cur.read_u32_be() else {
            warnings.push(SniffWarning::TruncatedHeader);
            break;
        };
        let Some(kind) = cur.read_bytes(4) else {
            warnings.push(SniffWarning::TruncatedHeader);
            break;
        };
        let len_usize = chunk_len as usize;
        if len_usize > bytes.len().saturating_sub(cur.pos) {
            warnings.push(SniffWarning::CorruptChunkLength);
            // Still try to validate IHDR if it was already parsed; otherwise fail cleanly.
            if !header_seen {
                return Err(HeaderSniffError::CorruptHeader(
                    "PNG chunk length exceeds input".into(),
                ));
            }
            break;
        }
        let body = &bytes[cur.pos..cur.pos + len_usize];

        match kind {
            b"IHDR" => {
                if body.len() < 13 {
                    return Err(HeaderSniffError::CorruptHeader("short PNG IHDR".into()));
                }
                width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                bit_depth = body[8];
                png_color = PngColorType::from_u8(body[9]);
                let compression = body[10];
                let filter = body[11];
                let interlace_byte = body[12];
                if compression != 0 || filter != 0 || interlace_byte > 1 {
                    return Err(HeaderSniffError::UnsupportedVariant(
                        "invalid PNG compression/filter/interlace byte".into(),
                    ));
                }
                if !png_color.is_valid_bit_depth(bit_depth) {
                    return Err(HeaderSniffError::CorruptHeader(format!(
                        "invalid PNG color type {:?} / bit depth {}",
                        png_color, bit_depth
                    )));
                }
                interlaced = interlace_byte == 1;
                if matches!(png_color, PngColorType::Grayscale | PngColorType::GrayscaleAlpha) {
                    color_space = ColorSpaceHint::Grayscale;
                }
                header_seen = true;
            }
            b"acTL" => {
                if body.len() >= 8 {
                    let frames = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                    let plays = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                    is_apng = true;
                    frame_count = Some(frames.max(1));
                    loop_count = Some(plays.min(u32::from(u16::MAX)) as u16);
                }
            }
            b"fcTL" => {
                fctl_count = fctl_count.saturating_add(1);
                if fctl_count > options.max_frames_to_scan {
                    break;
                }
            }
            b"tRNS" => {
                has_trns = true;
            }
            b"sRGB" => {
                color_space = ColorSpaceHint::Srgb;
            }
            b"iCCP" => {
                color_space = detect_icc_color_space(body);
            }
            b"IDAT" => {
                idat_bytes_total = idat_bytes_total.saturating_add(len_usize);
                // Once we have seen IHDR and sampled IDAT bytes, stop if we already got animation
                // metadata or if we are past 64 KiB of chunks so large PNGs sniff in microseconds.
                if header_seen && cur.pos > 64 * 1024 {
                    break;
                }
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }

        // Advance over chunk payload + 4-byte CRC.
        if !cur.skip(len_usize.saturating_add(4)) {
            warnings.push(SniffWarning::TruncatedHeader);
            break;
        }
    }

    if !header_seen {
        return Err(HeaderSniffError::CorruptHeader("missing PNG IHDR".into()));
    }
    if width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero PNG dimensions in IHDR".into(),
        ));
    }

    // If the entire file fit within scan_limit and we reached EOF without IEND, warn.
    if bytes.len() <= scan_limit && !saw_iend && cur.pos >= bytes.len().saturating_sub(4) {
        warnings.push(SniffWarning::MissingIendOrEoi);
    }

    let fmt = if is_apng {
        ImageContainerFormat::Apng
    } else {
        ImageContainerFormat::Png
    };
    let mut hdr = SniffedImageHeader::base(fmt, width, height, bytes.len());
    hdr.bit_depth = bit_depth;
    hdr.channels = png_color.channels();
    hdr.has_alpha = png_color.has_intrinsic_alpha() || has_trns;
    hdr.png_color_type = Some(png_color);
    hdr.is_interlaced = interlaced;
    hdr.is_animated = is_apng && frame_count.unwrap_or(1) > 1;
    hdr.frame_count_hint = frame_count.or(if fctl_count > 1 { Some(fctl_count) } else { None });
    hdr.loop_count_hint = loop_count;
    hdr.color_space_hint = color_space;
    hdr.bytes_inspected = cur.pos;
    if idat_bytes_total > 0 {
        let ratio = hdr.estimated_rgba8_bytes as f32 / idat_bytes_total as f32;
        if hdr.estimated_rgba8_bytes >= 4 * 1024 * 1024 && ratio >= options.bomb_ratio_threshold {
            warnings.push(SniffWarning::DecompressionBombRisk);
            hdr.is_bomb_suspect = true;
        }
    }
    for w in warnings {
        hdr.push_warning(w);
    }
    Ok(hdr)
}

fn detect_icc_color_space(icc_chunk: &[u8]) -> ColorSpaceHint {
    let limit = icc_chunk.len().min(256);
    let prefix = &icc_chunk[..limit];
    if contains_ascii_ci(prefix, b"display p3") || contains_ascii_ci(prefix, b"p3") {
        ColorSpaceHint::DisplayP3
    } else if contains_ascii_ci(prefix, b"adobe rgb") {
        ColorSpaceHint::AdobeRgb
    } else if contains_ascii_ci(prefix, b"srgb") {
        ColorSpaceHint::Srgb
    } else {
        ColorSpaceHint::Unknown
    }
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

// ─────────────────────────────────────────────────────────────────────────────
// 1B. JPEG Zero-Allocation Header + EXIF Orientation Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_jpeg_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(HeaderSniffError::CorruptHeader("missing JPEG SOI".into()));
    }
    let mut cur = SliceCursor::with_offset(bytes, 2);
    let scan_limit = bytes.len().min(options.max_scan_bytes);

    let mut sof_found = false;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 8u8;
    let mut channels = 3u8;
    let mut scan_mode: Option<JpegScanMode> = None;
    let mut exif_orientation: Option<ExifOrientation> = None;
    let mut color_space = ColorSpaceHint::YCbCr;
    let mut adobe_transform: Option<u8> = None;
    let mut warnings = Vec::new();
    let mut markers_visited = 0u32;

    while cur.pos < scan_limit && markers_visited < 2048 {
        markers_visited += 1;
        // Skip fill 0xFF bytes before marker code.
        let mut b = match cur.read_u8() {
            Some(v) => v,
            None => {
                warnings.push(SniffWarning::TruncatedHeader);
                break;
            }
        };
        while b != 0xFF {
            b = match cur.read_u8() {
                Some(v) => v,
                None => break,
            };
        }
        if b != 0xFF {
            break;
        }
        let mut marker = match cur.read_u8() {
            Some(v) => v,
            None => {
                warnings.push(SniffWarning::TruncatedHeader);
                break;
            }
        };
        while marker == 0xFF {
            marker = match cur.read_u8() {
                Some(v) => v,
                None => break,
            };
        }
        if marker == 0x00 || marker == 0xFF {
            continue;
        }

        // Standalone markers without a 2-byte length field.
        match marker {
            0xD8 => continue, // SOI
            0xD9 => break,    // EOI
            0xD0..=0xD7 | 0x01 => continue, // RST0..RST7, TEM
            0xDA => {
                // Start of Scan: entropy-coded image data follows; header metadata is complete.
                break;
            }
            _ => {}
        }

        let Some(seg_len) = cur.read_u16_be() else {
            warnings.push(SniffWarning::TruncatedHeader);
            break;
        };
        if seg_len < 2 {
            warnings.push(SniffWarning::CorruptChunkLength);
            break;
        }
        let payload_len = usize::from(seg_len - 2);
        let available = bytes.len().saturating_sub(cur.pos);
        if payload_len > available {
            warnings.push(SniffWarning::TruncatedHeader);
            // Parse partial APP1/SOF if possible before stopping.
            let partial = &bytes[cur.pos..];
            if is_jpeg_sof_marker(marker) && partial.len() >= 5 && !sof_found {
                bit_depth = partial[0];
                height = u16::from_be_bytes([partial[1], partial[2]]) as u32;
                width = u16::from_be_bytes([partial[3], partial[4]]) as u32;
                channels = partial.get(5).copied().unwrap_or(3);
                scan_mode = Some(JpegScanMode::from_marker(marker));
                sof_found = true;
            }
            break;
        }

        let payload = &bytes[cur.pos..cur.pos + payload_len];
        if is_jpeg_sof_marker(marker) {
            if payload.len() < 6 {
                return Err(HeaderSniffError::CorruptHeader("short JPEG SOF segment".into()));
            }
            bit_depth = payload[0];
            height = u16::from_be_bytes([payload[1], payload[2]]) as u32;
            width = u16::from_be_bytes([payload[3], payload[4]]) as u32;
            channels = payload[5];
            scan_mode = Some(JpegScanMode::from_marker(marker));
            sof_found = true;

            if channels == 1 {
                color_space = ColorSpaceHint::Grayscale;
            } else if channels == 4 {
                color_space = ColorSpaceHint::Cmyk;
            }
        } else if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            // APP1 EXIF segment: extract Orientation (0x0112) and fallback dimensions.
            let tiff_slice = &payload[6..];
            let parsed = parse_tiff_ifd_summary(tiff_slice, options.max_ifd_entries);
            if let Some(orient) = parsed.orientation {
                exif_orientation = Some(orient);
            } else if parsed.bad_orientation {
                warnings.push(SniffWarning::MalformedExifOrientation);
            }
            // Some JPEGs with DNL (height == 0 in SOF) carry height in EXIF tags.
            if sof_found && height == 0 && parsed.image_length.unwrap_or(0) > 0 {
                height = parsed.image_length.unwrap_or(0);
            }
        } else if marker == 0xE2 && payload.starts_with(b"ICC_PROFILE\0") {
            color_space = detect_icc_color_space(&payload[12.min(payload.len())..]);
        } else if marker == 0xEE && payload.starts_with(b"Adobe") && payload.len() >= 12 {
            adobe_transform = Some(payload[11]);
        }

        if !cur.skip(payload_len) {
            break;
        }
        if sof_found && exif_orientation.is_some() && cur.pos > 16 * 1024 {
            // Early exit once we already have both SOF and EXIF orientation.
            break;
        }
    }

    if !sof_found {
        return Err(HeaderSniffError::CorruptHeader(
            "JPEG SOF frame marker not found".into(),
        ));
    }
    if width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero JPEG dimensions".into(),
        ));
    }

    if let Some(t) = adobe_transform {
        color_space = match (channels, t) {
            (3, 0) => ColorSpaceHint::Srgb,
            (4, 0) => ColorSpaceHint::Cmyk,
            _ => ColorSpaceHint::YCbCr,
        };
    }

    // Check EOI marker presence if file fits within quick tail check.
    if bytes.len() >= 2 && (bytes[bytes.len() - 2] != 0xFF || bytes[bytes.len() - 1] != 0xD9) {
        warnings.push(SniffWarning::MissingIendOrEoi);
    }

    let mut hdr = SniffedImageHeader::base(ImageContainerFormat::Jpeg, width, height, bytes.len());
    hdr.bit_depth = bit_depth;
    hdr.channels = channels;
    hdr.has_alpha = false;
    hdr.jpeg_mode = scan_mode;
    hdr.is_interlaced = scan_mode.is_some_and(JpegScanMode::is_progressive);
    hdr.exif_orientation = exif_orientation;
    hdr.color_space_hint = color_space;
    hdr.bytes_inspected = cur.pos;
    for w in warnings {
        hdr.push_warning(w);
    }
    Ok(hdr)
}

#[inline]
const fn is_jpeg_sof_marker(marker: u8) -> bool {
    matches!(
        marker,
        0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Shared TIFF / EXIF IFD Tag Reader (used by JPEG APP1 and TIFF/BigTIFF)
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct TiffIfdSummary {
    little_endian: bool,
    is_big_tiff: bool,
    image_width: Option<u32>,
    image_length: Option<u32>,
    bits_per_sample: Option<u8>,
    samples_per_pixel: Option<u8>,
    photometric: Option<u16>,
    orientation: Option<ExifOrientation>,
    has_extra_alpha: bool,
    bad_orientation: bool,
    valid_header: bool,
}

fn parse_tiff_ifd_summary(tiff: &[u8], max_entries: u16) -> TiffIfdSummary {
    let mut summary = TiffIfdSummary::default();
    if tiff.len() < 8 {
        return summary;
    }

    let little_endian = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return summary,
    };
    summary.little_endian = little_endian;

    let Some(magic) = read_u16_endian(&tiff[2..4], little_endian) else {
        return summary;
    };

    if magic == 42 {
        // Classic 32-bit TIFF.
        summary.valid_header = true;
        let Some(ifd_off_u32) = read_u32_endian(&tiff[4..8], little_endian) else {
            return summary;
        };
        let ifd_off = ifd_off_u32 as usize;
        if ifd_off.saturating_add(2) > tiff.len() {
            return summary;
        }
        let Some(raw_count) = read_u16_endian(&tiff[ifd_off..ifd_off + 2], little_endian) else {
            return summary;
        };
        let count = raw_count.min(max_entries) as usize;
        let entries_start = ifd_off + 2;

        for i in 0..count {
            let entry_off = entries_start + i * 12;
            let Some(entry) = tiff.get(entry_off..entry_off + 12) else {
                break;
            };
            let Some(tag) = read_u16_endian(&entry[0..2], little_endian) else {
                continue;
            };
            let Some(field_type) = read_u16_endian(&entry[2..4], little_endian) else {
                continue;
            };
            let Some(val_count) = read_u32_endian(&entry[4..8], little_endian) else {
                continue;
            };
            let val_bytes = &entry[8..12];

            let scalar_val = match field_type {
                1 | 2 => Some(u32::from(val_bytes[0])),
                3 => read_u16_endian(&val_bytes[0..2], little_endian).map(u32::from),
                4 => read_u32_endian(val_bytes, little_endian),
                _ => None,
            };

            apply_tiff_tag(
                &mut summary,
                tiff,
                little_endian,
                TiffTagField {
                    tag,
                    field_type,
                    val_count,
                    val_bytes_4: val_bytes,
                    scalar_val,
                },
            );
        }
    } else if magic == 43 && tiff.len() >= 16 {
        // BigTIFF (64-bit offsets).
        let Some(offset_byte_size) = read_u16_endian(&tiff[4..6], little_endian) else {
            return summary;
        };
        if offset_byte_size != 8 {
            return summary;
        }
        summary.is_big_tiff = true;
        summary.valid_header = true;
        let Some(ifd_off_u64) = read_u64_endian(&tiff[8..16], little_endian) else {
            return summary;
        };
        let Ok(ifd_off) = usize::try_from(ifd_off_u64) else {
            return summary;
        };
        if ifd_off.saturating_add(8) > tiff.len() {
            return summary;
        }
        let Some(raw_count) = read_u64_endian(&tiff[ifd_off..ifd_off + 8], little_endian) else {
            return summary;
        };
        let count = raw_count.min(u64::from(max_entries)) as usize;
        let entries_start = ifd_off + 8;

        for i in 0..count {
            let entry_off = entries_start + i * 20;
            let Some(entry) = tiff.get(entry_off..entry_off + 20) else {
                break;
            };
            let Some(tag) = read_u16_endian(&entry[0..2], little_endian) else {
                continue;
            };
            let Some(field_type) = read_u16_endian(&entry[2..4], little_endian) else {
                continue;
            };
            let Some(val_count_u64) = read_u64_endian(&entry[4..12], little_endian) else {
                continue;
            };
            let val_bytes = &entry[12..20];
            let scalar_val = match field_type {
                1 | 2 => Some(u32::from(val_bytes[0])),
                3 => read_u16_endian(&val_bytes[0..2], little_endian).map(u32::from),
                4 => read_u32_endian(&val_bytes[0..4], little_endian),
                16 => read_u64_endian(val_bytes, little_endian)
                    .and_then(|v| u32::try_from(v).ok()),
                _ => None,
            };
            apply_tiff_tag(
                &mut summary,
                tiff,
                little_endian,
                TiffTagField {
                    tag,
                    field_type,
                    val_count: val_count_u64.min(u64::from(u32::MAX)) as u32,
                    val_bytes_4: &val_bytes[0..4],
                    scalar_val,
                },
            );
        }
    }

    summary
}

struct TiffTagField<'a> {
    tag: u16,
    field_type: u16,
    val_count: u32,
    val_bytes_4: &'a [u8],
    scalar_val: Option<u32>,
}

fn apply_tiff_tag(
    summary: &mut TiffIfdSummary,
    tiff: &[u8],
    little_endian: bool,
    field: TiffTagField<'_>,
) {
    let tag = field.tag;
    let field_type = field.field_type;
    let val_count = field.val_count;
    let val_bytes_4 = field.val_bytes_4;
    let scalar_val = field.scalar_val;
    match tag {
        // ImageWidth (256)
        0x0100 => {
            if let Some(v) = scalar_val {
                summary.image_width = Some(v);
            }
        }
        // ImageLength (257)
        0x0101 => {
            if let Some(v) = scalar_val {
                summary.image_length = Some(v);
            }
        }
        // BitsPerSample (258)
        0x0102 => {
            if field_type == 3 && val_count > 2 {
                // Stored at external offset when > 2 SHORTs.
                if let Some(off) = read_u32_endian(val_bytes_4, little_endian)
                    && let Some(slice) = tiff.get(off as usize..off as usize + 2)
                    && let Some(b) = read_u16_endian(slice, little_endian)
                {
                    summary.bits_per_sample = Some(b.min(255) as u8);
                }
            } else if let Some(v) = scalar_val {
                summary.bits_per_sample = Some(v.min(255) as u8);
            }
        }
        // PhotometricInterpretation (262)
        0x0106 => {
            if let Some(v) = scalar_val {
                summary.photometric = Some(v as u16);
            }
        }
        // Orientation (274 = 0x0112)
        0x0112 => {
            if let Some(v) = scalar_val {
                if let Some(orient) = ExifOrientation::from_u16(v.min(u32::from(u16::MAX)) as u16)
                {
                    summary.orientation = Some(orient);
                } else {
                    summary.bad_orientation = true;
                }
            }
        }
        // SamplesPerPixel (277)
        0x0115 => {
            if let Some(v) = scalar_val {
                summary.samples_per_pixel = Some(v.clamp(1, 16) as u8);
            }
        }
        // ExtraSamples (338): 1 = associated alpha, 2 = unassociated alpha
        0x0152 => {
            if let Some(v) = scalar_val
                && matches!(v, 1 | 2)
            {
                summary.has_extra_alpha = true;
            }
        }
        _ => {}
    }
}

fn sniff_tiff_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 8 {
        return Err(HeaderSniffError::TooShort);
    }
    let summary = parse_tiff_ifd_summary(bytes, options.max_ifd_entries);
    if !summary.valid_header {
        return Err(HeaderSniffError::CorruptHeader(
            "invalid TIFF/BigTIFF byte-order or IFD header".into(),
        ));
    }
    let w = summary
        .image_width
        .ok_or_else(|| HeaderSniffError::CorruptHeader("TIFF IFD0 missing ImageWidth".into()))?;
    let h = summary
        .image_length
        .ok_or_else(|| HeaderSniffError::CorruptHeader("TIFF IFD0 missing ImageLength".into()))?;
    if w == 0 || h == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero TIFF dimensions".into(),
        ));
    }
    let fmt = if summary.little_endian {
        ImageContainerFormat::TiffLittleEndian
    } else {
        ImageContainerFormat::TiffBigEndian
    };
    let mut hdr = SniffedImageHeader::base(fmt, w, h, bytes.len());
    hdr.bit_depth = summary.bits_per_sample.unwrap_or(8);
    hdr.channels = summary.samples_per_pixel.unwrap_or(3);
    hdr.has_alpha = summary.has_extra_alpha || hdr.channels == 4 || hdr.channels == 2;
    hdr.exif_orientation = summary.orientation;
    hdr.color_space_hint = match summary.photometric {
        Some(0 | 1) => ColorSpaceHint::Grayscale,
        Some(2) => ColorSpaceHint::Srgb,
        Some(5) => ColorSpaceHint::Cmyk,
        Some(6) => ColorSpaceHint::YCbCr,
        _ => ColorSpaceHint::Unknown,
    };
    if summary.bad_orientation {
        hdr.push_warning(SniffWarning::MalformedExifOrientation);
    }
    hdr.bytes_inspected = bytes.len().min(options.max_scan_bytes);
    Ok(hdr)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1C. GIF87a / GIF89a Zero-Allocation Screen & Frame Walker
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_gif_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 13 {
        return Err(HeaderSniffError::TooShort);
    }
    let fmt = if bytes.starts_with(b"GIF89a") {
        ImageContainerFormat::Gif89a
    } else if bytes.starts_with(b"GIF87a") {
        ImageContainerFormat::Gif87a
    } else {
        return Err(HeaderSniffError::UnrecognizedMagic);
    };

    let mut cur = SliceCursor::with_offset(bytes, 6);
    let width = u32::from(cur.read_u16_le().ok_or(HeaderSniffError::TooShort)?);
    let height = u32::from(cur.read_u16_le().ok_or(HeaderSniffError::TooShort)?);
    let packed = cur.read_u8().ok_or(HeaderSniffError::TooShort)?;
    let _bg_index = cur.read_u8().ok_or(HeaderSniffError::TooShort)?;
    let _pixel_aspect = cur.read_u8().ok_or(HeaderSniffError::TooShort)?;

    if width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero GIF logical screen dimensions".into(),
        ));
    }

    let has_gct = (packed & 0x80) != 0;
    let color_resolution = ((packed >> 4) & 0x07) + 1;
    let gct_size_exp = packed & 0x07;
    let mut warnings = Vec::new();

    if has_gct {
        let gct_entries = 1usize << (usize::from(gct_size_exp) + 1);
        let gct_bytes = gct_entries * 3;
        if !cur.skip(gct_bytes) {
            warnings.push(SniffWarning::InvalidGifScreenDescriptor);
        }
    }

    let scan_limit = bytes.len().min(options.max_scan_bytes);
    let mut frame_count = 0u32;
    let mut has_transparency = false;
    let mut is_interlaced = false;
    let mut loop_count: Option<u16> = None;
    let mut saw_trailer = false;

    while cur.pos < scan_limit && frame_count < options.max_frames_to_scan {
        let Some(introducer) = cur.read_u8() else {
            warnings.push(SniffWarning::TruncatedHeader);
            break;
        };
        match introducer {
            // Trailer (;)
            0x3B => {
                saw_trailer = true;
                break;
            }
            // Image Descriptor (,)
            0x2C => {
                let Some(desc) = cur.read_bytes(9) else {
                    warnings.push(SniffWarning::TruncatedHeader);
                    break;
                };
                frame_count = frame_count.saturating_add(1);
                let img_packed = desc[8];
                if frame_count == 1 && (img_packed & 0x40) != 0 {
                    is_interlaced = true;
                }
                if (img_packed & 0x80) != 0 {
                    let lct_exp = img_packed & 0x07;
                    let lct_bytes = (1usize << (usize::from(lct_exp) + 1)) * 3;
                    if !cur.skip(lct_bytes) {
                        warnings.push(SniffWarning::TruncatedHeader);
                        break;
                    }
                }
                // LZW minimum code size byte
                if cur.read_u8().is_none() {
                    warnings.push(SniffWarning::TruncatedHeader);
                    break;
                }
                if !skip_gif_sub_blocks(&mut cur, scan_limit) {
                    warnings.push(SniffWarning::TruncatedHeader);
                    break;
                }
            }
            // Extension block (!)
            0x21 => {
                let Some(label) = cur.read_u8() else {
                    warnings.push(SniffWarning::TruncatedHeader);
                    break;
                };
                if label == 0xF9 {
                    // Graphic Control Extension
                    let Some(block_size) = cur.read_u8() else {
                        break;
                    };
                    if block_size >= 4
                        && let Some(gce) = cur.read_bytes(usize::from(block_size))
                    {
                        if (gce[0] & 0x01) != 0 {
                            has_transparency = true;
                        }
                        let _ = skip_gif_sub_blocks(&mut cur, scan_limit);
                    } else {
                        let _ = cur.skip(usize::from(block_size));
                        let _ = skip_gif_sub_blocks(&mut cur, scan_limit);
                    }
                } else if label == 0xFF {
                    // Application Extension (check NETSCAPE2.0 loop count)
                    let Some(block_size) = cur.read_u8() else {
                        break;
                    };
                    let app_id = cur.read_bytes(usize::from(block_size));
                    let is_netscape = app_id.is_some_and(|id| {
                        id.starts_with(b"NETSCAPE2.0") || id.starts_with(b"ANIMEXTS1.0")
                    });
                    if is_netscape
                        && let Some(sub_len) = cur.read_u8()
                    {
                        if sub_len >= 3
                            && let Some(sub) = cur.read_bytes(usize::from(sub_len))
                        {
                            if sub[0] == 1 {
                                loop_count = Some(u16::from_le_bytes([sub[1], sub[2]]));
                            }
                            let _ = skip_gif_sub_blocks(&mut cur, scan_limit);
                        } else {
                            let _ = cur.skip(usize::from(sub_len));
                            let _ = skip_gif_sub_blocks(&mut cur, scan_limit);
                        }
                    } else if !skip_gif_sub_blocks(&mut cur, scan_limit) {
                        break;
                    }
                } else if !skip_gif_sub_blocks(&mut cur, scan_limit) {
                    warnings.push(SniffWarning::TruncatedHeader);
                    break;
                }
            }
            // Padding or trailing null bytes before EOF
            0x00 => continue,
            _ => {
                // Corrupt stream marker inside GIF sub-blocks; stop cleanly.
                warnings.push(SniffWarning::CorruptChunkLength);
                break;
            }
        }
    }

    if bytes.len() <= scan_limit && !saw_trailer && frame_count > 0 {
        warnings.push(SniffWarning::MissingIendOrEoi);
    }

    let mut hdr = SniffedImageHeader::base(fmt, width, height, bytes.len());
    hdr.bit_depth = color_resolution;
    hdr.channels = if has_transparency { 4 } else { 3 };
    hdr.has_alpha = has_transparency;
    hdr.is_interlaced = is_interlaced;
    hdr.is_animated = frame_count > 1;
    hdr.frame_count_hint = Some(frame_count.max(1));
    hdr.loop_count_hint = loop_count;
    hdr.color_space_hint = ColorSpaceHint::Srgb;
    hdr.bytes_inspected = cur.pos;
    for w in warnings {
        hdr.push_warning(w);
    }
    Ok(hdr)
}

fn skip_gif_sub_blocks(cur: &mut SliceCursor<'_>, scan_limit: usize) -> bool {
    let mut blocks = 0u32;
    while cur.pos < scan_limit && blocks < 65_536 {
        blocks += 1;
        let Some(len) = cur.read_u8() else {
            return false;
        };
        if len == 0 {
            return true;
        }
        if !cur.skip(usize::from(len)) {
            return false;
        }
    }
    false
}

// ─────────────────────────────────────────────────────────────────────────────
// 1D. WebP Zero-Allocation Container & Bitstream Header Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_webp_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 20 {
        return Err(HeaderSniffError::TooShort);
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(HeaderSniffError::UnrecognizedMagic);
    }

    let declared_riff = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let riff_end = declared_riff.saturating_add(8).min(bytes.len());
    let scan_end = riff_end.min(options.max_scan_bytes);

    let mut cur = SliceCursor::with_offset(bytes, 12);
    let mut warnings = Vec::new();
    if declared_riff.saturating_add(8) > bytes.len() {
        warnings.push(SniffWarning::TruncatedHeader);
    }

    let mut fmt = ImageContainerFormat::WebPVp8;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut has_alpha = false;
    let mut is_animated = false;
    let mut frame_count = 0u32;
    let mut loop_count: Option<u16> = None;
    let mut color_space = ColorSpaceHint::Srgb;
    let mut parsed_dims = false;
    let mut chunks_seen = 0u32;

    while cur.pos + 8 <= scan_end && chunks_seen < 4096 {
        chunks_seen += 1;
        let Some(fourcc) = cur.read_bytes(4) else {
            break;
        };
        let Some(chunk_len) = cur.read_u32_le() else {
            break;
        };
        let payload_len = chunk_len as usize;
        let avail = bytes.len().saturating_sub(cur.pos);
        if payload_len > avail {
            warnings.push(SniffWarning::TruncatedHeader);
        }
        let payload = &bytes[cur.pos..cur.pos + payload_len.min(avail)];

        match fourcc {
            b"VP8 " if !parsed_dims => {
                if payload.len() < 10 {
                    return Err(HeaderSniffError::CorruptHeader("short WebP VP8 chunk".into()));
                }
                let frame_tag =
                    u32::from(payload[0]) | (u32::from(payload[1]) << 8) | (u32::from(payload[2]) << 16);
                let is_keyframe = (frame_tag & 1) == 0;
                if !is_keyframe || payload[3] != 0x9D || payload[4] != 0x01 || payload[5] != 0x2A {
                    return Err(HeaderSniffError::CorruptHeader(
                        "invalid VP8 keyframe start code".into(),
                    ));
                }
                let raw_w = u16::from_le_bytes([payload[6], payload[7]]);
                let raw_h = u16::from_le_bytes([payload[8], payload[9]]);
                width = u32::from(raw_w & 0x3FFF);
                height = u32::from(raw_h & 0x3FFF);
                fmt = ImageContainerFormat::WebPVp8;
                parsed_dims = true;
            }
            b"VP8L" if !parsed_dims => {
                if payload.len() < 5 || payload[0] != 0x2F {
                    return Err(HeaderSniffError::CorruptHeader(
                        "invalid WebP VP8L header".into(),
                    ));
                }
                let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
                width = (bits & 0x3FFF) + 1;
                height = ((bits >> 14) & 0x3FFF) + 1;
                has_alpha = ((bits >> 28) & 1) != 0;
                fmt = ImageContainerFormat::WebPVp8L;
                parsed_dims = true;
            }
            b"VP8X" if !parsed_dims => {
                if payload.len() < 10 {
                    return Err(HeaderSniffError::CorruptHeader(
                        "truncated WebP VP8X header".into(),
                    ));
                }
                let flags = payload[0];
                is_animated = (flags & 0x02) != 0;
                has_alpha = (flags & 0x10) != 0;
                if (flags & 0x20) != 0 {
                    color_space = ColorSpaceHint::Unknown;
                }
                width = (u32::from(payload[4])
                    | (u32::from(payload[5]) << 8)
                    | (u32::from(payload[6]) << 16))
                    + 1;
                height = (u32::from(payload[7])
                    | (u32::from(payload[8]) << 8)
                    | (u32::from(payload[9]) << 16))
                    + 1;
                fmt = ImageContainerFormat::WebPVp8X;
                parsed_dims = true;
            }
            b"ALPH" => {
                has_alpha = true;
            }
            b"ICCP" => {
                color_space = detect_icc_color_space(payload);
            }
            b"ANIM" if payload.len() >= 6 => {
                loop_count = Some(u16::from_le_bytes([payload[4], payload[5]]));
            }
            b"ANMF" => {
                frame_count = frame_count.saturating_add(1);
                if frame_count >= options.max_frames_to_scan {
                    break;
                }
            }
            _ => {}
        }

        let padded = payload_len.saturating_add(payload_len & 1);
        if !cur.skip(padded) {
            break;
        }
        // For static VP8/VP8L we don't need to walk further once parsed unless VP8X animated.
        if parsed_dims && !is_animated && fmt != ImageContainerFormat::WebPVp8X {
            break;
        }
    }

    if !parsed_dims || width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "WebP missing valid VP8/VP8L/VP8X dimensions".into(),
        ));
    }

    let mut hdr = SniffedImageHeader::base(fmt, width, height, bytes.len());
    hdr.bit_depth = 8;
    hdr.channels = if has_alpha { 4 } else { 3 };
    hdr.has_alpha = has_alpha;
    hdr.is_animated = is_animated && frame_count != 1;
    hdr.frame_count_hint = if is_animated {
        Some(frame_count.max(1))
    } else {
        Some(1)
    };
    hdr.loop_count_hint = loop_count;
    hdr.color_space_hint = color_space;
    hdr.bytes_inspected = cur.pos;
    for w in warnings {
        hdr.push_warning(w);
    }
    Ok(hdr)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1E. BMP Zero-Allocation Header Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_bmp_header(bytes: &[u8]) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 26 {
        return Err(HeaderSniffError::TooShort);
    }
    if &bytes[0..2] != b"BM" {
        return Err(HeaderSniffError::UnrecognizedMagic);
    }

    let declared_file_size = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]) as usize;
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    if !matches!(dib_size, 12 | 16 | 40 | 52 | 56 | 64 | 108 | 124) {
        return Err(HeaderSniffError::UnsupportedVariant(format!(
            "unrecognized BMP DIB header size {dib_size}"
        )));
    }

    let (width, height, bpp, has_alpha) = if dib_size == 12 {
        let w = u32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
        let h_raw = i16::from_le_bytes([bytes[20], bytes[21]]);
        let h = h_raw.unsigned_abs() as u32;
        let bpp = u16::from_le_bytes([bytes[24], bytes[25]]);
        (w, h, bpp, false)
    } else {
        if bytes.len() < 34 {
            return Err(HeaderSniffError::TooShort);
        }
        let w_raw = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        let h_raw = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
        if w_raw <= 0 || h_raw == 0 {
            return Err(HeaderSniffError::CorruptHeader(
                "invalid signed BMP dimensions".into(),
            ));
        }
        let w = w_raw as u32;
        let h = h_raw.unsigned_abs();
        let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
        let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
        let alpha = bpp == 32 || dib_size >= 56 || compression == 3;
        (w, h, bpp, alpha)
    };

    if width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero BMP dimensions".into(),
        ));
    }

    let mut hdr = SniffedImageHeader::base(ImageContainerFormat::Bmp, width, height, bytes.len());
    hdr.bit_depth = bpp.clamp(1, 32) as u8;
    hdr.channels = match bpp {
        1 | 2 | 4 | 8 => 1,
        16 | 24 => 3,
        _ => 4,
    };
    hdr.has_alpha = has_alpha;
    hdr.color_space_hint = ColorSpaceHint::Srgb;
    hdr.bytes_inspected = (14 + dib_size as usize).min(bytes.len());
    if declared_file_size > bytes.len() {
        hdr.push_warning(SniffWarning::TruncatedHeader);
    }
    Ok(hdr)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1F. ICO / CUR Zero-Allocation Directory Inspector & Sharpest Entry Selector
// ─────────────────────────────────────────────────────────────────────────────

/// Parses an ICO or CUR directory and selects the sharpest icon entry matching
/// `target_display_size` (preferring an exact match or the sharpest entry `<= target`,
/// falling back to the smallest entry `> target` if none fit inside target).
pub fn select_best_ico_entry(
    bytes: &[u8],
    target_display_size: u32,
) -> Result<IcoSelectionResult, HeaderSniffError> {
    if !is_ico_or_cur_magic(bytes) {
        return Err(HeaderSniffError::UnrecognizedMagic);
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if count == 0 {
        return Err(HeaderSniffError::CorruptHeader("ICO has zero entries".into()));
    }
    let capped_count = count.min(256);
    let mut entries = Vec::with_capacity(capped_count);

    for i in 0..capped_count {
        let base = 6 + i * 16;
        let Some(raw) = bytes.get(base..base + 16) else {
            break;
        };
        let mut w = if raw[0] == 0 { 256 } else { u32::from(raw[0]) };
        let mut h = if raw[1] == 0 { 256 } else { u32::from(raw[1]) };
        let color_count = raw[2];
        let planes = u16::from_le_bytes([raw[4], raw[5]]);
        let mut bit_count = u16::from_le_bytes([raw[6], raw[7]]);
        let bytes_in_res = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let image_offset = u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]);

        let off = image_offset as usize;
        let size = bytes_in_res as usize;
        let payload_valid = size > 0 && off < bytes.len() && off.saturating_add(size) <= bytes.len();
        let slice = if off < bytes.len() {
            &bytes[off..off.saturating_add(size).min(bytes.len())]
        } else {
            &[]
        };

        let is_png_payload = slice.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        if is_png_payload && slice.len() >= 26 {
            let pw = u32::from_be_bytes([slice[16], slice[17], slice[18], slice[19]]);
            let ph = u32::from_be_bytes([slice[20], slice[21], slice[22], slice[23]]);
            if pw > 0 && ph > 0 {
                w = pw;
                h = ph;
            }
            if bit_count == 0 {
                bit_count = u16::from(slice[24]) * 4;
            }
        } else if slice.len() >= 16 {
            let dib_sz = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
            if dib_sz >= 40 {
                let dw = i32::from_le_bytes([slice[4], slice[5], slice[6], slice[7]]);
                let dh = i32::from_le_bytes([slice[8], slice[9], slice[10], slice[11]]);
                if dw > 0 && dh != 0 {
                    w = dw as u32;
                    // ICO DIB height includes both XOR color map and 1-bit AND mask.
                    h = (dh.unsigned_abs() / 2).max(1);
                }
                let dbpp = u16::from_le_bytes([slice[14], slice[15]]);
                if dbpp > bit_count {
                    bit_count = dbpp;
                }
            }
        }

        entries.push(IcoDirectoryEntry {
            index: i,
            width: w,
            height: h,
            color_count,
            planes,
            bit_count,
            bytes_in_res,
            image_offset,
            is_png_payload,
            payload_valid,
        });
    }

    if entries.is_empty() {
        return Err(HeaderSniffError::CorruptHeader(
            "ICO directory truncated before first entry".into(),
        ));
    }

    if entries.len() == 1 {
        let entry = entries[0];
        return Ok(IcoSelectionResult {
            chosen_index: 0,
            entry,
            all_entries_count: 1,
            reason: IcoSelectionReason::SingleEntry,
        });
    }

    let target = target_display_size.max(1);
    let valid_pool: Vec<&IcoDirectoryEntry> = if entries.iter().any(|e| e.payload_valid) {
        entries.iter().filter(|e| e.payload_valid).collect()
    } else {
        entries.iter().collect()
    };

    // 1. Exact match on longest side, preferring higher bpp and PNG over BMP.
    if let Some(exact) = valid_pool
        .iter()
        .filter(|e| e.max_side() == target)
        .max_by_key(|e| (e.bit_count, e.is_png_payload, e.pixel_area()))
    {
        return Ok(IcoSelectionResult {
            chosen_index: exact.index,
            entry: **exact,
            all_entries_count: entries.len(),
            reason: IcoSelectionReason::ExactMatch,
        });
    }

    // 2. Sharpest entry that does NOT exceed target_display_size.
    if let Some(within) = valid_pool
        .iter()
        .filter(|e| e.max_side() <= target)
        .max_by_key(|e| (e.max_side(), e.bit_count, e.is_png_payload))
    {
        return Ok(IcoSelectionResult {
            chosen_index: within.index,
            entry: **within,
            all_entries_count: entries.len(),
            reason: IcoSelectionReason::SharpestWithinTarget,
        });
    }

    // 3. Otherwise pick the smallest entry larger than target to minimize decode cost.
    if let Some(smallest_above) = valid_pool
        .iter()
        .filter(|e| e.max_side() > target)
        .min_by_key(|e| (e.max_side(), std::cmp::Reverse(e.bit_count)))
    {
        return Ok(IcoSelectionResult {
            chosen_index: smallest_above.index,
            entry: **smallest_above,
            all_entries_count: entries.len(),
            reason: IcoSelectionReason::SmallestLargerThanTarget,
        });
    }

    let fallback = valid_pool
        .iter()
        .max_by_key(|e| (e.pixel_area(), e.bit_count))
        .expect("valid_pool is non-empty");
    Ok(IcoSelectionResult {
        chosen_index: fallback.index,
        entry: **fallback,
        all_entries_count: entries.len(),
        reason: IcoSelectionReason::LargestAvailable,
    })
}

fn sniff_ico_cur_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    let fmt = if bytes[2] == 2 {
        ImageContainerFormat::Cur
    } else {
        ImageContainerFormat::Ico
    };
    let sel = select_best_ico_entry(bytes, options.target_icon_size)?;
    let entry = sel.entry;
    let mut hdr = SniffedImageHeader::base(fmt, entry.width, entry.height, bytes.len());
    hdr.bit_depth = entry.bit_count.clamp(1, 32) as u8;
    hdr.channels = 4;
    hdr.has_alpha = true;
    hdr.color_space_hint = ColorSpaceHint::Srgb;
    hdr.bytes_inspected = (6 + sel.all_entries_count * 16).min(bytes.len());
    if !entry.payload_valid {
        hdr.push_warning(SniffWarning::OutOfBoundsIcoEntry);
    }
    hdr.ico_selected = Some(sel);
    Ok(hdr)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1G. AVIF / HEIF ISO-BMFF Box Walker (zero-alloc, skips `mdat`)
// ─────────────────────────────────────────────────────────────────────────────

fn parse_isobmff_box_header(
    bytes: &[u8],
    offset: usize,
    container_end: usize,
) -> Option<IsoBmffBoxHeader> {
    if offset.saturating_add(8) > container_end {
        return None;
    }
    let size32 = u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ]);
    let box_type = [
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ];
    let (header_size, total_size) = if size32 == 1 {
        if offset.saturating_add(16) > container_end {
            return None;
        }
        let size64 = u64::from_be_bytes([
            bytes[offset + 8],
            bytes[offset + 9],
            bytes[offset + 10],
            bytes[offset + 11],
            bytes[offset + 12],
            bytes[offset + 13],
            bytes[offset + 14],
            bytes[offset + 15],
        ]);
        (16usize, size64)
    } else if size32 == 0 {
        (8usize, (container_end - offset) as u64)
    } else {
        (8usize, u64::from(size32))
    };

    if total_size < header_size as u64 {
        return None;
    }
    let payload_offset = offset + header_size;
    let clamped_end = offset
        .saturating_add(total_size.min(usize::MAX as u64) as usize)
        .min(container_end);
    let payload_len = clamped_end.saturating_sub(payload_offset);
    Some(IsoBmffBoxHeader {
        box_type,
        header_size,
        total_size,
        payload_offset,
        payload_len,
    })
}

#[derive(Default)]
struct IsoBmffMetaState {
    primary_item_id: Option<u32>,
    ispe_list: Vec<(usize, u32, u32)>,
    primary_prop_indices: Vec<usize>,
    bit_depth: Option<u8>,
    channels: Option<u8>,
    has_alpha: bool,
    is_animated_track: bool,
    track_width: Option<u32>,
    track_height: Option<u32>,
    track_sample_count: Option<u32>,
    color_space: ColorSpaceHint,
    bytes_inspected: usize,
    truncated_box: bool,
}

fn sniff_avif_heif_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return Err(HeaderSniffError::UnrecognizedMagic);
    }

    let Some(ftyp_hdr) = parse_isobmff_box_header(bytes, 0, bytes.len()) else {
        return Err(HeaderSniffError::CorruptHeader("invalid ftyp box".into()));
    };
    let ftyp_payload = &bytes[ftyp_hdr.payload_offset..ftyp_hdr.payload_offset + ftyp_hdr.payload_len];
    if ftyp_payload.len() < 8 {
        return Err(HeaderSniffError::TooShort);
    }

    let major_brand = &ftyp_payload[0..4];
    let compat_bytes = &ftyp_payload[8..];
    let has_brand = |b: &[u8; 4]| -> bool {
        major_brand == b || compat_bytes.as_chunks::<4>().0.iter().any(|c| c == b)
    };

    let is_avif = has_brand(b"avif") || has_brand(b"avis");
    let is_avis = has_brand(b"avis");
    let is_heif = !is_avif
        && (has_brand(b"heic")
            || has_brand(b"heix")
            || has_brand(b"heim")
            || has_brand(b"heis")
            || has_brand(b"hevc")
            || has_brand(b"hevx")
            || has_brand(b"mif1")
            || has_brand(b"msf1"));
    let is_msf1 = has_brand(b"msf1");

    if !is_avif && !is_heif {
        return Err(HeaderSniffError::UnrecognizedMagic);
    }

    let fmt = if is_avif {
        ImageContainerFormat::Avif
    } else {
        ImageContainerFormat::Heif
    };

    let mut state = IsoBmffMetaState::default();
    let scan_end = bytes.len().min(options.max_scan_bytes);
    let mut offset = ftyp_hdr.payload_offset + ftyp_hdr.payload_len;
    let mut boxes_seen = 0u32;

    while offset < scan_end && boxes_seen < 2048 {
        boxes_seen += 1;
        let Some(box_hdr) = parse_isobmff_box_header(bytes, offset, bytes.len()) else {
            state.truncated_box = true;
            break;
        };
        let end = box_hdr.payload_offset + box_hdr.payload_len;
        state.bytes_inspected = state.bytes_inspected.max(end.min(scan_end));

        match &box_hdr.box_type {
            // Skip media data immediately without inspecting payload bytes.
            b"mdat" => {}
            b"meta" => {
                // `meta` is a FullBox (4-byte version/flags before child boxes).
                if box_hdr.payload_len >= 4 {
                    walk_isobmff_children(
                        bytes,
                        box_hdr.payload_offset + 4,
                        end,
                        1,
                        options.max_isobmff_depth,
                        &mut state,
                    );
                }
            }
            b"moov" => {
                walk_isobmff_children(
                    bytes,
                    box_hdr.payload_offset,
                    end,
                    1,
                    options.max_isobmff_depth,
                    &mut state,
                );
            }
            _ => {}
        }

        if end <= offset {
            break;
        }
        offset = end;
    }

    // Resolve primary item's `ispe` dimensions via `ipma`, else pick largest `ispe`, else track.
    let mut chosen_dims: Option<(u32, u32)> = None;
    for prop_idx in &state.primary_prop_indices {
        if let Some((_, w, h)) = state.ispe_list.iter().find(|(idx, _, _)| idx == prop_idx) {
            chosen_dims = Some((*w, *h));
            break;
        }
    }
    if chosen_dims.is_none() {
        chosen_dims = state
            .ispe_list
            .iter()
            .max_by_key(|(_, w, h)| (*w as u64) * (*h as u64))
            .map(|(_, w, h)| (*w, *h));
    }
    if chosen_dims.is_none()
        && let (Some(tw), Some(th)) = (state.track_width, state.track_height)
    {
        chosen_dims = Some((tw, th));
    }

    let (width, height) = chosen_dims.ok_or_else(|| {
        HeaderSniffError::CorruptHeader("AVIF/HEIF missing ispe/tkhd dimensions".into())
    })?;
    if width == 0 || height == 0 {
        return Err(HeaderSniffError::CorruptHeader(
            "zero AVIF/HEIF dimensions".into(),
        ));
    }

    let mut hdr = SniffedImageHeader::base(fmt, width, height, bytes.len());
    hdr.bit_depth = state.bit_depth.unwrap_or(8);
    hdr.channels = state.channels.unwrap_or(if state.has_alpha { 4 } else { 3 });
    hdr.has_alpha = state.has_alpha;
    hdr.is_animated = (is_avis || is_msf1 || state.is_animated_track)
        && state.track_sample_count.unwrap_or(2) > 1;
    hdr.frame_count_hint = state.track_sample_count;
    hdr.color_space_hint = state.color_space;
    hdr.bytes_inspected = state.bytes_inspected;
    if state.truncated_box {
        hdr.push_warning(SniffWarning::TruncatedHeader);
    }
    Ok(hdr)
}

fn walk_isobmff_children(
    bytes: &[u8],
    start: usize,
    container_end: usize,
    depth: u8,
    max_depth: u8,
    state: &mut IsoBmffMetaState,
) {
    if depth > max_depth || start >= container_end {
        return;
    }
    let mut offset = start;
    let mut count = 0u32;
    while offset < container_end && count < 1024 {
        count += 1;
        let Some(box_hdr) = parse_isobmff_box_header(bytes, offset, container_end) else {
            state.truncated_box = true;
            break;
        };
        let end = box_hdr.payload_offset + box_hdr.payload_len;
        let payload = &bytes[box_hdr.payload_offset..end];

        match &box_hdr.box_type {
            b"pitm" => {
                if payload.len() >= 6 {
                    let version = payload[0];
                    state.primary_item_id = if version == 0 {
                        Some(u32::from(u16::from_be_bytes([payload[4], payload[5]])))
                    } else if payload.len() >= 8 {
                        Some(u32::from_be_bytes([
                            payload[4], payload[5], payload[6], payload[7],
                        ]))
                    } else {
                        state.primary_item_id
                    };
                }
            }
            b"iprp" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                walk_isobmff_children(
                    bytes,
                    box_hdr.payload_offset,
                    end,
                    depth + 1,
                    max_depth,
                    state,
                );
            }
            b"ipco" => {
                parse_ipco_properties(bytes, box_hdr.payload_offset, end, state);
            }
            b"ipma" => {
                parse_ipma_associations(payload, state);
            }
            b"iinf" => {
                // Check for auxiliary alpha item info entries without allocating.
                if contains_ascii_ci(payload, b"alpha") || contains_ascii_ci(payload, b"auxl") {
                    state.has_alpha = true;
                }
            }
            b"tkhd" => {
                parse_tkhd_dimensions(payload, state);
            }
            b"stsz" if payload.len() >= 12 => {
                let sample_count =
                    u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
                state.track_sample_count = Some(sample_count);
                if sample_count > 1 {
                    state.is_animated_track = true;
                }
            }
            _ => {}
        }

        if end <= offset {
            break;
        }
        offset = end;
    }
}

fn parse_ipco_properties(
    bytes: &[u8],
    start: usize,
    container_end: usize,
    state: &mut IsoBmffMetaState,
) {
    let mut offset = start;
    let mut prop_index_1based = 0usize;
    while offset < container_end && prop_index_1based < 512 {
        let Some(box_hdr) = parse_isobmff_box_header(bytes, offset, container_end) else {
            break;
        };
        prop_index_1based += 1;
        let end = box_hdr.payload_offset + box_hdr.payload_len;
        let payload = &bytes[box_hdr.payload_offset..end];

        match &box_hdr.box_type {
            b"ispe" if payload.len() >= 12 => {
                let w = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                let h = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
                state.ispe_list.push((prop_index_1based, w, h));
            }
            b"pixi" if payload.len() >= 6 => {
                let num_ch = payload[4];
                if num_ch > 0 {
                    state.channels = Some(num_ch);
                    state.bit_depth = Some(payload[5]);
                }
            }
            b"auxC" => {
                if contains_ascii_ci(payload, b"alpha") {
                    state.has_alpha = true;
                }
            }
            b"colr" if payload.len() >= 4 => {
                if &payload[0..4] == b"nclx" && payload.len() >= 10 {
                    let primaries = u16::from_be_bytes([payload[4], payload[5]]);
                    state.color_space = match primaries {
                        1 => ColorSpaceHint::Srgb,
                        12 => ColorSpaceHint::DisplayP3,
                        _ => ColorSpaceHint::Unknown,
                    };
                } else {
                    let cs = detect_icc_color_space(payload);
                    if cs != ColorSpaceHint::Unknown {
                        state.color_space = cs;
                    }
                }
            }
            _ => {}
        }

        if end <= offset {
            break;
        }
        offset = end;
    }
}

fn parse_ipma_associations(payload: &[u8], state: &mut IsoBmffMetaState) {
    if payload.len() < 8 {
        return;
    }
    let version = payload[0];
    let flags = u32::from_be_bytes([0, payload[1], payload[2], payload[3]]);
    let entry_count = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let mut cur = SliceCursor::with_offset(payload, 8);

    for _ in 0..entry_count.min(256) {
        let item_id = if version < 1 {
            let Some(v) = cur.read_u16_be() else {
                break;
            };
            u32::from(v)
        } else {
            let Some(v) = cur.read_u32_be() else {
                break;
            };
            v
        };
        let Some(assoc_count) = cur.read_u8() else {
            break;
        };
        let matches_primary = state.primary_item_id.is_none_or(|pid| pid == item_id);
        for _ in 0..assoc_count {
            let prop_idx = if (flags & 1) != 0 {
                let Some(v) = cur.read_u16_be() else {
                    return;
                };
                usize::from(v & 0x7FFF)
            } else {
                let Some(v) = cur.read_u8() else {
                    return;
                };
                usize::from(v & 0x7F)
            };
            if matches_primary && prop_idx > 0 {
                state.primary_prop_indices.push(prop_idx);
            }
        }
    }
}

fn parse_tkhd_dimensions(payload: &[u8], state: &mut IsoBmffMetaState) {
    if payload.is_empty() {
        return;
    }
    let version = payload[0];
    let width_off = if version == 1 { 88 } else { 76 };
    if payload.len() >= width_off + 8 {
        let w = u32::from_be_bytes([
            payload[width_off],
            payload[width_off + 1],
            payload[width_off + 2],
            payload[width_off + 3],
        ]) >> 16;
        let h = u32::from_be_bytes([
            payload[width_off + 4],
            payload[width_off + 5],
            payload[width_off + 6],
            payload[width_off + 7],
        ]) >> 16;
        if w > 0 && h > 0 {
            state.track_width = Some(w);
            state.track_height = Some(h);
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 1H. JPEG XL (JXL) Zero-Allocation Header Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn read_jxl_u32_selector(
    br: &mut LsbBitReader<'_>,
    c0: u32,
    b0: u8,
    b1: u8,
    b2: u8,
    b3: u8,
) -> Option<u32> {
    let sel = br.read_bits(2)?;
    match sel {
        0 => Some(c0),
        1 => Some(br.read_bits(b0)? + 1),
        2 => Some(br.read_bits(b1)? + 1),
        _ => Some(br.read_bits(b2)?.saturating_add(br.read_bits(b3)? << b2) + 1),
    }
}

fn sniff_jxl_codestream_size(codestream: &[u8]) -> Option<(u32, u32)> {
    if !codestream.starts_with(&[0xFF, 0x0A]) || codestream.len() < 4 {
        return None;
    }
    let mut br = LsbBitReader::new(&codestream[2..]);
    let div8 = br.read_bool()?;
    let height = if div8 {
        (br.read_bits(5)? + 1) * 8
    } else {
        read_jxl_u32_selector(&mut br, 0, 9, 13, 18, 12)?
    };
    let ratio = br.read_bits(3)?;
    let width = match ratio {
        0 => {
            if div8 {
                (br.read_bits(5)? + 1) * 8
            } else {
                read_jxl_u32_selector(&mut br, 0, 9, 13, 18, 12)?
            }
        }
        1 => height,
        2 => (height.saturating_mul(12)) / 10,
        3 => (height.saturating_mul(4)) / 3,
        4 => (height.saturating_mul(3)) / 2,
        5 => (height.saturating_mul(16)) / 9,
        6 => (height.saturating_mul(5)) / 4,
        _ => height.saturating_mul(2),
    };
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

fn sniff_jxl_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    let dims = if is_jxl_codestream_magic(bytes) {
        sniff_jxl_codestream_size(bytes)
    } else if is_jxl_isobmff_magic(bytes) {
        let scan_end = bytes.len().min(options.max_scan_bytes);
        let mut offset = 0usize;
        let mut found = None;
        while offset < scan_end {
            let Some(hdr) = parse_isobmff_box_header(bytes, offset, bytes.len()) else {
                break;
            };
            let end = hdr.payload_offset + hdr.payload_len;
            if &hdr.box_type == b"jxlc" {
                found = sniff_jxl_codestream_size(&bytes[hdr.payload_offset..end]);
                break;
            } else if &hdr.box_type == b"jxlp" && hdr.payload_len > 4 {
                found = sniff_jxl_codestream_size(&bytes[hdr.payload_offset + 4..end]);
                if found.is_some() {
                    break;
                }
            }
            if end <= offset {
                break;
            }
            offset = end;
        }
        found
    } else {
        return Err(HeaderSniffError::UnrecognizedMagic);
    };

    let (w, h) = dims.ok_or_else(|| {
        HeaderSniffError::CorruptHeader("unable to extract JPEG XL codestream dimensions".into())
    })?;
    let mut hdr = SniffedImageHeader::base(ImageContainerFormat::Jxl, w, h, bytes.len());
    hdr.bit_depth = 8;
    hdr.channels = 4;
    hdr.has_alpha = true;
    hdr.color_space_hint = ColorSpaceHint::Srgb;
    hdr.bytes_inspected = bytes.len().min(512);
    Ok(hdr)
}

// ─────────────────────────────────────────────────────────────────────────────
// 1I. SVG Lightweight Root Attribute Sniffer
// ─────────────────────────────────────────────────────────────────────────────

fn sniff_svg_header(
    bytes: &[u8],
    options: &SniffOptions,
) -> Result<SniffedImageHeader, HeaderSniffError> {
    let limit = bytes.len().min(options.max_scan_bytes).min(32 * 1024);
    let prefix = &bytes[..limit];
    let text = match std::str::from_utf8(prefix) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&prefix[..e.valid_up_to()]).unwrap_or(""),
    };
    let lower = text.to_ascii_lowercase();
    let svg_pos = lower
        .find("<svg")
        .ok_or_else(|| HeaderSniffError::CorruptHeader("missing <svg> opening tag".into()))?;
    let tag_tail = &text[svg_pos..];
    let close = tag_tail.find('>').unwrap_or(tag_tail.len());
    let root_tag = &tag_tail[..close];

    let attr_w = extract_xml_attr(root_tag, "width").and_then(parse_svg_length_px);
    let attr_h = extract_xml_attr(root_tag, "height").and_then(parse_svg_length_px);
    let vb = extract_xml_attr(root_tag, "viewBox").and_then(parse_svg_viewbox_wh);

    let (w, h) = match (attr_w, attr_h, vb) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) if vw > 0.0 && vh > 0.0 => (w, w * (vh / vw)),
        (None, Some(h), Some((vw, vh))) if vw > 0.0 && vh > 0.0 => (h * (vw / vh), h),
        (Some(w), None, _) => (w, 150.0),
        (None, Some(h), _) => (300.0, h),
        (None, None, Some((vw, vh))) => (vw, vh),
        (None, None, None) => (300.0, 150.0),
    };

    let width = (w.round().clamp(1.0, 16_384.0)) as u32;
    let height = (h.round().clamp(1.0, 16_384.0)) as u32;
    let is_anim = lower.contains("<animate") || lower.contains("@keyframes");

    let mut hdr = SniffedImageHeader::base(ImageContainerFormat::Svg, width, height, bytes.len());
    hdr.bit_depth = 8;
    hdr.channels = 4;
    hdr.has_alpha = true;
    hdr.is_animated = is_anim;
    hdr.color_space_hint = ColorSpaceHint::Srgb;
    hdr.bytes_inspected = svg_pos + close;
    Ok(hdr)
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0usize;
    while i + name_bytes.len() < bytes.len() {
        let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if prev_ok && bytes[i..i + name_bytes.len()].eq_ignore_ascii_case(name_bytes) {
            let mut j = i + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(rel_end) = bytes[val_start..].iter().position(|&b| b == quote) {
                        return Some(&tag[val_start..val_start + rel_end]);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_svg_length_px(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('%') {
        return None;
    }
    let (num_str, factor) = if let Some(s) = trimmed.strip_suffix("px") {
        (s, 1.0f32)
    } else if let Some(s) = trimmed.strip_suffix("pt") {
        (s, 96.0 / 72.0)
    } else if let Some(s) = trimmed.strip_suffix("pc") {
        (s, 16.0)
    } else if let Some(s) = trimmed.strip_suffix("in") {
        (s, 96.0)
    } else if let Some(s) = trimmed.strip_suffix("cm") {
        (s, 96.0 / 2.54)
    } else if let Some(s) = trimmed.strip_suffix("mm") {
        (s, 96.0 / 25.4)
    } else if let Some(s) = trimmed.strip_suffix("rem").or_else(|| trimmed.strip_suffix("em")) {
        (s, 16.0)
    } else {
        (trimmed, 1.0)
    };
    let val = num_str.trim().parse::<f32>().ok()?;
    if val.is_finite() && val > 0.0 {
        Some(val * factor)
    } else {
        None
    }
}

fn parse_svg_viewbox_wh(raw: &str) -> Option<(f32, f32)> {
    let nums: Vec<f32> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() >= 4 && nums[2].is_finite() && nums[3].is_finite() && nums[2] > 0.0 && nums[3] > 0.0
    {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 2. Corrupt-Header & Truncated Container Recovery
// ─────────────────────────────────────────────────────────────────────────────

/// Action taken while attempting to salvage damaged or truncated image bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CorruptRecoveryAction {
    NoRepairNeeded,
    AppendedJpegEoi,
    TrimmedTruncatedPngChunkAndAppendedIend,
    AppendedGifTrailer,
    ClampedWebpRiffSize,
    ClampedBmpFileSizeHeader,
    SynthesizedFallbackPlaceholder,
}

/// Result of [`recover_corrupt_image_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorruptRecoveryReport {
    pub format: ImageContainerFormat,
    pub actions: Vec<CorruptRecoveryAction>,
    pub original_len: usize,
    pub repaired_len: usize,
    pub recovered_bytes: Vec<u8>,
    pub salvageable: bool,
}

/// Attempts non-destructive structural repair on truncated or slightly corrupted image
/// containers so progressive/partial payloads decode cleanly instead of crashing or failing.
pub fn recover_corrupt_image_bytes(bytes: &[u8]) -> CorruptRecoveryReport {
    let mut out = bytes.to_vec();
    let mut actions = Vec::new();
    let original_len = bytes.len();

    if bytes.is_empty() {
        return CorruptRecoveryReport {
            format: ImageContainerFormat::Unknown,
            actions,
            original_len,
            repaired_len: 0,
            recovered_bytes: out,
            salvageable: false,
        };
    }

    let format = sniff_image_header(bytes)
        .map(|h| h.format)
        .unwrap_or(ImageContainerFormat::Unknown);

    match format {
        ImageContainerFormat::Jpeg => {
            if out.len() >= 4 && (out[out.len() - 2] != 0xFF || out[out.len() - 1] != 0xD9) {
                if out.last() == Some(&0xFF) {
                    out.push(0xD9);
                } else {
                    out.extend_from_slice(&[0xFF, 0xD9]);
                }
                actions.push(CorruptRecoveryAction::AppendedJpegEoi);
            }
        }
        ImageContainerFormat::Png | ImageContainerFormat::Apng => {
            if out.len() >= 33 {
                // Walk chunks and locate any dangling truncated trailing chunk.
                let mut pos = 8usize;
                let mut valid_end = 8usize;
                let mut saw_ihdr = false;
                let mut saw_iend = false;
                while pos + 8 <= out.len() {
                    let len = u32::from_be_bytes([out[pos], out[pos + 1], out[pos + 2], out[pos + 3]])
                        as usize;
                    let kind = [out[pos + 4], out[pos + 5], out[pos + 6], out[pos + 7]];
                    if &kind == b"IHDR" {
                        saw_ihdr = true;
                    }
                    let chunk_total = 12usize.saturating_add(len);
                    if pos.saturating_add(chunk_total) > out.len() {
                        // Keep truncated IDAT bytes if IHDR was seen, else truncate before bad chunk.
                        if &kind == b"IDAT" && saw_ihdr {
                            valid_end = out.len();
                        }
                        break;
                    }
                    pos += chunk_total;
                    valid_end = pos;
                    if &kind == b"IEND" {
                        saw_iend = true;
                        break;
                    }
                }
                if saw_ihdr && !saw_iend {
                    if valid_end < out.len() {
                        out.truncate(valid_end);
                    }
                    // Append canonical IEND chunk with its fixed CRC32 (AE 42 60 82).
                    out.extend_from_slice(&[
                        0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
                    ]);
                    actions.push(CorruptRecoveryAction::TrimmedTruncatedPngChunkAndAppendedIend);
                }
            }
        }
        ImageContainerFormat::Gif87a | ImageContainerFormat::Gif89a => {
            if out.len() >= 14 && out.last() != Some(&0x3B) {
                // Ensure sub-block zero terminator + GIF trailer `;`.
                out.push(0x00);
                out.push(0x3B);
                actions.push(CorruptRecoveryAction::AppendedGifTrailer);
            }
        }
        ImageContainerFormat::WebPVp8
        | ImageContainerFormat::WebPVp8L
        | ImageContainerFormat::WebPVp8X => {
            if out.len() >= 20 {
                let actual_riff_payload = out.len().saturating_sub(8);
                let declared =
                    u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize;
                if declared != actual_riff_payload {
                    let clamped = actual_riff_payload.min(u32::MAX as usize) as u32;
                    out[4..8].copy_from_slice(&clamped.to_le_bytes());
                    actions.push(CorruptRecoveryAction::ClampedWebpRiffSize);
                }
            }
        }
        ImageContainerFormat::Bmp if out.len() >= 26 => {
            let declared = u32::from_le_bytes([out[2], out[3], out[4], out[5]]) as usize;
            if declared > out.len() {
                let clamped = out.len().min(u32::MAX as usize) as u32;
                out[2..6].copy_from_slice(&clamped.to_le_bytes());
                actions.push(CorruptRecoveryAction::ClampedBmpFileSizeHeader);
            }
        }
        _ => {}
    }

    if actions.is_empty() {
        actions.push(CorruptRecoveryAction::NoRepairNeeded);
    }

    let repaired_len = out.len();
    let salvageable = format != ImageContainerFormat::Unknown && repaired_len >= 12;
    CorruptRecoveryReport {
        format,
        actions,
        original_len,
        repaired_len,
        recovered_bytes: out,
        salvageable,
    }
}

/// Builds a graceful, low-memory fallback [`DecodedImage`] from a swatch when an image
/// payload is irreversibly corrupted, preserving layout aspect ratio and visual smoothness.
pub fn build_corrupt_fallback_image(
    swatch: &DomPlaceholderSwatch,
    target_w: u32,
    target_h: u32,
) -> DecodedImage {
    let w = target_w.clamp(1, 256);
    let h = target_h.clamp(1, 256);
    let pixels = swatch.to_tiny_rgba_preview(w, h);
    DecodedImage::new(w, h, pixels)
        .with_natural(swatch.intrinsic_width.max(1) as f32, swatch.intrinsic_height.max(1) as f32)
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Mobile RAM Memory Governor, Animated Frame Byte Governor & LRU Registry
// ─────────────────────────────────────────────────────────────────────────────

/// Current decoded-image memory pressure tier across a tab or the browser process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum MemoryPressureLevel {
    #[default]
    Normal,
    Elevated,
    Critical,
    EmergencyEvict,
}

impl MemoryPressureLevel {
    /// Dimension scale multiplier applied to target decode bounds under pressure.
    #[inline]
    pub const fn decode_scale_factor(self) -> f32 {
        match self {
            Self::Normal => 1.0,
            Self::Elevated => 0.85,
            Self::Critical => 0.60,
            Self::EmergencyEvict => 0.40,
        }
    }

    /// Maximum fraction of the single-image animated byte cap permitted at this pressure.
    #[inline]
    pub const fn animation_budget_fraction(self) -> f32 {
        match self {
            Self::Normal => 1.0,
            Self::Elevated => 0.65,
            Self::Critical => 0.35,
            Self::EmergencyEvict => 0.0,
        }
    }
}

/// Visual priority of an image relative to the user's viewport and interaction state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum ImagePriority {
    /// Background prefetch or offscreen low-priority asset (evicted first).
    Background = 0,
    /// Offscreen decoded asset scrolled out of view.
    Offscreen = 1,
    /// Speculative prefetch near the scroll direction.
    Prefetch = 2,
    /// Image within 1-2 viewport heights of the active scroll position.
    NearViewport = 3,
    /// Actively visible inside the current viewport.
    #[default]
    AboveFold = 4,
    /// Largest Contentful Paint / hero banner / active UI icon.
    CriticalHero = 5,
}

impl ImagePriority {
    /// Weight used when scoring eviction candidates (lower = evicted sooner).
    #[inline]
    pub const fn eviction_protection_weight(self) -> u64 {
        match self {
            Self::Background => 0,
            Self::Offscreen => 10_000,
            Self::Prefetch => 25_000,
            Self::NearViewport => 100_000,
            Self::AboveFold => 1_000_000,
            Self::CriticalHero => 10_000_000,
        }
    }

    /// Returns `true` when this priority represents an offscreen or background asset.
    #[inline]
    pub const fn is_offscreen_like(self) -> bool {
        matches!(self, Self::Background | Self::Offscreen | Self::Prefetch)
    }
}

/// Memory budget policy for mobile & desktop image decoding and animation governance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMemoryBudgetConfig {
    /// Process-wide decoded RGBA8 byte cap (default 96 MiB on mobile).
    pub global_budget_bytes: usize,
    /// Per-tab soft byte cap that triggers background trimming (default 32 MiB).
    pub per_tab_soft_cap_bytes: usize,
    /// Per-tab hard byte cap (default 48 MiB).
    pub per_tab_hard_cap_bytes: usize,
    /// Maximum decoded RGBA8 bytes allowed for a single still image (default 16 MiB).
    pub max_single_image_bytes: usize,
    /// Maximum cumulative RGBA8 bytes allowed across all frames of one animation (default 12 MiB).
    pub max_animated_total_bytes: usize,
    /// Maximum number of frames retained per animated image.
    pub max_animated_frames: usize,
    /// Minimum frame delay in milliseconds (clamps 0ms/10ms strobing GIFs to >= 16ms).
    pub min_frame_delay_ms: u32,
    /// Maximum decoded long-side pixel length on normal pressure (default 2048px mobile).
    pub max_decoded_dimension_px: u32,
    /// Hard pre-decode dimension ceiling rejecting absurd headers (default 65536px).
    pub absolute_reject_dimension_px: u32,
    /// Hard pre-decode pixel count ceiling rejecting image bombs (default 100 MP).
    pub absolute_reject_pixel_count: u64,
    /// Global occupancy percentage triggering [`MemoryPressureLevel::Elevated`].
    pub elevated_threshold_pct: u8,
    /// Global occupancy percentage triggering [`MemoryPressureLevel::Critical`].
    pub critical_threshold_pct: u8,
    /// Global occupancy percentage triggering [`MemoryPressureLevel::EmergencyEvict`].
    pub emergency_threshold_pct: u8,
}

impl Default for ImageMemoryBudgetConfig {
    fn default() -> Self {
        Self::mobile_standard()
    }
}

impl ImageMemoryBudgetConfig {
    /// Standard 96 MiB mobile RAM budget protecting 4-6 GB Android devices from OOMs.
    pub const fn mobile_standard() -> Self {
        Self {
            global_budget_bytes: DEFAULT_MOBILE_GLOBAL_BUDGET_BYTES,
            per_tab_soft_cap_bytes: DEFAULT_TAB_SOFT_CAP_BYTES,
            per_tab_hard_cap_bytes: DEFAULT_TAB_HARD_CAP_BYTES,
            max_single_image_bytes: DEFAULT_MAX_SINGLE_IMAGE_BYTES,
            max_animated_total_bytes: DEFAULT_MAX_ANIMATED_TOTAL_BYTES,
            max_animated_frames: 120,
            min_frame_delay_ms: DEFAULT_MIN_ANIM_FRAME_DELAY_MS,
            max_decoded_dimension_px: DEFAULT_MAX_DECODED_DIMENSION_PX,
            absolute_reject_dimension_px: ABSOLUTE_MAX_IMAGE_DIMENSION_PX,
            absolute_reject_pixel_count: ABSOLUTE_MAX_DECODE_PIXELS,
            elevated_threshold_pct: 65,
            critical_threshold_pct: 85,
            emergency_threshold_pct: 95,
        }
    }

    /// Tight 64 MiB budget for low-RAM Go/Android devices.
    pub const fn mobile_low_ram() -> Self {
        Self {
            global_budget_bytes: DEFAULT_LOW_RAM_MOBILE_BUDGET_BYTES,
            per_tab_soft_cap_bytes: 20 * 1024 * 1024,
            per_tab_hard_cap_bytes: 32 * 1024 * 1024,
            max_single_image_bytes: 8 * 1024 * 1024,
            max_animated_total_bytes: 6 * 1024 * 1024,
            max_animated_frames: 60,
            min_frame_delay_ms: 20,
            max_decoded_dimension_px: 1536,
            absolute_reject_dimension_px: 32_768,
            absolute_reject_pixel_count: 64_000_000,
            elevated_threshold_pct: 60,
            critical_threshold_pct: 80,
            emergency_threshold_pct: 92,
        }
    }

    /// Higher-headroom 256 MiB desktop budget.
    pub const fn desktop_standard() -> Self {
        Self {
            global_budget_bytes: DEFAULT_DESKTOP_BUDGET_BYTES,
            per_tab_soft_cap_bytes: 96 * 1024 * 1024,
            per_tab_hard_cap_bytes: 160 * 1024 * 1024,
            max_single_image_bytes: 32 * 1024 * 1024,
            max_animated_total_bytes: 24 * 1024 * 1024,
            max_animated_frames: 240,
            min_frame_delay_ms: 16,
            max_decoded_dimension_px: 4096,
            absolute_reject_dimension_px: ABSOLUTE_MAX_IMAGE_DIMENSION_PX,
            absolute_reject_pixel_count: 150_000_000,
            elevated_threshold_pct: 70,
            critical_threshold_pct: 85,
            emergency_threshold_pct: 95,
        }
    }

    /// Normalizes inconsistent fields so thresholds and caps remain monotonically ordered.
    pub fn normalized(mut self) -> Self {
        self.global_budget_bytes = self.global_budget_bytes.max(1024 * 1024);
        self.per_tab_hard_cap_bytes = self
            .per_tab_hard_cap_bytes
            .clamp(512 * 1024, self.global_budget_bytes);
        self.per_tab_soft_cap_bytes = self
            .per_tab_soft_cap_bytes
            .clamp(256 * 1024, self.per_tab_hard_cap_bytes);
        self.max_single_image_bytes = self
            .max_single_image_bytes
            .clamp(64 * 1024, self.per_tab_hard_cap_bytes);
        self.max_animated_total_bytes = self
            .max_animated_total_bytes
            .clamp(64 * 1024, self.per_tab_hard_cap_bytes);
        self.max_animated_frames = self.max_animated_frames.max(1);
        self.min_frame_delay_ms = self.min_frame_delay_ms.max(8);
        self.max_decoded_dimension_px = self.max_decoded_dimension_px.clamp(64, 16_384);
        self.absolute_reject_dimension_px = self
            .absolute_reject_dimension_px
            .max(self.max_decoded_dimension_px);
        self.absolute_reject_pixel_count = self.absolute_reject_pixel_count.max(65_536);
        self.elevated_threshold_pct = self.elevated_threshold_pct.clamp(20, 90);
        self.critical_threshold_pct = self
            .critical_threshold_pct
            .clamp(self.elevated_threshold_pct + 1, 96);
        self.emergency_threshold_pct = self
            .emergency_threshold_pct
            .clamp(self.critical_threshold_pct + 1, 99);
        self
    }

    /// Computes [`MemoryPressureLevel`] from live global bytes.
    pub fn classify_pressure(&self, live_global_bytes: usize) -> MemoryPressureLevel {
        if self.global_budget_bytes == 0 {
            return MemoryPressureLevel::EmergencyEvict;
        }
        let pct = ((live_global_bytes as u128).saturating_mul(100)
            / (self.global_budget_bytes as u128)) as u64;
        if pct >= u64::from(self.emergency_threshold_pct) {
            MemoryPressureLevel::EmergencyEvict
        } else if pct >= u64::from(self.critical_threshold_pct) {
            MemoryPressureLevel::Critical
        } else if pct >= u64::from(self.elevated_threshold_pct) {
            MemoryPressureLevel::Elevated
        } else {
            MemoryPressureLevel::Normal
        }
    }
}

/// Layout, DPR, viewport, and priority specification for a target image decode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetDisplaySpec {
    pub tab_id: u64,
    pub asset_id: u64,
    pub url_hash: u64,
    pub css_width: f32,
    pub css_height: f32,
    pub device_dpr: f32,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub priority: ImagePriority,
    pub preserve_aspect_ratio: bool,
    pub allow_upscale: bool,
    pub is_animated_requested: bool,
}

impl Default for TargetDisplaySpec {
    fn default() -> Self {
        Self {
            tab_id: 1,
            asset_id: 1,
            url_hash: 0,
            css_width: 360.0,
            css_height: 240.0,
            device_dpr: 2.0,
            viewport_width_px: 1080,
            viewport_height_px: 2400,
            priority: ImagePriority::AboveFold,
            preserve_aspect_ratio: true,
            allow_upscale: false,
            is_animated_requested: true,
        }
    }
}

impl TargetDisplaySpec {
    /// Creates a display target spec for a CSS box size and device pixel ratio.
    pub fn new(tab_id: u64, asset_id: u64, css_width: f32, css_height: f32, device_dpr: f32) -> Self {
        Self {
            tab_id,
            asset_id,
            url_hash: asset_id,
            css_width,
            css_height,
            device_dpr,
            ..Self::default()
        }
    }

    /// Builder helper to set viewport bounds in device pixels.
    #[inline]
    pub const fn with_viewport(mut self, width_px: u32, height_px: u32) -> Self {
        self.viewport_width_px = width_px;
        self.viewport_height_px = height_px;
        self
    }

    /// Builder helper to set image priority.
    #[inline]
    pub const fn with_priority(mut self, priority: ImagePriority) -> Self {
        self.priority = priority;
        self
    }

    /// Builder helper to toggle animated frame decoding.
    #[inline]
    pub const fn with_animation(mut self, enabled: bool) -> Self {
        self.is_animated_requested = enabled;
        self
    }
}

/// Explanation of why animated frame decoding was capped, decimated, or downgraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnimationCapReason {
    WithinBudget,
    NotAnimated,
    AnimationDisabledByCaller,
    FrameByteBudgetStrided,
    PressureReducedFrames,
    EmergencyStaticDowngrade,
}

/// Frame decimation and byte budget policy computed for an animated image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationBudgetDecision {
    pub allow_animation: bool,
    pub max_frames_to_keep: usize,
    pub frame_stride: usize,
    pub effective_min_delay_ms: u32,
    pub max_frame_bytes: usize,
    pub max_total_animation_bytes: usize,
    pub downgrade_to_static: bool,
    pub reason: AnimationCapReason,
}

/// Reason an image header was rejected before pixel buffer allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecodeRejectionReason {
    ZeroDimensions,
    ExceedsAbsoluteDimensionLimit,
    ExceedsAbsolutePixelLimit,
    DecompressionBombSuspect,
    ExceedsGlobalMemoryBudgetAfterEviction,
    ExceedsSingleImageByteCap,
}

impl fmt::Display for DecodeRejectionReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions => f.write_str("image header reports zero width or height"),
            Self::ExceedsAbsoluteDimensionLimit => {
                f.write_str("image dimensions exceed hard safety limit")
            }
            Self::ExceedsAbsolutePixelLimit => {
                f.write_str("image pixel count exceeds hard safety limit")
            }
            Self::DecompressionBombSuspect => {
                f.write_str("image flagged as decompression bomb before decode")
            }
            Self::ExceedsGlobalMemoryBudgetAfterEviction => {
                f.write_str("decoded target exceeds available RAM budget even after eviction")
            }
            Self::ExceedsSingleImageByteCap => {
                f.write_str("target output buffer exceeds single-image byte cap")
            }
        }
    }
}

/// Safe decode plan computed solely from [`SniffedImageHeader`] and [`TargetDisplaySpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct TargetDecodePlan {
    pub format: ImageContainerFormat,
    pub natural_width: u32,
    pub natural_height: u32,
    pub target_width: u32,
    pub target_height: u32,
    pub target_max_side_px: u32,
    pub max_decode_pixels: usize,
    pub box_sample_stride: u32,
    pub estimated_output_bytes: usize,
    pub estimated_raw_decode_bytes: u64,
    pub estimated_memory_saved_bytes: u64,
    pub pressure_level: MemoryPressureLevel,
    pub recommended_kernel: DownscaleKernelKind,
    pub should_reject_before_decode: bool,
    pub rejection_reason: Option<DecodeRejectionReason>,
    pub animation_plan: Option<AnimationBudgetDecision>,
    pub eviction_bytes_needed: usize,
}

impl TargetDecodePlan {
    /// Fraction of raw full-resolution memory saved by decoding/downscaling to target size.
    pub fn memory_savings_ratio(&self) -> f64 {
        if self.estimated_raw_decode_bytes == 0 {
            0.0
        } else {
            self.estimated_memory_saved_bytes as f64 / self.estimated_raw_decode_bytes as f64
        }
    }
}

/// Per-tab decoded image accounting record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TabBudgetState {
    pub tab_id: u64,
    pub live_bytes: usize,
    pub asset_count: usize,
    pub animated_asset_count: usize,
    pub peak_bytes: usize,
    pub evictions_count: u64,
    pub bombs_blocked: u64,
    pub last_active_tick: u64,
}

/// Metadata for one live decoded static or animated asset tracked by [`DecodedAssetRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedAssetRecord {
    pub asset_id: u64,
    pub tab_id: u64,
    pub url_hash: u64,
    pub format: ImageContainerFormat,
    pub width: u32,
    pub height: u32,
    pub byte_size: usize,
    pub is_animated: bool,
    pub frame_count: usize,
    pub priority: ImagePriority,
    pub last_used_tick: u64,
    pub visible_in_viewport: bool,
    pub pinned: bool,
}

/// Summary of a single evicted asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvictedAssetSummary {
    pub asset_id: u64,
    pub tab_id: u64,
    pub byte_size: usize,
    pub priority: ImagePriority,
    pub was_animated: bool,
}

/// Summary of an eviction pass performed by [`DecodedAssetRegistry`] or [`TabImageMemoryGovernor`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvictionBatchReport {
    pub evicted: Vec<EvictedAssetSummary>,
    pub bytes_freed: usize,
    pub remaining_global_bytes: usize,
    pub target_satisfied: bool,
}

/// Multi-tab LRU + viewport-priority asset registry enabling safe background eviction.
#[derive(Debug, Default)]
pub struct DecodedAssetRegistry {
    assets: HashMap<u64, DecodedAssetRecord>,
    total_bytes: usize,
    tick_counter: u64,
}

impl DecodedAssetRegistry {
    /// Creates an empty asset registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total live decoded RGBA8 bytes across all tracked tabs.
    #[inline]
    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Number of tracked decoded assets.
    #[inline]
    pub fn len(&self) -> usize {
        self.assets.len()
    }

    /// Returns `true` when no assets are tracked.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    /// Advances and returns the monotonic access tick.
    #[inline]
    pub fn next_tick(&mut self) -> u64 {
        self.tick_counter = self.tick_counter.wrapping_add(1);
        self.tick_counter
    }

    /// Inserts or replaces an asset record, keeping `total_bytes` exact.
    pub fn upsert(&mut self, mut record: DecodedAssetRecord) {
        if record.last_used_tick == 0 {
            record.last_used_tick = self.next_tick();
        }
        if let Some(prev) = self.assets.insert(record.asset_id, record.clone()) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.byte_size);
        }
        self.total_bytes = self.total_bytes.saturating_add(record.byte_size);
    }

    /// Looks up an immutable asset record.
    #[inline]
    pub fn get(&self, asset_id: u64) -> Option<&DecodedAssetRecord> {
        self.assets.get(&asset_id)
    }

    /// Marks an asset as recently accessed at the current monotonic tick.
    pub fn touch(&mut self, asset_id: u64) -> bool {
        let tick = self.next_tick();
        if let Some(entry) = self.assets.get_mut(&asset_id) {
            entry.last_used_tick = tick;
            true
        } else {
            false
        }
    }

    /// Updates visibility and priority of an existing asset (e.g. during page scroll).
    pub fn set_visibility(
        &mut self,
        asset_id: u64,
        visible_in_viewport: bool,
        priority: ImagePriority,
    ) -> bool {
        let tick = self.next_tick();
        if let Some(entry) = self.assets.get_mut(&asset_id) {
            entry.visible_in_viewport = visible_in_viewport;
            entry.priority = priority;
            if visible_in_viewport {
                entry.last_used_tick = tick;
            }
            true
        } else {
            false
        }
    }

    /// Pins or unpins an asset so normal LRU passes skip it.
    pub fn set_pinned(&mut self, asset_id: u64, pinned: bool) -> bool {
        if let Some(entry) = self.assets.get_mut(&asset_id) {
            entry.pinned = pinned;
            true
        } else {
            false
        }
    }

    /// Removes a specific asset and returns it if present.
    pub fn remove(&mut self, asset_id: u64) -> Option<DecodedAssetRecord> {
        let removed = self.assets.remove(&asset_id)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size);
        Some(removed)
    }

    /// Total live decoded bytes belonging to a specific `tab_id`.
    pub fn tab_bytes(&self, tab_id: u64) -> usize {
        self.assets
            .values()
            .filter(|a| a.tab_id == tab_id)
            .map(|a| a.byte_size)
            .sum()
    }

    /// Evicts every asset belonging to `tab_id` (e.g. when a tab is closed).
    pub fn evict_tab(&mut self, tab_id: u64) -> EvictionBatchReport {
        let ids: Vec<u64> = self
            .assets
            .values()
            .filter(|a| a.tab_id == tab_id)
            .map(|a| a.asset_id)
            .collect();
        let mut evicted = Vec::with_capacity(ids.len());
        let mut bytes_freed = 0usize;
        for id in ids {
            if let Some(rec) = self.remove(id) {
                bytes_freed = bytes_freed.saturating_add(rec.byte_size);
                evicted.push(EvictedAssetSummary {
                    asset_id: rec.asset_id,
                    tab_id: rec.tab_id,
                    byte_size: rec.byte_size,
                    priority: rec.priority,
                    was_animated: rec.is_animated,
                });
            }
        }
        EvictionBatchReport {
            evicted,
            bytes_freed,
            remaining_global_bytes: self.total_bytes,
            target_satisfied: true,
        }
    }

    /// Evicts at least `bytes_to_free` bytes, prioritizing offscreen and background-tab
    /// assets before touching active-tab visible items.
    pub fn evict_bytes(
        &mut self,
        bytes_to_free: usize,
        active_tab_id: Option<u64>,
        allow_pinned_emergency: bool,
    ) -> EvictionBatchReport {
        if bytes_to_free == 0 {
            return EvictionBatchReport {
                evicted: Vec::new(),
                bytes_freed: 0,
                remaining_global_bytes: self.total_bytes,
                target_satisfied: true,
            };
        }

        // Compute deterministic eviction score (lower score = evict sooner).
        let mut candidates: Vec<(u64, u64)> = self
            .assets
            .values()
            .filter(|a| allow_pinned_emergency || !a.pinned)
            .map(|a| {
                let mut score = a.priority.eviction_protection_weight();
                if a.visible_in_viewport {
                    score = score.saturating_add(500_000);
                }
                if active_tab_id == Some(a.tab_id) {
                    score = score.saturating_add(50_000);
                }
                if a.pinned {
                    score = score.saturating_add(100_000_000);
                }
                // Older ticks get lower scores; animated blobs with identical priority
                // get slight tie-breaker penalty so huge animations trim cleanly.
                score = score.saturating_add(a.last_used_tick.min(9_999));
                (score, a.asset_id)
            })
            .collect();

        candidates.sort_unstable_by_key(|&(score, id)| (score, id));

        let mut evicted = Vec::new();
        let mut bytes_freed = 0usize;
        for (_, id) in candidates {
            if bytes_freed >= bytes_to_free {
                break;
            }
            if let Some(rec) = self.remove(id) {
                bytes_freed = bytes_freed.saturating_add(rec.byte_size);
                evicted.push(EvictedAssetSummary {
                    asset_id: rec.asset_id,
                    tab_id: rec.tab_id,
                    byte_size: rec.byte_size,
                    priority: rec.priority,
                    was_animated: rec.is_animated,
                });
            }
        }

        EvictionBatchReport {
            evicted,
            bytes_freed,
            remaining_global_bytes: self.total_bytes,
            target_satisfied: bytes_freed >= bytes_to_free,
        }
    }
}

/// Per-container format decode histogram for telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FormatCountHistogram {
    pub png: u64,
    pub apng: u64,
    pub jpeg: u64,
    pub gif: u64,
    pub webp: u64,
    pub bmp: u64,
    pub ico_cur: u64,
    pub avif: u64,
    pub heif: u64,
    pub jxl: u64,
    pub tiff: u64,
    pub svg: u64,
    pub unknown: u64,
}

impl FormatCountHistogram {
    /// Increments the bucket matching `format`.
    pub fn record(&mut self, format: ImageContainerFormat) {
        match format {
            ImageContainerFormat::Png => self.png += 1,
            ImageContainerFormat::Apng => self.apng += 1,
            ImageContainerFormat::Jpeg => self.jpeg += 1,
            ImageContainerFormat::Gif87a | ImageContainerFormat::Gif89a => self.gif += 1,
            ImageContainerFormat::WebPVp8
            | ImageContainerFormat::WebPVp8L
            | ImageContainerFormat::WebPVp8X => self.webp += 1,
            ImageContainerFormat::Bmp => self.bmp += 1,
            ImageContainerFormat::Ico | ImageContainerFormat::Cur => self.ico_cur += 1,
            ImageContainerFormat::Avif => self.avif += 1,
            ImageContainerFormat::Heif => self.heif += 1,
            ImageContainerFormat::Jxl => self.jxl += 1,
            ImageContainerFormat::TiffLittleEndian | ImageContainerFormat::TiffBigEndian => {
                self.tiff += 1
            }
            ImageContainerFormat::Svg => self.svg += 1,
            ImageContainerFormat::Unknown => self.unknown += 1,
        }
    }

    /// Total sniffed containers across all buckets.
    pub const fn total(&self) -> u64 {
        self.png
            + self.apng
            + self.jpeg
            + self.gif
            + self.webp
            + self.bmp
            + self.ico_cur
            + self.avif
            + self.heif
            + self.jxl
            + self.tiff
            + self.svg
            + self.unknown
    }
}

/// Telemetry & memory-savings snapshot exported for `nirvana_android` and devtools.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageDecodeStatsReport {
    pub total_sniffed: u64,
    pub total_decoded_static: u64,
    pub total_decoded_animated: u64,
    pub bombs_blocked_count: u64,
    pub corrupt_headers_count: u64,
    pub corrupt_recovered_count: u64,
    pub frames_decoded_total: u64,
    pub frames_dropped_by_governor: u64,
    pub bytes_saved_by_display_downscale: u64,
    pub bytes_saved_by_frame_governor: u64,
    pub evictions_performed: u64,
    pub evicted_bytes_total: u64,
    pub peak_global_bytes: usize,
    pub current_global_bytes: usize,
    pub current_pressure: MemoryPressureLevel,
    pub format_histogram: FormatCountHistogram,
    pub last_error_summary: Option<String>,
}

impl ImageDecodeStatsReport {
    /// Total cumulative RAM saved by display-size downscaling and animation frame governance.
    #[inline]
    pub const fn total_bytes_saved(&self) -> u64 {
        self.bytes_saved_by_display_downscale
            .saturating_add(self.bytes_saved_by_frame_governor)
    }

    /// Produces structured key-value telemetry pairs suitable for Android/IPC logging.
    pub fn to_telemetry_kv(&self) -> Vec<(&'static str, String)> {
        vec![
            ("gfx.img.sniffed", self.total_sniffed.to_string()),
            ("gfx.img.decoded_static", self.total_decoded_static.to_string()),
            ("gfx.img.decoded_anim", self.total_decoded_animated.to_string()),
            ("gfx.img.bombs_blocked", self.bombs_blocked_count.to_string()),
            ("gfx.img.corrupt_headers", self.corrupt_headers_count.to_string()),
            (
                "gfx.img.corrupt_recovered",
                self.corrupt_recovered_count.to_string(),
            ),
            ("gfx.img.frames_decoded", self.frames_decoded_total.to_string()),
            (
                "gfx.img.frames_dropped",
                self.frames_dropped_by_governor.to_string(),
            ),
            (
                "gfx.img.bytes_saved_downscale",
                self.bytes_saved_by_display_downscale.to_string(),
            ),
            (
                "gfx.img.bytes_saved_anim",
                self.bytes_saved_by_frame_governor.to_string(),
            ),
            ("gfx.img.evictions", self.evictions_performed.to_string()),
            ("gfx.img.evicted_bytes", self.evicted_bytes_total.to_string()),
            ("gfx.img.peak_bytes", self.peak_global_bytes.to_string()),
            ("gfx.img.live_bytes", self.current_global_bytes.to_string()),
            (
                "gfx.img.pressure",
                format!("{:?}", self.current_pressure),
            ),
        ]
    }

    /// Human-readable one-line diagnostic summary.
    pub fn format_summary(&self) -> String {
        format!(
            "sniffed={} static={} anim={} blocked={} recovered={} live={}B peak={}B saved={}B pressure={:?}",
            self.total_sniffed,
            self.total_decoded_static,
            self.total_decoded_animated,
            self.bombs_blocked_count,
            self.corrupt_recovered_count,
            self.current_global_bytes,
            self.peak_global_bytes,
            self.total_bytes_saved(),
            self.current_pressure,
        )
    }
}

/// Central memory governor coordinating multi-tab decoded image budgets, pre-decode
/// bomb rejection, display-size downscale planning, animation frame byte caps, and
/// LRU eviction.
#[derive(Debug)]
pub struct TabImageMemoryGovernor {
    config: ImageMemoryBudgetConfig,
    registry: DecodedAssetRegistry,
    tabs: HashMap<u64, TabBudgetState>,
    stats: ImageDecodeStatsReport,
}

impl Default for TabImageMemoryGovernor {
    fn default() -> Self {
        Self::new(ImageMemoryBudgetConfig::mobile_standard())
    }
}

impl TabImageMemoryGovernor {
    /// Creates a governor with normalized budget configuration.
    pub fn new(config: ImageMemoryBudgetConfig) -> Self {
        Self {
            config: config.normalized(),
            registry: DecodedAssetRegistry::new(),
            tabs: HashMap::new(),
            stats: ImageDecodeStatsReport::default(),
        }
    }

    /// Creates a governor tuned for 96 MiB mobile RAM.
    pub fn mobile_default() -> Self {
        Self::new(ImageMemoryBudgetConfig::mobile_standard())
    }

    /// Active budget configuration.
    #[inline]
    pub const fn config(&self) -> &ImageMemoryBudgetConfig {
        &self.config
    }

    /// Mutable access to the underlying decoded asset registry (for scroll visibility updates).
    #[inline]
    pub fn registry_mut(&mut self) -> &mut DecodedAssetRegistry {
        &mut self.registry
    }

    /// Immutable access to the underlying decoded asset registry.
    #[inline]
    pub const fn registry(&self) -> &DecodedAssetRegistry {
        &self.registry
    }

    /// Current global decoded RGBA8 bytes across all tabs.
    #[inline]
    pub const fn live_global_bytes(&self) -> usize {
        self.registry.total_bytes()
    }

    /// Current global memory pressure tier.
    #[inline]
    pub fn pressure_level(&self) -> MemoryPressureLevel {
        self.config.classify_pressure(self.registry.total_bytes())
    }

    /// Per-tab pressure tier taking into account both global pressure and tab caps.
    pub fn tab_pressure_level(&self, tab_id: u64) -> MemoryPressureLevel {
        let global = self.pressure_level();
        let tab_live = self.registry.tab_bytes(tab_id);
        let tab_level = if tab_live >= self.config.per_tab_hard_cap_bytes {
            MemoryPressureLevel::Critical
        } else if tab_live >= self.config.per_tab_soft_cap_bytes {
            MemoryPressureLevel::Elevated
        } else {
            MemoryPressureLevel::Normal
        };
        global.max(tab_level)
    }

    /// Snapshot of cumulative telemetry statistics.
    pub fn stats(&self) -> ImageDecodeStatsReport {
        let mut s = self.stats.clone();
        s.current_global_bytes = self.registry.total_bytes();
        s.current_pressure = self.pressure_level();
        s
    }

    /// Snapshot of a tab's live budget state.
    pub fn tab_state(&self, tab_id: u64) -> TabBudgetState {
        self.tabs.get(&tab_id).copied().unwrap_or(TabBudgetState {
            tab_id,
            ..TabBudgetState::default()
        })
    }

    /// Computes a zero-allocation [`TargetDecodePlan`] from a sniffed container header and
    /// target display specification before touching any pixel decoder.
    pub fn plan_decode(
        &mut self,
        header: &SniffedImageHeader,
        display: &TargetDisplaySpec,
    ) -> TargetDecodePlan {
        self.stats.total_sniffed += 1;
        self.stats.format_histogram.record(header.format);
        if header
            .warnings
            .iter()
            .any(|w| matches!(w, SniffWarning::TruncatedHeader | SniffWarning::CorruptChunkLength))
        {
            self.stats.corrupt_headers_count += 1;
        }

        let nat_w = header.oriented_width.max(1);
        let nat_h = header.oriented_height.max(1);
        let pressure = self.tab_pressure_level(display.tab_id);

        // Pre-decode bomb / absurd dimension checks.
        if header.width == 0 || header.height == 0 {
            return self.rejected_plan(
                header,
                pressure,
                DecodeRejectionReason::ZeroDimensions,
                display,
            );
        }
        if header.width > self.config.absolute_reject_dimension_px
            || header.height > self.config.absolute_reject_dimension_px
        {
            self.record_bomb_block(display.tab_id);
            return self.rejected_plan(
                header,
                pressure,
                DecodeRejectionReason::ExceedsAbsoluteDimensionLimit,
                display,
            );
        }
        if header.raw_pixel_count > self.config.absolute_reject_pixel_count {
            self.record_bomb_block(display.tab_id);
            return self.rejected_plan(
                header,
                pressure,
                DecodeRejectionReason::ExceedsAbsolutePixelLimit,
                display,
            );
        }
        if header.is_bomb_suspect
            && (header.raw_pixel_count > 16_777_216
                || pressure >= MemoryPressureLevel::Elevated)
        {
            self.record_bomb_block(display.tab_id);
            return self.rejected_plan(
                header,
                pressure,
                DecodeRejectionReason::DecompressionBombSuspect,
                display,
            );
        }

        // Compute ideal display dimensions in device pixels, scaled by memory pressure.
        let dpr = if display.device_dpr.is_finite() && display.device_dpr > 0.0 {
            display.device_dpr.clamp(0.5, 4.0)
        } else {
            1.0
        };
        let css_w = if display.css_width.is_finite() && display.css_width > 0.0 {
            display.css_width
        } else {
            nat_w as f32
        };
        let css_h = if display.css_height.is_finite() && display.css_height > 0.0 {
            display.css_height
        } else {
            nat_h as f32
        };

        let pressure_scale = if display.priority == ImagePriority::CriticalHero
            && pressure == MemoryPressureLevel::Elevated
        {
            1.0
        } else {
            pressure.decode_scale_factor()
        };

        let mut req_w = (css_w * dpr * pressure_scale).round().max(1.0);
        let mut req_h = (css_h * dpr * pressure_scale).round().max(1.0);

        if display.viewport_width_px > 0 && display.viewport_height_px > 0 {
            let max_vp_w = (display.viewport_width_px as f32 * 2.0).max(64.0);
            let max_vp_h = (display.viewport_height_px as f32 * 2.0).max(64.0);
            req_w = req_w.min(max_vp_w);
            req_h = req_h.min(max_vp_h);
        }

        if display.preserve_aspect_ratio {
            let src_aspect = nat_w as f32 / nat_h as f32;
            let dst_aspect = req_w / req_h;
            if dst_aspect > src_aspect {
                req_w = (req_h * src_aspect).round().max(1.0);
            } else {
                req_h = (req_w / src_aspect).round().max(1.0);
            }
        }

        let max_side_cap = ((self.config.max_decoded_dimension_px as f32 * pressure_scale)
            .round() as u32)
            .clamp(64, self.config.max_decoded_dimension_px);

        // The side cap scales both sides together when the aspect ratio is kept (clamping
        // each side alone squashed tall or wide photos, e.g. 3024x4032 into 2048x2048).
        let (mut target_w, mut target_h) = (req_w as u32, req_h as u32);
        let long_side = target_w.max(target_h);
        if display.preserve_aspect_ratio && long_side > max_side_cap {
            let k = max_side_cap as f32 / long_side as f32;
            target_w = (target_w as f32 * k).round() as u32;
            target_h = (target_h as f32 * k).round() as u32;
        }
        target_w = target_w.clamp(1, max_side_cap);
        target_h = target_h.clamp(1, max_side_cap);

        if !display.allow_upscale {
            target_w = target_w.min(nat_w);
            target_h = target_h.min(nat_h);
        }

        // Enforce single-image byte cap by scaling down proportionally if needed.
        let mut out_bytes = (target_w as usize)
            .saturating_mul(target_h as usize)
            .saturating_mul(4);
        if out_bytes > self.config.max_single_image_bytes {
            let ratio = (self.config.max_single_image_bytes as f64 / out_bytes as f64).sqrt();
            target_w = ((target_w as f64 * ratio).floor() as u32).max(1);
            target_h = ((target_h as f64 * ratio).floor() as u32).max(1);
            out_bytes = (target_w as usize)
                .saturating_mul(target_h as usize)
                .saturating_mul(4);
        }

        let target_max_side_px = target_w.max(target_h);
        let stride_x = (nat_w / target_w.max(1)).max(1);
        let stride_y = (nat_h / target_h.max(1)).max(1);
        let box_sample_stride = stride_x.min(stride_y).clamp(1, 16);

        let recommended_kernel = if box_sample_stride >= 2 {
            DownscaleKernelKind::Box2xTo16x
        } else if target_w < nat_w || target_h < nat_h {
            DownscaleKernelKind::Lanczos2
        } else {
            DownscaleKernelKind::Bilinear
        };

        let raw_bytes = header.estimated_rgba8_bytes;
        let saved_bytes = raw_bytes.saturating_sub(out_bytes as u64);

        let anim_plan = if header.is_animated {
            Some(self.plan_animation_budget(header, display, out_bytes, pressure))
        } else {
            None
        };

        let planned_footprint = anim_plan
            .map(|a| {
                if a.downgrade_to_static {
                    out_bytes
                } else {
                    a.max_total_animation_bytes.min(
                        out_bytes.saturating_mul(a.max_frames_to_keep.max(1)),
                    )
                }
            })
            .unwrap_or(out_bytes);

        let projected_global = self.registry.total_bytes().saturating_add(planned_footprint);
        let eviction_bytes_needed = projected_global.saturating_sub(self.config.global_budget_bytes);

        // Allow codec decode up to source pixel count (capped by absolute limit), unless
        // single-frame memory is absurdly high.
        let max_decode_pixels = (self.config.absolute_reject_pixel_count
            .min(usize::MAX as u64)) as usize;

        TargetDecodePlan {
            format: header.format,
            natural_width: nat_w,
            natural_height: nat_h,
            target_width: target_w,
            target_height: target_h,
            target_max_side_px,
            max_decode_pixels,
            box_sample_stride,
            estimated_output_bytes: out_bytes,
            estimated_raw_decode_bytes: raw_bytes,
            estimated_memory_saved_bytes: saved_bytes,
            pressure_level: pressure,
            recommended_kernel,
            should_reject_before_decode: false,
            rejection_reason: None,
            animation_plan: anim_plan,
            eviction_bytes_needed,
        }
    }

    fn plan_animation_budget(
        &self,
        header: &SniffedImageHeader,
        display: &TargetDisplaySpec,
        frame_bytes: usize,
        pressure: MemoryPressureLevel,
    ) -> AnimationBudgetDecision {
        if !display.is_animated_requested {
            return AnimationBudgetDecision {
                allow_animation: false,
                max_frames_to_keep: 1,
                frame_stride: 1,
                effective_min_delay_ms: self.config.min_frame_delay_ms,
                max_frame_bytes: frame_bytes,
                max_total_animation_bytes: frame_bytes,
                downgrade_to_static: true,
                reason: AnimationCapReason::AnimationDisabledByCaller,
            };
        }

        if pressure == MemoryPressureLevel::EmergencyEvict {
            return AnimationBudgetDecision {
                allow_animation: false,
                max_frames_to_keep: 1,
                frame_stride: 1,
                effective_min_delay_ms: self.config.min_frame_delay_ms,
                max_frame_bytes: frame_bytes,
                max_total_animation_bytes: frame_bytes,
                downgrade_to_static: true,
                reason: AnimationCapReason::EmergencyStaticDowngrade,
            };
        }

        let frac = pressure.animation_budget_fraction();
        let total_cap = ((self.config.max_animated_total_bytes as f32 * frac).round() as usize)
            .max(frame_bytes);
        let est_frames = header.frame_count_hint.unwrap_or(24).max(1) as usize;
        let max_by_bytes = (total_cap / frame_bytes.max(1)).max(1);
        let max_frames = max_by_bytes.min(self.config.max_animated_frames);

        let frame_stride = if est_frames > max_frames {
            est_frames.div_ceil(max_frames).clamp(2, 8)
        } else {
            1
        };

        let min_delay = match pressure {
            MemoryPressureLevel::Normal => self.config.min_frame_delay_ms,
            MemoryPressureLevel::Elevated => self.config.min_frame_delay_ms.max(24),
            MemoryPressureLevel::Critical | MemoryPressureLevel::EmergencyEvict => {
                self.config.min_frame_delay_ms.max(33)
            }
        };

        let reason = if frame_stride > 1 || max_frames < est_frames {
            if pressure >= MemoryPressureLevel::Elevated {
                AnimationCapReason::PressureReducedFrames
            } else {
                AnimationCapReason::FrameByteBudgetStrided
            }
        } else {
            AnimationCapReason::WithinBudget
        };

        AnimationBudgetDecision {
            allow_animation: true,
            max_frames_to_keep: max_frames,
            frame_stride,
            effective_min_delay_ms: min_delay,
            max_frame_bytes: frame_bytes,
            max_total_animation_bytes: total_cap,
            downgrade_to_static: false,
            reason,
        }
    }

    fn rejected_plan(
        &self,
        header: &SniffedImageHeader,
        pressure: MemoryPressureLevel,
        reason: DecodeRejectionReason,
        display: &TargetDisplaySpec,
    ) -> TargetDecodePlan {
        let _ = display;
        TargetDecodePlan {
            format: header.format,
            natural_width: header.oriented_width,
            natural_height: header.oriented_height,
            target_width: 0,
            target_height: 0,
            target_max_side_px: 0,
            max_decode_pixels: 0,
            box_sample_stride: 1,
            estimated_output_bytes: 0,
            estimated_raw_decode_bytes: header.estimated_rgba8_bytes,
            estimated_memory_saved_bytes: header.estimated_rgba8_bytes,
            pressure_level: pressure,
            recommended_kernel: DownscaleKernelKind::Box2xTo16x,
            should_reject_before_decode: true,
            rejection_reason: Some(reason),
            animation_plan: None,
            eviction_bytes_needed: 0,
        }
    }

    fn record_bomb_block(&mut self, tab_id: u64) {
        self.stats.bombs_blocked_count += 1;
        let tick = self.registry.next_tick();
        let entry = self.tabs.entry(tab_id).or_insert(TabBudgetState {
            tab_id,
            ..TabBudgetState::default()
        });
        entry.bombs_blocked += 1;
        entry.last_active_tick = tick;
    }

    /// Evicts at least `bytes_needed` bytes from the global asset registry, updating tab
    /// accounting and telemetry.
    pub fn evict_for_bytes(
        &mut self,
        bytes_needed: usize,
        active_tab_id: Option<u64>,
    ) -> EvictionBatchReport {
        let allow_pinned = self.pressure_level() == MemoryPressureLevel::EmergencyEvict;
        let report = self
            .registry
            .evict_bytes(bytes_needed, active_tab_id, allow_pinned);
        self.apply_eviction_report(&report);
        report
    }

    /// Responds to an OS/Android memory pressure signal (`onTrimMemory` / `Critical`) by
    /// proactively trimming decoded assets down to target occupancy.
    pub fn on_memory_pressure_signal(
        &mut self,
        signal: MemoryPressureLevel,
        active_tab_id: Option<u64>,
    ) -> EvictionBatchReport {
        let target_bytes = match signal {
            MemoryPressureLevel::Normal => self.config.global_budget_bytes,
            MemoryPressureLevel::Elevated => (self.config.global_budget_bytes * 65) / 100,
            MemoryPressureLevel::Critical => (self.config.global_budget_bytes * 40) / 100,
            MemoryPressureLevel::EmergencyEvict => (self.config.global_budget_bytes * 15) / 100,
        };
        let excess = self.registry.total_bytes().saturating_sub(target_bytes);
        let allow_pinned = signal == MemoryPressureLevel::EmergencyEvict;
        let report = self
            .registry
            .evict_bytes(excess, active_tab_id, allow_pinned);
        self.apply_eviction_report(&report);
        report
    }

    /// Releases all assets held by `tab_id` when the tab is closed or discarded.
    pub fn release_tab(&mut self, tab_id: u64) -> EvictionBatchReport {
        let report = self.registry.evict_tab(tab_id);
        self.apply_eviction_report(&report);
        self.tabs.remove(&tab_id);
        report
    }

    /// Releases a single decoded asset by `asset_id`.
    pub fn release_asset(&mut self, asset_id: u64) -> Option<DecodedAssetRecord> {
        let removed = self.registry.remove(asset_id)?;
        if let Some(tab) = self.tabs.get_mut(&removed.tab_id) {
            tab.live_bytes = tab.live_bytes.saturating_sub(removed.byte_size);
            tab.asset_count = tab.asset_count.saturating_sub(1);
            if removed.is_animated {
                tab.animated_asset_count = tab.animated_asset_count.saturating_sub(1);
            }
        }
        Some(removed)
    }

    fn apply_eviction_report(&mut self, report: &EvictionBatchReport) {
        if report.evicted.is_empty() {
            return;
        }
        self.stats.evictions_performed += report.evicted.len() as u64;
        self.stats.evicted_bytes_total = self
            .stats
            .evicted_bytes_total
            .saturating_add(report.bytes_freed as u64);
        for item in &report.evicted {
            if let Some(tab) = self.tabs.get_mut(&item.tab_id) {
                tab.live_bytes = tab.live_bytes.saturating_sub(item.byte_size);
                tab.asset_count = tab.asset_count.saturating_sub(1);
                if item.was_animated {
                    tab.animated_asset_count = tab.animated_asset_count.saturating_sub(1);
                }
                tab.evictions_count += 1;
            }
        }
    }

    /// Registers a completed static decode and updates tab/global telemetry.
    pub fn commit_decoded_static(
        &mut self,
        display: &TargetDisplaySpec,
        header: &SniffedImageHeader,
        decoded: &DecodedImage,
        memory_saved_bytes: u64,
        was_corrupt_recovered: bool,
    ) {
        let byte_size = decoded.rgba_pixels.len();
        let tick = self.registry.next_tick();
        self.registry.upsert(DecodedAssetRecord {
            asset_id: display.asset_id,
            tab_id: display.tab_id,
            url_hash: display.url_hash,
            format: header.format,
            width: decoded.width,
            height: decoded.height,
            byte_size,
            is_animated: false,
            frame_count: 1,
            priority: display.priority,
            last_used_tick: tick,
            visible_in_viewport: !display.priority.is_offscreen_like(),
            pinned: display.priority == ImagePriority::CriticalHero,
        });
        self.update_tab_after_commit(display.tab_id, byte_size, false, tick);

        self.stats.total_decoded_static += 1;
        self.stats.frames_decoded_total += 1;
        self.stats.bytes_saved_by_display_downscale = self
            .stats
            .bytes_saved_by_display_downscale
            .saturating_add(memory_saved_bytes);
        if was_corrupt_recovered {
            self.stats.corrupt_recovered_count += 1;
        }
        self.stats.peak_global_bytes = self
            .stats
            .peak_global_bytes
            .max(self.registry.total_bytes());
    }

    /// Registers a completed animated decode and updates frame/byte savings telemetry.
    pub fn commit_decoded_animated(
        &mut self,
        display: &TargetDisplaySpec,
        result: &SafeAnimatedImageResult,
    ) {
        let byte_size = result.total_frame_bytes;
        let tick = self.registry.next_tick();
        let (w, h) = result
            .frames
            .first()
            .map(|f| (f.image.width, f.image.height))
            .unwrap_or((1, 1));
        self.registry.upsert(DecodedAssetRecord {
            asset_id: display.asset_id,
            tab_id: display.tab_id,
            url_hash: display.url_hash,
            format: result.header.format,
            width: w,
            height: h,
            byte_size,
            is_animated: !result.downgraded_to_static && result.frames.len() > 1,
            frame_count: result.frames.len(),
            priority: display.priority,
            last_used_tick: tick,
            visible_in_viewport: !display.priority.is_offscreen_like(),
            pinned: false,
        });
        self.update_tab_after_commit(
            display.tab_id,
            byte_size,
            !result.downgraded_to_static && result.frames.len() > 1,
            tick,
        );

        self.stats.total_decoded_animated += 1;
        self.stats.frames_decoded_total += result.kept_frame_count as u64;
        self.stats.frames_dropped_by_governor += result
            .original_frame_count
            .saturating_sub(result.kept_frame_count)
            as u64;
        self.stats.bytes_saved_by_frame_governor = self
            .stats
            .bytes_saved_by_frame_governor
            .saturating_add(result.memory_saved_bytes);
        self.stats.peak_global_bytes = self
            .stats
            .peak_global_bytes
            .max(self.registry.total_bytes());
    }

    fn update_tab_after_commit(
        &mut self,
        tab_id: u64,
        byte_size: usize,
        is_animated: bool,
        tick: u64,
    ) {
        let entry = self.tabs.entry(tab_id).or_insert(TabBudgetState {
            tab_id,
            ..TabBudgetState::default()
        });
        entry.live_bytes = self.registry.tab_bytes(tab_id);
        entry.asset_count = self
            .registry
            .assets
            .values()
            .filter(|a| a.tab_id == tab_id)
            .count();
        if is_animated {
            entry.animated_asset_count += 1;
        }
        entry.peak_bytes = entry.peak_bytes.max(entry.live_bytes).max(byte_size);
        entry.last_active_tick = tick;
    }

    fn record_error(&mut self, msg: String) {
        self.stats.last_error_summary = Some(msg);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. High-Speed Separable Fixed-Point/Gamma-Aware RGBA8 Downscaler
// ─────────────────────────────────────────────────────────────────────────────

/// Resampling kernel selection for [`RgbaDownscaleKernel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DownscaleKernelKind {
    Nearest,
    /// Fast separable integer/fixed-point box averaging optimized for 2x..16x downscales.
    #[default]
    Box2xTo16x,
    /// Separable triangle (bilinear) resampling.
    Bilinear,
    /// Separable 2-lobe Lanczos windowed sinc resampling.
    Lanczos2,
    /// Separable 3-lobe Lanczos windowed sinc resampling for crisp thumbnails.
    Lanczos3,
    /// Multi-step pre-decimation box pass followed by Lanczos2 for > 8x reductions.
    ProgressiveBoxThenLanczos2,
}

/// Color & alpha math policy used inside [`RgbaDownscaleKernel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DownscaleColorMode {
    /// Premultiplies RGB by alpha in sRGB space using Q12 integer fixed-point math.
    #[default]
    PremultipliedSrgb,
    /// Premultiplies RGB by alpha in gamma-decoded linear light via 4096-entry LUTs.
    PremultipliedLinearApprox,
    /// Direct straight RGBA averaging without alpha weighting (fastest for opaque images).
    StraightRgba,
}

/// Precomputed sRGB <-> linear Q12 (`0..=4095`) lookup tables initialized once.
struct LinearColorLuts {
    srgb_to_lin_q12: [u16; 256],
    lin_q12_to_srgb: [u8; 4096],
}

static LINEAR_LUTS: OnceLock<LinearColorLuts> = OnceLock::new();

fn linear_luts() -> &'static LinearColorLuts {
    LINEAR_LUTS.get_or_init(|| {
        let mut srgb_to_lin_q12 = [0u16; 256];
        for (i, slot) in srgb_to_lin_q12.iter_mut().enumerate() {
            let c = i as f32 / 255.0;
            let lin = if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            };
            *slot = (lin * 4095.0).round().clamp(0.0, 4095.0) as u16;
        }

        let mut lin_q12_to_srgb = [0u8; 4096];
        for (i, slot) in lin_q12_to_srgb.iter_mut().enumerate() {
            let l = i as f32 / 4095.0;
            let srgb = if l <= 0.0031308 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            *slot = (srgb * 255.0).round().clamp(0.0, 255.0) as u8;
        }

        LinearColorLuts {
            srgb_to_lin_q12,
            lin_q12_to_srgb,
        }
    })
}

/// Precomputed Q12 fixed-point filter taps for one output coordinate.
#[derive(Debug, Clone)]
struct SeparableTapRow {
    start: usize,
    weights_q12: Vec<i32>,
}

/// Configured high-speed separable RGBA8 downscaler.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbaDownscaleKernel {
    pub kind: DownscaleKernelKind,
    pub color_mode: DownscaleColorMode,
    pub fast_integer_box_path: bool,
}

impl Default for RgbaDownscaleKernel {
    fn default() -> Self {
        Self {
            kind: DownscaleKernelKind::Box2xTo16x,
            color_mode: DownscaleColorMode::PremultipliedSrgb,
            fast_integer_box_path: true,
        }
    }
}

impl RgbaDownscaleKernel {
    /// Creates a fast mobile default downscaler (premultiplied sRGB Q12 box/Lanczos).
    pub const fn mobile_fast(kind: DownscaleKernelKind) -> Self {
        Self {
            kind,
            color_mode: DownscaleColorMode::PremultipliedSrgb,
            fast_integer_box_path: true,
        }
    }

    /// Creates a gamma-correct linear-light downscaler that preserves perceptual highlights.
    pub const fn linear_premultiplied(kind: DownscaleKernelKind) -> Self {
        Self {
            kind,
            color_mode: DownscaleColorMode::PremultipliedLinearApprox,
            fast_integer_box_path: false,
        }
    }

    /// Downscales a tightly packed RGBA8 buffer from `(src_w, src_h)` to `(dst_w, dst_h)`.
    pub fn downscale_rgba8(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Vec<u8>, String> {
        if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
            return Err("zero source or destination dimensions in downscaler".into());
        }
        let expected = (src_w as usize)
            .checked_mul(src_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "source dimensions overflow buffer length".to_string())?;
        if src.len() != expected {
            return Err(format!(
                "source buffer length {} != expected {}",
                src.len(),
                expected
            ));
        }

        if src_w == dst_w && src_h == dst_h {
            return Ok(src.to_vec());
        }

        if self.kind == DownscaleKernelKind::Nearest {
            return Ok(self.downscale_nearest(src, src_w, src_h, dst_w, dst_h));
        }

        // Check exact integer box stride path (2x..=16x) when enabled.
        if self.fast_integer_box_path
            && matches!(
                self.kind,
                DownscaleKernelKind::Box2xTo16x | DownscaleKernelKind::ProgressiveBoxThenLanczos2
            )
            && self.color_mode != DownscaleColorMode::PremultipliedLinearApprox
            && src_w.is_multiple_of(dst_w)
            && src_h.is_multiple_of(dst_h)
        {
            let fx = src_w / dst_w;
            let fy = src_h / dst_h;
            if (1..=16).contains(&fx) && (1..=16).contains(&fy) && (fx > 1 || fy > 1) {
                return Ok(self.downscale_exact_integer_box(src, src_w, (dst_w, dst_h), (fx, fy)));
            }
        }

        // Progressive 2-stage path for heavy (> 4x) reductions with ProgressiveBoxThenLanczos2.
        if self.kind == DownscaleKernelKind::ProgressiveBoxThenLanczos2 {
            let ratio_x = src_w / dst_w.max(1);
            let ratio_y = src_h / dst_h.max(1);
            if ratio_x >= 4 || ratio_y >= 4 {
                let mid_w = (dst_w.saturating_mul(2)).min(src_w);
                let mid_h = (dst_h.saturating_mul(2)).min(src_h);
                if mid_w > dst_w && mid_h > dst_h && mid_w < src_w && mid_h < src_h {
                    let stage1 = RgbaDownscaleKernel {
                        kind: DownscaleKernelKind::Box2xTo16x,
                        color_mode: self.color_mode,
                        fast_integer_box_path: true,
                    };
                    let mid = stage1.downscale_separable(src, src_w, src_h, mid_w, mid_h)?;
                    let stage2 = RgbaDownscaleKernel {
                        kind: DownscaleKernelKind::Lanczos2,
                        color_mode: self.color_mode,
                        fast_integer_box_path: false,
                    };
                    return stage2.downscale_separable(&mid, mid_w, mid_h, dst_w, dst_h);
                }
            }
        }

        self.downscale_separable(src, src_w, src_h, dst_w, dst_h)
    }

    fn downscale_nearest(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let sw = src_w as usize;
        let dw = dst_w as usize;
        let dh = dst_h as usize;
        let mut out = vec![0u8; dw * dh * 4];
        let step_x = src_w as f32 / dst_w as f32;
        let step_y = src_h as f32 / dst_h as f32;

        for dy in 0..dh {
            let sy = (((dy as f32 + 0.5) * step_y).floor() as usize).min(src_h as usize - 1);
            let srow = sy * sw * 4;
            let drow = dy * dw * 4;
            for dx in 0..dw {
                let sx = (((dx as f32 + 0.5) * step_x).floor() as usize).min(sw - 1);
                let si = srow + sx * 4;
                let di = drow + dx * 4;
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
        out
    }

    /// Ultra-fast integer box averaging for exact `fx x fy` (2..=16) stride reductions.
    fn downscale_exact_integer_box(
        &self,
        src: &[u8],
        src_w: u32,
        dst: (u32, u32),
        factor: (u32, u32),
    ) -> Vec<u8> {
        let (dst_w, dst_h) = dst;
        let (fx, fy) = factor;
        let sw = src_w as usize;
        let dw = dst_w as usize;
        let dh = dst_h as usize;
        let fx_u = fx as usize;
        let fy_u = fy as usize;
        let area = (fx_u * fy_u) as u64;
        let half_area = area / 2;
        let mut out = vec![0u8; dw * dh * 4];
        let premul = self.color_mode != DownscaleColorMode::StraightRgba;

        for dy in 0..dh {
            let sy0 = dy * fy_u;
            let drow = dy * dw * 4;
            for dx in 0..dw {
                let sx0 = dx * fx_u;
                let mut sr = 0u64;
                let mut sg = 0u64;
                let mut sb = 0u64;
                let mut sa = 0u64;

                for ky in 0..fy_u {
                    let row_off = (sy0 + ky) * sw * 4 + sx0 * 4;
                    let row_slice = &src[row_off..row_off + fx_u * 4];
                    for px in row_slice.as_chunks::<4>().0 {
                        let r = u64::from(px[0]);
                        let g = u64::from(px[1]);
                        let b = u64::from(px[2]);
                        let a = u64::from(px[3]);
                        if premul {
                            sr += r * a;
                            sg += g * a;
                            sb += b * a;
                        } else {
                            sr += r;
                            sg += g;
                            sb += b;
                        }
                        sa += a;
                    }
                }

                let di = drow + dx * 4;
                let out_a = ((sa + half_area) / area).min(255) as u8;
                if premul {
                    if sa == 0 {
                        out[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let half_sa = sa / 2;
                        out[di] = ((sr + half_sa) / sa).min(255) as u8;
                        out[di + 1] = ((sg + half_sa) / sa).min(255) as u8;
                        out[di + 2] = ((sb + half_sa) / sa).min(255) as u8;
                        out[di + 3] = out_a;
                    }
                } else {
                    out[di] = ((sr + half_area) / area).min(255) as u8;
                    out[di + 1] = ((sg + half_area) / area).min(255) as u8;
                    out[di + 2] = ((sb + half_area) / area).min(255) as u8;
                    out[di + 3] = out_a;
                }
            }
        }
        out
    }

    /// Separable horizontal-then-vertical Q12 fixed-point resampling pass.
    fn downscale_separable(
        &self,
        src: &[u8],
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<Vec<u8>, String> {
        let sw = src_w as usize;
        let sh = src_h as usize;
        let dw = dst_w as usize;
        let dh = dst_h as usize;

        let h_taps = build_separable_taps(sw, dw, self.kind);
        let v_taps = build_separable_taps(sh, dh, self.kind);

        // Intermediate [R, G, B, A] sums per pixel after the horizontal pass, already
        // scaled down by Q12: they stay within i32 (at most 4095 * 255 * 1.3 * 4096 >> 12),
        // so the buffer is 16 bytes a pixel instead of 32.
        let inter_len = dw
            .checked_mul(sh)
            .ok_or_else(|| "intermediate resample buffer overflow".to_string())?;
        let mut inter = vec![[0i32; 4]; inter_len];

        let luts = if self.color_mode == DownscaleColorMode::PremultipliedLinearApprox {
            Some(linear_luts())
        } else {
            None
        };
        let premul = self.color_mode != DownscaleColorMode::StraightRgba;
        let narrow = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;

        // Pass 1: Horizontal resampling (src [sw x sh] -> inter [dw x sh]), one source row
        // at a time; rows are independent, so big images run them on the thread pool.
        // The colour mode is fixed for the call, so it is matched once per row, leaving
        // each inner loop free of branches.
        let h_row = |y: usize, irow: &mut [[i32; 4]]| {
            let srow = &src[y * sw * 4..(y + 1) * sw * 4];
            for (tap, slot) in h_taps.iter().zip(irow.iter_mut()) {
                let (mut ar, mut ag, mut ab, mut aa) = (0i64, 0i64, 0i64, 0i64);
                let px = srow[tap.start * 4..].as_chunks::<4>().0.iter().zip(&tap.weights_q12);
                if let Some(lut) = luts {
                    for (p, &wq) in px {
                        let aw = i64::from(p[3]) * i64::from(wq);
                        ar += i64::from(lut.srgb_to_lin_q12[usize::from(p[0])]) * aw;
                        ag += i64::from(lut.srgb_to_lin_q12[usize::from(p[1])]) * aw;
                        ab += i64::from(lut.srgb_to_lin_q12[usize::from(p[2])]) * aw;
                        aa += aw;
                    }
                } else if premul {
                    for (p, &wq) in px {
                        let aw = i64::from(p[3]) * i64::from(wq);
                        ar += i64::from(p[0]) * aw;
                        ag += i64::from(p[1]) * aw;
                        ab += i64::from(p[2]) * aw;
                        aa += aw;
                    }
                } else {
                    for (p, &wq) in px {
                        let w = i64::from(wq);
                        ar += i64::from(p[0]) * w;
                        ag += i64::from(p[1]) * w;
                        ab += i64::from(p[2]) * w;
                        aa += i64::from(p[3]) * w;
                    }
                }
                // Scale down by Q12 before storing intermediate so vertical pass stays bounded.
                *slot = [
                    narrow((ar + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT),
                    narrow((ag + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT),
                    narrow((ab + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT),
                    narrow((aa + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT),
                ];
            }
        };
        let parallel = dw.saturating_mul(sh.max(dh)) >= 1 << 16;
        if parallel {
            use rayon::prelude::*;
            inter.par_chunks_mut(dw).enumerate().for_each(|(y, irow)| h_row(y, irow));
        } else {
            inter.chunks_mut(dw).enumerate().for_each(|(y, irow)| h_row(y, irow));
        }

        // Pass 2: Vertical resampling (inter [dw x sh] -> out [dw x dh]), one output row
        // at a time, also on the thread pool for big images.
        let mut out = vec![0u8; dw * dh * 4];
        // (n + d/2) / d rounded toward zero, as integer division does, through f64: exact
        // here because |n| < 2^53 (the quotient's error stays under the 1/d gap to the
        // next integer), and several times cheaper than a 64-bit divide per channel.
        let div = |n: i64, d: i64| -> i64 { ((n + d / 2) as f64 / d as f64) as i64 };
        let v_row = |vtap: &SeparableTapRow, orow: &mut [u8]| {
            // Sum whole intermediate rows (a loop the compiler can vectorise), then finish
            // each pixel.
            let mut acc = vec![[0i64; 4]; dw];
            for (k, &wq) in vtap.weights_q12.iter().enumerate() {
                let w = i64::from(wq);
                let row = &inter[(vtap.start + k) * dw..(vtap.start + k + 1) * dw];
                for (a, p) in acc.iter_mut().zip(row) {
                    a[0] += i64::from(p[0]) * w;
                    a[1] += i64::from(p[1]) * w;
                    a[2] += i64::from(p[2]) * w;
                    a[3] += i64::from(p[3]) * w;
                }
            }
            for (dx, &[ar, ag, ab, aa]) in acc.iter().enumerate() {
                let a_val = ((aa + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT).clamp(0, 255) as u8;
                let di = dx * 4;

                if let Some(lut) = luts {
                    if aa <= 0 {
                        orow[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let lr = div(ar, aa).clamp(0, 4095) as usize;
                        let lg = div(ag, aa).clamp(0, 4095) as usize;
                        let lb = div(ab, aa).clamp(0, 4095) as usize;
                        orow[di] = lut.lin_q12_to_srgb[lr];
                        orow[di + 1] = lut.lin_q12_to_srgb[lg];
                        orow[di + 2] = lut.lin_q12_to_srgb[lb];
                        orow[di + 3] = a_val;
                    }
                } else if premul {
                    if aa <= 0 {
                        orow[di..di + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        orow[di] = div(ar, aa).clamp(0, 255) as u8;
                        orow[di + 1] = div(ag, aa).clamp(0, 255) as u8;
                        orow[di + 2] = div(ab, aa).clamp(0, 255) as u8;
                        orow[di + 3] = a_val;
                    }
                } else {
                    orow[di] = ((ar + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT).clamp(0, 255) as u8;
                    orow[di + 1] = ((ag + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT).clamp(0, 255) as u8;
                    orow[di + 2] = ((ab + WEIGHT_Q12_HALF) >> WEIGHT_Q12_SHIFT).clamp(0, 255) as u8;
                    orow[di + 3] = a_val;
                }
            }
        };
        if parallel {
            use rayon::prelude::*;
            out.par_chunks_mut(dw * 4).zip(v_taps.par_iter()).for_each(|(orow, vtap)| v_row(vtap, orow));
        } else {
            out.chunks_mut(dw * 4).zip(v_taps.iter()).for_each(|(orow, vtap)| v_row(vtap, orow));
        }

        Ok(out)
    }
}

fn build_separable_taps(
    src_len: usize,
    dst_len: usize,
    kind: DownscaleKernelKind,
) -> Vec<SeparableTapRow> {
    let scale = src_len as f64 / dst_len as f64;
    let is_downscale = scale > 1.0;
    let support_base = match kind {
        DownscaleKernelKind::Nearest => 0.5,
        DownscaleKernelKind::Box2xTo16x => 0.5,
        DownscaleKernelKind::Bilinear => 1.0,
        DownscaleKernelKind::Lanczos2 | DownscaleKernelKind::ProgressiveBoxThenLanczos2 => 2.0,
        DownscaleKernelKind::Lanczos3 => 3.0,
    };
    let filter_scale = if is_downscale { scale } else { 1.0 };
    let radius = support_base * filter_scale;

    let mut rows = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f64 + 0.5) * scale - 0.5;
        let first = ((center - radius).ceil() as isize).max(0) as usize;
        let last_incl = ((center + radius).floor() as isize).min(src_len as isize - 1);
        let (start, end_excl) = if last_incl < first as isize {
            let clamped = (center.round() as isize).clamp(0, src_len as isize - 1) as usize;
            (clamped, clamped + 1)
        } else {
            (first, (last_incl as usize) + 1)
        };

        let mut weights_f = Vec::with_capacity(end_excl - start);
        for s in start..end_excl {
            let dist = ((s as f64) - center) / filter_scale;
            let w = match kind {
                DownscaleKernelKind::Nearest => 1.0,
                DownscaleKernelKind::Box2xTo16x => {
                    // Exact pixel overlap inside [d * scale, (d + 1) * scale].
                    let box_l = d as f64 * scale;
                    let box_r = (d + 1) as f64 * scale;
                    ((s as f64 + 1.0).min(box_r) - (s as f64).max(box_l)).max(0.0)
                }
                DownscaleKernelKind::Bilinear => (1.0 - dist.abs()).max(0.0),
                DownscaleKernelKind::Lanczos2 | DownscaleKernelKind::ProgressiveBoxThenLanczos2 => {
                    lanczos_weight(dist, 2.0)
                }
                DownscaleKernelKind::Lanczos3 => lanczos_weight(dist, 3.0),
            };
            weights_f.push(w);
        }

        // Handle box filter exact boundary coverage if ceiling/floor skipped edge overlap.
        if kind == DownscaleKernelKind::Box2xTo16x && weights_f.iter().sum::<f64>() <= 1e-12 {
            let box_l = (d as f64 * scale).floor() as usize;
            let box_r = ((d + 1) as f64 * scale).ceil() as usize;
            let b_start = box_l.min(src_len - 1);
            let b_end = box_r.clamp(b_start + 1, src_len);
            let mut exact = Vec::with_capacity(b_end - b_start);
            for s in b_start..b_end {
                let bl = d as f64 * scale;
                let br = (d + 1) as f64 * scale;
                exact.push(((s as f64 + 1.0).min(br) - (s as f64).max(bl)).max(0.0));
            }
            rows.push(SeparableTapRow {
                start: b_start,
                weights_q12: quantize_weights_q12(&exact),
            });
        } else {
            rows.push(SeparableTapRow {
                start,
                weights_q12: quantize_weights_q12(&weights_f),
            });
        }
    }
    rows
}

#[inline]
fn lanczos_weight(x: f64, lobes: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-8 {
        1.0
    } else if ax >= lobes {
        0.0
    } else {
        let px = std::f64::consts::PI * ax;
        (px.sin() / px) * ((px / lobes).sin() / (px / lobes))
    }
}

/// Quantizes floating weights to Q12 fixed point while guaranteeing exact sum == `4096`.
fn quantize_weights_q12(weights: &[f64]) -> Vec<i32> {
    if weights.is_empty() {
        return vec![WEIGHT_Q12_ONE as i32];
    }
    let sum: f64 = weights.iter().sum();
    if sum.abs() < 1e-12 {
        let mut out = vec![0i32; weights.len()];
        out[weights.len() / 2] = WEIGHT_Q12_ONE as i32;
        return out;
    }

    let inv = (WEIGHT_Q12_ONE as f64) / sum;
    let mut quantized: Vec<i32> = weights.iter().map(|&w| (w * inv).round() as i32).collect();
    let q_sum: i32 = quantized.iter().sum();
    let diff = (WEIGHT_Q12_ONE as i32) - q_sum;
    if diff != 0 {
        // Apply rounding residual to the largest magnitude tap so ringing is never introduced.
        if let Some((max_idx, _)) = quantized
            .iter()
            .enumerate()
            .max_by_key(|&(_, v)| v.abs())
        {
            quantized[max_idx] += diff;
        }
    }
    quantized
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. Progressive Scan / BlurHash-Style Dominant-Color Placeholder Swatch
// ─────────────────────────────────────────────────────────────────────────────

/// Origin of a [`DomPlaceholderSwatch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaceholderSource {
    SampledPixels,
    HeaderFallback,
    CorruptRecoveryPalette,
    NeutralFallback,
}

/// Fast BlurHash-style 3x3 dominant-color & aspect-ratio placeholder swatch.
///
/// Allows immediate zero-CLS layout reservation and smooth gradient rendering while
/// background decodes or network streams complete.
#[derive(Debug, Clone, PartialEq)]
pub struct DomPlaceholderSwatch {
    pub dominant_rgba: [u8; 4],
    pub edge_top_rgba: [u8; 4],
    pub edge_bottom_rgba: [u8; 4],
    pub edge_left_rgba: [u8; 4],
    pub edge_right_rgba: [u8; 4],
    pub center_rgba: [u8; 4],
    /// Compact 3x3 row-major micro-grid (`[top-left, ..., bottom-right]`).
    pub grid_3x3_rgba: [[u8; 4]; 9],
    pub css_aspect_ratio: f32,
    pub intrinsic_width: u32,
    pub intrinsic_height: u32,
    pub has_transparency: bool,
    pub luma_average: u8,
    pub is_dark_dominant: bool,
    pub source: PlaceholderSource,
}

impl DomPlaceholderSwatch {
    /// Extracts a 3x3 gradient grid, edge colors, center color, and quantized dominant
    /// swatch from an RGBA8 image buffer in O(sample_points) bounded time.
    pub fn from_rgba8(pixels: &[u8], width: u32, height: u32) -> Self {
        let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width == 0 || height == 0 || pixels.len() < expected {
            return Self::neutral(width.max(1), height.max(1));
        }

        let w = width as usize;
        let h = height as usize;
        let mut grid_3x3 = [[0u8; 4]; 9];
        let mut has_transparency = false;

        // 4x4x4 quantized RGB histogram (64 buckets) for dominant color detection.
        let mut bucket_counts = [0u32; 64];
        let mut bucket_sums = [[0u64; 4]; 64];

        for gy in 0..3usize {
            let y0 = (gy * h) / 3;
            let y1 = (((gy + 1) * h) / 3).max(y0 + 1).min(h);
            let step_y = ((y1 - y0) / 4).max(1);
            for gx in 0..3usize {
                let x0 = (gx * w) / 3;
                let x1 = (((gx + 1) * w) / 3).max(x0 + 1).min(w);
                let step_x = ((x1 - x0) / 4).max(1);

                let mut sr = 0u64;
                let mut sg = 0u64;
                let mut sb = 0u64;
                let mut sa = 0u64;
                let mut cnt = 0u64;

                let mut y = y0;
                while y < y1 {
                    let row = y * w * 4;
                    let mut x = x0;
                    while x < x1 {
                        let i = row + x * 4;
                        let r = pixels[i];
                        let g = pixels[i + 1];
                        let b = pixels[i + 2];
                        let a = pixels[i + 3];
                        if a < 250 {
                            has_transparency = true;
                        }
                        sr += u64::from(r);
                        sg += u64::from(g);
                        sb += u64::from(b);
                        sa += u64::from(a);
                        cnt += 1;

                        let bucket = (((r >> 6) as usize) << 4)
                            | (((g >> 6) as usize) << 2)
                            | ((b >> 6) as usize);
                        bucket_counts[bucket] += 1;
                        bucket_sums[bucket][0] += u64::from(r);
                        bucket_sums[bucket][1] += u64::from(g);
                        bucket_sums[bucket][2] += u64::from(b);
                        bucket_sums[bucket][3] += u64::from(a);

                        x += step_x;
                    }
                    y += step_y;
                }

                let cell = sr.checked_div(cnt).map_or([128, 128, 128, 255], |r| {
                    [r as u8, (sg / cnt) as u8, (sb / cnt) as u8, (sa / cnt) as u8]
                });
                grid_3x3[gy * 3 + gx] = cell;
            }
        }

        let dominant_rgba = bucket_counts
            .iter()
            .enumerate()
            .max_by_key(|&(_, &c)| c)
            .and_then(|(idx, &cnt)| {
                if cnt == 0 {
                    None
                } else {
                    let c = u64::from(cnt);
                    Some([
                        (bucket_sums[idx][0] / c) as u8,
                        (bucket_sums[idx][1] / c) as u8,
                        (bucket_sums[idx][2] / c) as u8,
                        (bucket_sums[idx][3] / c) as u8,
                    ])
                }
            })
            .unwrap_or(grid_3x3[4]);

        let edge_top_rgba = avg_rgba_triad([grid_3x3[0], grid_3x3[1], grid_3x3[2]]);
        let edge_bottom_rgba = avg_rgba_triad([grid_3x3[6], grid_3x3[7], grid_3x3[8]]);
        let edge_left_rgba = avg_rgba_triad([grid_3x3[0], grid_3x3[3], grid_3x3[6]]);
        let edge_right_rgba = avg_rgba_triad([grid_3x3[2], grid_3x3[5], grid_3x3[8]]);
        let center_rgba = grid_3x3[4];

        let luma_average = ((u32::from(dominant_rgba[0]) * 299
            + u32::from(dominant_rgba[1]) * 587
            + u32::from(dominant_rgba[2]) * 114)
            / 1000) as u8;

        Self {
            dominant_rgba,
            edge_top_rgba,
            edge_bottom_rgba,
            edge_left_rgba,
            edge_right_rgba,
            center_rgba,
            grid_3x3_rgba: grid_3x3,
            css_aspect_ratio: width as f32 / height as f32,
            intrinsic_width: width,
            intrinsic_height: height,
            has_transparency,
            luma_average,
            is_dark_dominant: luma_average < 110,
            source: PlaceholderSource::SampledPixels,
        }
    }

    /// Generates an instant aspect-ratio-preserving placeholder solely from a sniffed header
    /// before pixels are decoded (prevents Cumulative Layout Shift / CLS).
    pub fn from_header_only(header: &SniffedImageHeader) -> Self {
        let w = header.oriented_width.max(1);
        let h = header.oriented_height.max(1);
        let base_rgb = match header.color_space_hint {
            ColorSpaceHint::DisplayP3 => [42u8, 48, 56],
            ColorSpaceHint::Grayscale => [118, 118, 118],
            ColorSpaceHint::Cmyk => [64, 58, 54],
            _ => [226, 230, 236],
        };
        let alpha = if header.has_alpha { 220 } else { 255 };
        let top = [
            base_rgb[0].saturating_add(8),
            base_rgb[1].saturating_add(8),
            base_rgb[2].saturating_add(8),
            alpha,
        ];
        let bot = [
            base_rgb[0].saturating_sub(12),
            base_rgb[1].saturating_sub(12),
            base_rgb[2].saturating_sub(12),
            alpha,
        ];
        let mid = [base_rgb[0], base_rgb[1], base_rgb[2], alpha];
        let grid = [top, top, top, mid, mid, mid, bot, bot, bot];
        let luma = ((u32::from(base_rgb[0]) * 299
            + u32::from(base_rgb[1]) * 587
            + u32::from(base_rgb[2]) * 114)
            / 1000) as u8;

        Self {
            dominant_rgba: mid,
            edge_top_rgba: top,
            edge_bottom_rgba: bot,
            edge_left_rgba: mid,
            edge_right_rgba: mid,
            center_rgba: mid,
            grid_3x3_rgba: grid,
            css_aspect_ratio: w as f32 / h as f32,
            intrinsic_width: w,
            intrinsic_height: h,
            has_transparency: header.has_alpha,
            luma_average: luma,
            is_dark_dominant: luma < 110,
            source: PlaceholderSource::HeaderFallback,
        }
    }

    /// Creates a neutral gray placeholder for unrecoverable corrupt payloads.
    pub fn neutral(width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let c = [210u8, 214, 220, 255];
        Self {
            dominant_rgba: c,
            edge_top_rgba: c,
            edge_bottom_rgba: c,
            edge_left_rgba: c,
            edge_right_rgba: c,
            center_rgba: c,
            grid_3x3_rgba: [c; 9],
            css_aspect_ratio: w as f32 / h as f32,
            intrinsic_width: w,
            intrinsic_height: h,
            has_transparency: false,
            luma_average: 213,
            is_dark_dominant: false,
            source: PlaceholderSource::NeutralFallback,
        }
    }

    /// Renders the 3x3 swatch grid into a smooth bilinearly-interpolated RGBA8 preview.
    pub fn to_tiny_rgba_preview(&self, out_w: u32, out_h: u32) -> Vec<u8> {
        let w = out_w.max(1) as usize;
        let h = out_h.max(1) as usize;
        let mut out = vec![0u8; w * h * 4];

        for y in 0..h {
            let fy = if h == 1 {
                1.0
            } else {
                (y as f32 / (h - 1) as f32) * 2.0
            };
            let y0 = (fy.floor() as usize).min(1);
            let y1 = y0 + 1;
            let ty = (fy - y0 as f32).clamp(0.0, 1.0);

            for x in 0..w {
                let fx = if w == 1 {
                    1.0
                } else {
                    (x as f32 / (w - 1) as f32) * 2.0
                };
                let x0 = (fx.floor() as usize).min(1);
                let x1 = x0 + 1;
                let tx = (fx - x0 as f32).clamp(0.0, 1.0);

                let c00 = self.grid_3x3_rgba[y0 * 3 + x0];
                let c10 = self.grid_3x3_rgba[y0 * 3 + x1];
                let c01 = self.grid_3x3_rgba[y1 * 3 + x0];
                let c11 = self.grid_3x3_rgba[y1 * 3 + x1];

                let di = (y * w + x) * 4;
                for ch in 0..4 {
                    let top = c00[ch] as f32 * (1.0 - tx) + c10[ch] as f32 * tx;
                    let bot = c01[ch] as f32 * (1.0 - tx) + c11[ch] as f32 * tx;
                    out[di + ch] = (top * (1.0 - ty) + bot * ty)
                        .round()
                        .clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }

    /// Formats a lightweight CSS `linear-gradient(...)` string for instant DOM paint.
    pub fn to_css_linear_gradient(&self) -> String {
        let [tr, tg, tb, _] = self.edge_top_rgba;
        let [mr, mg, mb, _] = self.center_rgba;
        let [br, bg, bb, _] = self.edge_bottom_rgba;
        format!(
            "linear-gradient(180deg, rgb({tr},{tg},{tb}) 0%, rgb({mr},{mg},{mb}) 50%, rgb({br},{bg},{bb}) 100%)"
        )
    }
}

#[inline]
fn avg_rgba_triad(cells: [[u8; 4]; 3]) -> [u8; 4] {
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let sum = u16::from(cells[0][ch]) + u16::from(cells[1][ch]) + u16::from(cells[2][ch]);
        out[ch] = ((sum + 1) / 3) as u8;
    }
    out
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. Memory-Bounded Safe Decode & Animated Frame Preparation Wrappers
// ─────────────────────────────────────────────────────────────────────────────

/// Options controlling [`safe_decode_bounded`] and [`safe_prepare_animated_frames`].
#[derive(Debug, Clone, PartialEq)]
pub struct SafeDecodeOptions {
    pub sniff_options: SniffOptions,
    pub display: TargetDisplaySpec,
    pub kernel: RgbaDownscaleKernel,
    pub apply_exif_orientation: bool,
    pub generate_placeholder: bool,
    pub allow_corrupt_recovery: bool,
    pub fallback_to_swatch_on_decode_error: bool,
}

impl Default for SafeDecodeOptions {
    fn default() -> Self {
        Self {
            sniff_options: SniffOptions::default(),
            display: TargetDisplaySpec::default(),
            kernel: RgbaDownscaleKernel::default(),
            apply_exif_orientation: true,
            generate_placeholder: true,
            allow_corrupt_recovery: true,
            fallback_to_swatch_on_decode_error: false,
        }
    }
}

/// Output of [`safe_decode_bounded`].
#[derive(Debug, Clone, PartialEq)]
pub struct SafeDecodedStaticResult {
    pub image: DecodedImage,
    pub header: SniffedImageHeader,
    pub plan: TargetDecodePlan,
    pub placeholder: DomPlaceholderSwatch,
    pub was_downscaled: bool,
    pub was_oriented: bool,
    pub was_corrupt_recovered: bool,
    pub memory_saved_bytes: u64,
}

/// Single budgeted frame produced by [`safe_prepare_animated_frames`].
#[derive(Debug, Clone, PartialEq)]
pub struct SafeAnimatedFrame {
    pub index: usize,
    pub source_frame_index: usize,
    pub image: DecodedImage,
    pub duration_ms: u32,
    pub byte_size: usize,
}

/// Output of [`safe_prepare_animated_frames`].
#[derive(Debug, Clone, PartialEq)]
pub struct SafeAnimatedImageResult {
    pub loop_count: u16,
    pub frames: Vec<SafeAnimatedFrame>,
    pub header: SniffedImageHeader,
    pub plan: TargetDecodePlan,
    pub placeholder: DomPlaceholderSwatch,
    pub total_frame_bytes: usize,
    pub original_frame_count: usize,
    pub kept_frame_count: usize,
    pub decimation_stride: usize,
    pub downgraded_to_static: bool,
    pub memory_saved_bytes: u64,
}

/// Errors returned by bounded safe image decoding.
#[derive(Debug, Clone, PartialEq)]
pub enum SafeDecodeError {
    HeaderError(HeaderSniffError),
    BudgetRejected {
        reason: DecodeRejectionReason,
        header: Box<SniffedImageHeader>,
        plan: Box<TargetDecodePlan>,
    },
    CodecFailed {
        message: String,
        header: Option<Box<SniffedImageHeader>>,
        fallback_placeholder: Option<DomPlaceholderSwatch>,
    },
    DownscaleFailed(String),
}

impl fmt::Display for SafeDecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeaderError(e) => write!(f, "header sniff failed: {e}"),
            Self::BudgetRejected { reason, .. } => write!(f, "memory budget rejected decode: {reason}"),
            Self::CodecFailed { message, .. } => write!(f, "codec decode failed: {message}"),
            Self::DownscaleFailed(msg) => write!(f, "downscale failed: {msg}"),
        }
    }
}

impl std::error::Error for SafeDecodeError {}

/// How the decode functions reach the memory governor: borrowed outright, or through a
/// mutex locked only for each short bookkeeping step.
trait GovernorAccess {
    fn with<R>(&mut self, f: impl FnOnce(&mut TabImageMemoryGovernor) -> R) -> R;
}

struct ExclusiveGovernor<'a>(&'a mut TabImageMemoryGovernor);

impl GovernorAccess for ExclusiveGovernor<'_> {
    fn with<R>(&mut self, f: impl FnOnce(&mut TabImageMemoryGovernor) -> R) -> R {
        f(self.0)
    }
}

struct SharedGovernor<'a>(&'a std::sync::Mutex<TabImageMemoryGovernor>);

impl GovernorAccess for SharedGovernor<'_> {
    fn with<R>(&mut self, f: impl FnOnce(&mut TabImageMemoryGovernor) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

/// Decodes a static image under strict memory governance:
/// 1. Zero-alloc header sniff (`sniff_image_header_with_options`)
/// 2. Pre-decode bomb / budget plan (`TabImageMemoryGovernor::plan_decode`)
/// 3. LRU eviction if needed (`evict_for_bytes`)
/// 4. Safe decode (`crate::image::decode_image` / `crate::codec::decode`) with optional
///    corrupt-container structural repair
/// 5. EXIF orientation normalization + immediate display-size downscaling
/// 6. Dominant-color placeholder swatch extraction + governor commit.
pub fn safe_decode_bounded(
    bytes: &[u8],
    governor: &mut TabImageMemoryGovernor,
    options: &SafeDecodeOptions,
) -> Result<SafeDecodedStaticResult, SafeDecodeError> {
    decode_bounded_in(bytes, &mut ExclusiveGovernor(governor), options)
}

fn decode_bounded_in(
    bytes: &[u8],
    governor: &mut impl GovernorAccess,
    options: &SafeDecodeOptions,
) -> Result<SafeDecodedStaticResult, SafeDecodeError> {
    let header = sniff_image_header_with_options(bytes, &options.sniff_options)
        .map_err(SafeDecodeError::HeaderError)?;

    // Planning and eviction happen under one hold of the governor; the decode itself
    // does not hold it, so several images decode at once.
    let (plan, rejection) = governor.with(|governor| {
        let plan = governor.plan_decode(&header, &options.display);
        if plan.should_reject_before_decode {
            let reason = plan
                .rejection_reason
                .unwrap_or(DecodeRejectionReason::ExceedsAbsolutePixelLimit);
            governor.record_error(reason.to_string());
            return (plan, Some(reason));
        }
        if plan.eviction_bytes_needed > 0 {
            let evict_report = governor.evict_for_bytes(
                plan.eviction_bytes_needed,
                Some(options.display.tab_id),
            );
            if !evict_report.target_satisfied
                && governor.live_global_bytes().saturating_add(plan.estimated_output_bytes)
                    > governor.config().global_budget_bytes
                && governor.pressure_level() == MemoryPressureLevel::EmergencyEvict
            {
                return (plan, Some(DecodeRejectionReason::ExceedsGlobalMemoryBudgetAfterEviction));
            }
        }
        (plan, None)
    });
    if let Some(reason) = rejection {
        return Err(SafeDecodeError::BudgetRejected {
            reason,
            header: Box::new(header),
            plan: Box::new(plan),
        });
    }

    let mut was_corrupt_recovered = false;
    let pre_repaired = if options.allow_corrupt_recovery
        && has_recoverable_trailer_or_header_defect(bytes, &header)
    {
        let rep = recover_corrupt_image_bytes(bytes);
        if rep.salvageable && !rep.actions.contains(&CorruptRecoveryAction::NoRepairNeeded) {
            Some(rep)
        } else {
            None
        }
    } else {
        None
    };
    let decode_input = pre_repaired
        .as_ref()
        .map_or(bytes, |r| r.recovered_bytes.as_slice());
    // The planned size in the file's own (unrotated) axes, for a reduced JPEG decode.
    let rotates = options.apply_exif_orientation && header.exif_orientation.is_some_and(|o| o.swaps_axes());
    let target = if rotates { (plan.target_height, plan.target_width) } else { (plan.target_width, plan.target_height) };
    let decoded_raw = match decode_with_bounded_pixels_to(decode_input, &header, plan.max_decode_pixels, Some(target)) {
        Ok(img) => {
            if pre_repaired.is_some() {
                was_corrupt_recovered = true;
            }
            img
        }
        Err(first_err) => {
            if options.allow_corrupt_recovery {
                let repair = recover_corrupt_image_bytes(bytes);
                if repair.salvageable && !repair.actions.contains(&CorruptRecoveryAction::NoRepairNeeded) {
                    if let Ok(img) = decode_with_bounded_pixels(
                        &repair.recovered_bytes,
                        &header,
                        plan.max_decode_pixels,
                    ) {
                        was_corrupt_recovered = true;
                        img
                    } else if options.fallback_to_swatch_on_decode_error {
                        was_corrupt_recovered = true;
                        let mut swatch = DomPlaceholderSwatch::from_header_only(&header);
                        swatch.source = PlaceholderSource::CorruptRecoveryPalette;
                        build_corrupt_fallback_image(&swatch, plan.target_width, plan.target_height)
                    } else {
                        let placeholder = DomPlaceholderSwatch::from_header_only(&header);
                        governor.with(|g| g.record_error(first_err.to_string()));
                        return Err(SafeDecodeError::CodecFailed {
                            message: first_err.to_string(),
                            header: Some(Box::new(header)),
                            fallback_placeholder: Some(placeholder),
                        });
                    }
                } else if options.fallback_to_swatch_on_decode_error {
                    was_corrupt_recovered = true;
                    let mut swatch = DomPlaceholderSwatch::from_header_only(&header);
                    swatch.source = PlaceholderSource::CorruptRecoveryPalette;
                    build_corrupt_fallback_image(&swatch, plan.target_width, plan.target_height)
                } else {
                    let placeholder = DomPlaceholderSwatch::from_header_only(&header);
                    governor.with(|g| g.record_error(first_err.to_string()));
                    return Err(SafeDecodeError::CodecFailed {
                        message: first_err.to_string(),
                        header: Some(Box::new(header)),
                        fallback_placeholder: Some(placeholder),
                    });
                }
            } else {
                let placeholder = DomPlaceholderSwatch::from_header_only(&header);
                governor.with(|g| g.record_error(first_err.to_string()));
                return Err(SafeDecodeError::CodecFailed {
                    message: first_err.to_string(),
                    header: Some(Box::new(header)),
                    fallback_placeholder: Some(placeholder),
                });
            }
        }
    };

    // Normalize EXIF orientation when present and enabled.
    let (oriented_img, was_oriented) = if options.apply_exif_orientation
        && let Some(orient) = header.exif_orientation
        && !orient.is_identity()
    {
        let (ow, oh, px) = apply_exif_orientation_rgba8(
            &decoded_raw.rgba_pixels,
            decoded_raw.width,
            decoded_raw.height,
            orient,
        );
        // A reduced decode carries the file's real size as its natural size; rotate that too.
        let (nw, nh) = decoded_raw.natural_size();
        let (nw, nh) = if orient.swaps_axes() { (nh, nw) } else { (nw, nh) };
        let mut img = DecodedImage::new(ow, oh, px).with_natural(nw, nh);
        img.exif = Some(orient);
        (img, true)
    } else {
        (decoded_raw, false)
    };

    let mut kernel = options.kernel;
    if kernel.kind == DownscaleKernelKind::Box2xTo16x
        && plan.recommended_kernel != DownscaleKernelKind::Box2xTo16x
    {
        kernel.kind = plan.recommended_kernel;
    }

    let (final_img, was_downscaled) =
        if oriented_img.width > plan.target_width || oriented_img.height > plan.target_height {
            let scaled_px = kernel
                .downscale_rgba8(
                    &oriented_img.rgba_pixels,
                    oriented_img.width,
                    oriented_img.height,
                    plan.target_width,
                    plan.target_height,
                )
                .map_err(SafeDecodeError::DownscaleFailed)?;
            let (nat_w, nat_h) = oriented_img.natural_size();
            let mut img = DecodedImage::new(plan.target_width, plan.target_height, scaled_px)
                .with_natural(nat_w, nat_h);
            img.exif = oriented_img.exif;
            (img, true)
        } else {
            (oriented_img, false)
        };

    let placeholder = if options.generate_placeholder {
        DomPlaceholderSwatch::from_rgba8(&final_img.rgba_pixels, final_img.width, final_img.height)
    } else {
        DomPlaceholderSwatch::from_header_only(&header)
    };

    let raw_bytes = header.estimated_rgba8_bytes;
    let memory_saved_bytes = raw_bytes.saturating_sub(final_img.rgba_pixels.len() as u64);

    governor.with(|g| {
        g.commit_decoded_static(&options.display, &header, &final_img, memory_saved_bytes, was_corrupt_recovered);
    });

    Ok(SafeDecodedStaticResult {
        image: final_img,
        header,
        plan,
        placeholder,
        was_downscaled,
        was_oriented,
        was_corrupt_recovered,
        memory_saved_bytes,
    })
}

fn decode_with_bounded_pixels(
    bytes: &[u8],
    header: &SniffedImageHeader,
    max_pixels: usize,
) -> Result<DecodedImage, ImageError> {
    decode_with_bounded_pixels_to(bytes, header, max_pixels, None)
}

/// The largest JPEG reduction (1/2, 1/4, 1/8) that keeps the decode at 90% or more of the
/// planned size on both axes, or 1. The plan already allows twice the viewport, so a
/// decode a few percent under it is never visible; requiring the full size would rule
/// out halving the most common camera size (4032 x 3024 against a 2048 cap).
fn jpeg_reduction(width: u32, height: u32, target: (u32, u32)) -> u32 {
    let (tw, th) = (u64::from(target.0.max(1)), u64::from(target.1.max(1)));
    [8u32, 4, 2]
        .into_iter()
        .find(|&d| {
            let (sw, sh) = (u64::from(width.div_ceil(d)), u64::from(height.div_ceil(d)));
            sw * 10 >= tw * 9 && sh * 10 >= th * 9
        })
        .unwrap_or(1)
}

/// [`decode_with_bounded_pixels`] that may decode a JPEG reduced (see [`jpeg_reduction`])
/// towards `target`, the planned size in the file's own axes. A reduced image keeps the
/// file's size as its natural size.
fn decode_with_bounded_pixels_to(
    bytes: &[u8],
    header: &SniffedImageHeader,
    max_pixels: usize,
    target: Option<(u32, u32)>,
) -> Result<DecodedImage, ImageError> {
    if header.format == ImageContainerFormat::Jpeg
        && let Some(target) = target
    {
        let d = jpeg_reduction(header.width, header.height, target);
        if d > 1
            && let Some(img) = codec::jpeg::decode_reduced(bytes, max_pixels, d)
        {
            return Ok(DecodedImage::new(img.width, img.height, img.pixels).with_natural(header.width as f32, header.height as f32));
        }
    }
    if header.format == ImageContainerFormat::Svg || svg::is_svg_bytes(bytes) {
        return svg::decode_svg(bytes);
    }
    if let Some(res) = codec::decode(bytes, max_pixels) {
        let raw = res.map_err(|e| ImageError::DecodeFailed(e.0))?;
        return Ok(DecodedImage::new(raw.width, raw.height, raw.pixels));
    }
    image::decode_image(bytes)
}

/// Decodes and budgets an animated image (`GIF`, `APNG`, `WebP`) under strict frame-byte
/// caps, frame-stride decimation, display-size downscaling, and >= 16 ms delay clamping.
pub fn safe_prepare_animated_frames(
    bytes: &[u8],
    governor: &mut TabImageMemoryGovernor,
    options: &SafeDecodeOptions,
) -> Result<SafeAnimatedImageResult, SafeDecodeError> {
    prepare_animated_frames_in(bytes, &mut ExclusiveGovernor(governor), options)
}

fn prepare_animated_frames_in(
    bytes: &[u8],
    governor: &mut impl GovernorAccess,
    options: &SafeDecodeOptions,
) -> Result<SafeAnimatedImageResult, SafeDecodeError> {
    let header = sniff_image_header_with_options(bytes, &options.sniff_options)
        .map_err(SafeDecodeError::HeaderError)?;

    let mut anim_display = options.display;
    anim_display.is_animated_requested = true;
    let (plan, config) = governor.with(|governor| {
        let plan = governor.plan_decode(&header, &anim_display);
        if !plan.should_reject_before_decode && plan.eviction_bytes_needed > 0 {
            let _ = governor.evict_for_bytes(plan.eviction_bytes_needed, Some(options.display.tab_id));
        }
        (plan, *governor.config())
    });

    if plan.should_reject_before_decode {
        let reason = plan
            .rejection_reason
            .unwrap_or(DecodeRejectionReason::ExceedsAbsolutePixelLimit);
        return Err(SafeDecodeError::BudgetRejected {
            reason,
            header: Box::new(header),
            plan: Box::new(plan),
        });
    }

    let decision = plan.animation_plan.unwrap_or(AnimationBudgetDecision {
        allow_animation: true,
        max_frames_to_keep: config.max_animated_frames,
        frame_stride: 1,
        effective_min_delay_ms: config.min_frame_delay_ms,
        max_frame_bytes: plan.estimated_output_bytes,
        max_total_animation_bytes: config.max_animated_total_bytes,
        downgrade_to_static: false,
        reason: AnimationCapReason::WithinBudget,
    });

    if decision.downgrade_to_static || !header.is_animated {
        let static_res = decode_bounded_in(bytes, governor, options)?;
        let byte_size = static_res.image.rgba_pixels.len();
        let original_count = header.frame_count_hint.unwrap_or(1).max(1) as usize;
        let est_full_total = header
            .estimated_rgba8_bytes
            .saturating_mul(original_count as u64);
        let saved = est_full_total.saturating_sub(byte_size as u64);
        return Ok(SafeAnimatedImageResult {
            loop_count: header.loop_count_hint.unwrap_or(0),
            frames: vec![SafeAnimatedFrame {
                index: 0,
                source_frame_index: 0,
                image: static_res.image,
                duration_ms: 0,
                byte_size,
            }],
            header,
            plan,
            placeholder: static_res.placeholder,
            total_frame_bytes: byte_size,
            original_frame_count: original_count,
            kept_frame_count: 1,
            decimation_stride: original_count.max(1),
            downgraded_to_static: true,
            memory_saved_bytes: saved,
        });
    }

    let (still_fallback, maybe_anim) = image::decode_image_with_animation(bytes).map_err(|e| {
        SafeDecodeError::CodecFailed {
            message: e.to_string(),
            header: Some(Box::new(header.clone())),
            fallback_placeholder: Some(DomPlaceholderSwatch::from_header_only(&header)),
        }
    })?;

    let (loop_count, raw_frames): (u16, Vec<(DecodedImage, u32)>) = match maybe_anim {
        Some(anim) if !anim.frames.is_empty() => (
            anim.loop_count,
            anim.frames
                .into_iter()
                .map(|f| (f.image, f.duration_ms))
                .collect(),
        ),
        _ => (0, vec![(still_fallback, 0)]),
    };

    let original_frame_count = raw_frames.len();
    let est_raw_total_bytes: u64 = raw_frames
        .iter()
        .map(|(img, _)| img.rgba_pixels.len() as u64)
        .sum();

    // Compute dynamic stride if actual decoded frame count exceeds budget capacity.
    let per_frame_target_bytes = (plan.target_width as usize)
        .saturating_mul(plan.target_height as usize)
        .saturating_mul(4)
        .max(1);
    let max_frames_fit = (decision.max_total_animation_bytes / per_frame_target_bytes)
        .max(1)
        .min(decision.max_frames_to_keep);
    let stride = if original_frame_count > max_frames_fit {
        original_frame_count.div_ceil(max_frames_fit).max(decision.frame_stride)
    } else {
        decision.frame_stride.max(1)
    };

    let mut budgeted_frames = Vec::with_capacity(max_frames_fit.min(original_frame_count));
    let mut cumulative_bytes = 0usize;
    let mut accumulated_skip_delay = 0u32;

    for (src_idx, (frame_img, raw_dur)) in raw_frames.into_iter().enumerate() {
        let clamped_dur = if original_frame_count > 1 {
            raw_dur.max(decision.effective_min_delay_ms)
        } else {
            raw_dur
        };

        if src_idx % stride != 0 {
            accumulated_skip_delay = accumulated_skip_delay.saturating_add(clamped_dur);
            continue;
        }

        let scaled_img = if frame_img.width > plan.target_width
            || frame_img.height > plan.target_height
        {
            let px = options
                .kernel
                .downscale_rgba8(
                    &frame_img.rgba_pixels,
                    frame_img.width,
                    frame_img.height,
                    plan.target_width,
                    plan.target_height,
                )
                .map_err(SafeDecodeError::DownscaleFailed)?;
            let (nw, nh) = frame_img.natural_size();
            DecodedImage::new(plan.target_width, plan.target_height, px).with_natural(nw, nh)
        } else {
            frame_img
        };

        let frame_bytes = scaled_img.rgba_pixels.len();
        if !budgeted_frames.is_empty()
            && (budgeted_frames.len() >= max_frames_fit
                || cumulative_bytes.saturating_add(frame_bytes)
                    > decision.max_total_animation_bytes)
        {
            break;
        }

        let effective_dur = clamped_dur.saturating_add(accumulated_skip_delay);
        accumulated_skip_delay = 0;

        cumulative_bytes = cumulative_bytes.saturating_add(frame_bytes);
        budgeted_frames.push(SafeAnimatedFrame {
            index: budgeted_frames.len(),
            source_frame_index: src_idx,
            image: scaled_img,
            duration_ms: effective_dur,
            byte_size: frame_bytes,
        });
    }

    let placeholder = budgeted_frames
        .first()
        .map(|f| {
            DomPlaceholderSwatch::from_rgba8(
                &f.image.rgba_pixels,
                f.image.width,
                f.image.height,
            )
        })
        .unwrap_or_else(|| DomPlaceholderSwatch::from_header_only(&header));

    let kept_frame_count = budgeted_frames.len();
    let memory_saved_bytes = est_raw_total_bytes.saturating_sub(cumulative_bytes as u64);

    let result = SafeAnimatedImageResult {
        loop_count,
        frames: budgeted_frames,
        header,
        plan,
        placeholder,
        total_frame_bytes: cumulative_bytes,
        original_frame_count,
        kept_frame_count,
        decimation_stride: stride,
        downgraded_to_static: kept_frame_count <= 1 && original_frame_count > 1,
        memory_saved_bytes,
    };

    governor.with(|g| g.commit_decoded_animated(&anim_display, &result));
    Ok(result)
}

/// Convenience wrapper matching `crate::image::decode_image_with_animation`, returning a
/// bounded still [`DecodedImage`] plus an optional budgeted [`AnimatedImage`].
pub fn safe_decode_with_animation_bounded(
    bytes: &[u8],
    governor: &mut TabImageMemoryGovernor,
    options: &SafeDecodeOptions,
) -> Result<(DecodedImage, Option<AnimatedImage>), SafeDecodeError> {
    decode_with_animation_in(bytes, &mut ExclusiveGovernor(governor), options)
}

/// [`safe_decode_with_animation_bounded`] against a governor shared between threads: the
/// lock is held only while planning, evicting and recording, never while decoding, so a
/// page's images decode in parallel.
pub fn safe_decode_with_animation_shared(
    bytes: &[u8],
    governor: &std::sync::Mutex<TabImageMemoryGovernor>,
    options: &SafeDecodeOptions,
) -> Result<(DecodedImage, Option<AnimatedImage>), SafeDecodeError> {
    decode_with_animation_in(bytes, &mut SharedGovernor(governor), options)
}

fn decode_with_animation_in(
    bytes: &[u8],
    governor: &mut impl GovernorAccess,
    options: &SafeDecodeOptions,
) -> Result<(DecodedImage, Option<AnimatedImage>), SafeDecodeError> {
    let header = sniff_image_header_with_options(bytes, &options.sniff_options)
        .map_err(SafeDecodeError::HeaderError)?;
    if header.is_animated && options.display.is_animated_requested {
        let anim_res = prepare_animated_frames_in(bytes, governor, options)?;
        if anim_res.frames.len() > 1 {
            let still = anim_res.frames[0].image.clone();
            let frames = anim_res
                .frames
                .into_iter()
                .map(|f| image::AnimatedFrame {
                    image: f.image,
                    duration_ms: f.duration_ms,
                })
                .collect();
            return Ok((
                still,
                Some(AnimatedImage {
                    loop_count: anim_res.loop_count,
                    frames,
                }),
            ));
        }
        if let Some(first) = anim_res.frames.into_iter().next() {
            return Ok((first.image, None));
        }
    }
    let static_res = decode_bounded_in(bytes, governor, options)?;
    Ok((static_res.image, None))
}

fn has_recoverable_trailer_or_header_defect(bytes: &[u8], header: &SniffedImageHeader) -> bool {
    if header.warnings.iter().any(|w| {
        matches!(
            w,
            SniffWarning::TruncatedHeader | SniffWarning::CorruptChunkLength
        )
    }) {
        return true;
    }
    match header.format {
        ImageContainerFormat::Png => {
            bytes.len() > 8 && !bytes.windows(4).any(|w| w == b"IEND")
        }
        ImageContainerFormat::Jpeg => {
            bytes.len() > 4 && !bytes.ends_with(&[0xFF, 0xD9])
        }
        ImageContainerFormat::Gif87a | ImageContainerFormat::Gif89a => {
            bytes.len() > 13 && bytes.last().copied() != Some(0x3B)
        }
        _ => false,
    }
}

#[cfg(test)]
mod reduction_tests {
    use super::jpeg_reduction;

    #[test]
    fn reduction_keeps_at_least_ninety_percent_of_the_plan() {
        // A 12 MP camera photo against the phone plan (2048 cap): half size, 2016x1512.
        assert_eq!(jpeg_reduction(4032, 3024, (2048, 1536)), 2);
        // 48 MP: a quarter (2000x1500).
        assert_eq!(jpeg_reduction(8000, 6000, (2048, 1536)), 4);
        // Shown at its own size: no reduction.
        assert_eq!(jpeg_reduction(1920, 1080, (1920, 1080)), 1);
        // Thumbnails of huge images go to an eighth.
        assert_eq!(jpeg_reduction(4000, 3000, (300, 225)), 8);
    }
}
