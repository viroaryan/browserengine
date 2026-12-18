//! Pure-Rust ISO-BMFF / HEIF / AVIF Container Parser & YCbCr-to-RGBA8 Color Pipeline (`#![forbid(unsafe_code)]`).
//!
//! Implements:
//! - **ISO/IEC 14496-12 (ISO-BMFF) & ISO/IEC 23008-12 (HEIF) & AVIF v1.1** container parsing:
//!   - `ftyp` brand detection (`avif`, `avis`, `mif1`, `msf1`, `miaf`, `MA1B`, `MA1A`)
//!   - `meta` container (`hdlr`, `pitm` v0/v1, `iinf`/`infe` v2/v3, `iref` v0/v1 `auxl`/`dimg`/`thmb`/`cdsc`,
//!     `iloc` v0/v1/v2 with construction methods 0/1/2 and multi-extent resolution, `idat`)
//!   - `iprp` -> `ipco` + `ipma` (v0/v1, 7-bit & 15-bit property indices, essential flag)
//!   - Item properties: `ispe`, `av1C`, `colr` (`nclx`, `rICC`, `prof`), `pixi`, `auxC`, `irot`, `imir`, `clap`, `pasp`
//!   - `grid` derived image descriptor parsing
//!   - `moov`/`mvhd`/`trak`/`tkhd`/`mdia`/`mdhd`/`minf`/`stbl` (`stsd`, `stts`, `stsz`, `stco`/`co64`,
//!     `stsc`, `stss`, `ctts`) animated `avis` frame index extraction
//! - **Full YCbCr -> RGBA8 Color Matrix & Chroma Upsampling Pipeline**:
//!   - BT.601, BT.709, BT.2020, Identity (GBR), and YCgCo matrices (CICP ITU-T H.273)
//!   - Studio/Limited range and Full range for **8-bit, 10-bit, and 12-bit** bit depths
//!   - **4:4:4, 4:2:2, 4:2:0** (with Vertical & Colocated chroma sample positioning) and **4:0:0** monochrome
//!   - Auxiliary alpha plane composition (straight & premultiplied) and `clap` / `irot` / `imir` transforms
//! - **Spec-Compliant `AvifBuilder`** for constructing valid AVIF & animated `avis` streams.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt;

// ─────────────────────────────────────────────────────────────────────────────
// 1. Core Types & Error Definitions
// ─────────────────────────────────────────────────────────────────────────────

/// Four-character ISO-BMFF box or brand identifier.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCC(pub [u8; 4]);

impl FourCC {
    pub const FTYP: Self = Self(*b"ftyp");
    pub const META: Self = Self(*b"meta");
    pub const HDLR: Self = Self(*b"hdlr");
    pub const PITM: Self = Self(*b"pitm");
    pub const IINF: Self = Self(*b"iinf");
    pub const INFE: Self = Self(*b"infe");
    pub const IREF: Self = Self(*b"iref");
    pub const ILOC: Self = Self(*b"iloc");
    pub const IDAT: Self = Self(*b"idat");
    pub const IPRP: Self = Self(*b"iprp");
    pub const IPCO: Self = Self(*b"ipco");
    pub const IPMA: Self = Self(*b"ipma");
    pub const MDAT: Self = Self(*b"mdat");
    pub const MOOV: Self = Self(*b"moov");
    pub const MVHD: Self = Self(*b"mvhd");
    pub const TRAK: Self = Self(*b"trak");
    pub const TKHD: Self = Self(*b"tkhd");
    pub const MDIA: Self = Self(*b"mdia");
    pub const MDHD: Self = Self(*b"mdhd");
    pub const MINF: Self = Self(*b"minf");
    pub const STBL: Self = Self(*b"stbl");
    pub const STSD: Self = Self(*b"stsd");
    pub const STTS: Self = Self(*b"stts");
    pub const CTTS: Self = Self(*b"ctts");
    pub const STSZ: Self = Self(*b"stsz");
    pub const STCO: Self = Self(*b"stco");
    pub const CO64: Self = Self(*b"co64");
    pub const STSC: Self = Self(*b"stsc");
    pub const STSS: Self = Self(*b"stss");
    pub const ISPE: Self = Self(*b"ispe");
    pub const AV1C: Self = Self(*b"av1C");
    pub const COLR: Self = Self(*b"colr");
    pub const PIXI: Self = Self(*b"pixi");
    pub const AUXC: Self = Self(*b"auxC");
    pub const IROT: Self = Self(*b"irot");
    pub const IMIR: Self = Self(*b"imir");
    pub const CLAP: Self = Self(*b"clap");
    pub const PASP: Self = Self(*b"pasp");
    pub const AUXL: Self = Self(*b"auxl");
    pub const DIMG: Self = Self(*b"dimg");
    pub const THMB: Self = Self(*b"thmb");
    pub const CDSC: Self = Self(*b"cdsc");
    pub const AVIF: Self = Self(*b"avif");
    pub const AVIS: Self = Self(*b"avis");
    pub const MIF1: Self = Self(*b"mif1");
    pub const MSF1: Self = Self(*b"msf1");
    pub const MIAF: Self = Self(*b"miaf");
    pub const AV01: Self = Self(*b"av01");
    pub const GRID: Self = Self(*b"grid");
    pub const NCLX: Self = Self(*b"nclx");
    pub const RICC: Self = Self(*b"rICC");
    pub const PROF: Self = Self(*b"prof");
    pub const UUID: Self = Self(*b"uuid");

    #[inline]
    pub const fn new(b: [u8; 4]) -> Self {
        Self(b)
    }

    pub fn as_str(&self) -> String {
        self.0
            .iter()
            .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' })
            .collect()
    }
}

impl fmt::Debug for FourCC {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FourCC({:?})", self.as_str())
    }
}

impl fmt::Display for FourCC {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

/// Errors produced by the AVIF/ISO-BMFF parser or YCbCr converter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AvifError {
    UnexpectedEof { context: &'static str },
    InvalidBoxSize { box_type: FourCC, size: u64 },
    InvalidBrand,
    MissingBox(FourCC),
    UnsupportedVersion { box_type: FourCC, version: u8 },
    InvalidAv1Config(&'static str),
    InvalidGrid(&'static str),
    ItemNotFound(u32),
    InvalidExtent { item_id: u32, offset: u64, length: u64 },
    InvalidYuvDimensions(&'static str),
}

impl fmt::Display for AvifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { context } => write!(f, "unexpected EOF while reading {context}"),
            Self::InvalidBoxSize { box_type, size } => {
                write!(f, "invalid box size {size} for {box_type}")
            }
            Self::InvalidBrand => write!(f, "file is not a valid AVIF/HEIF container"),
            Self::MissingBox(b) => write!(f, "missing required ISO-BMFF box `{b}`"),
            Self::UnsupportedVersion { box_type, version } => {
                write!(f, "unsupported {box_type} version {version}")
            }
            Self::InvalidAv1Config(msg) => write!(f, "invalid av1C record: {msg}"),
            Self::InvalidGrid(msg) => write!(f, "invalid grid descriptor: {msg}"),
            Self::ItemNotFound(id) => write!(f, "item {id} not found in container"),
            Self::InvalidExtent {
                item_id,
                offset,
                length,
            } => write!(
                f,
                "out-of-bounds iloc extent for item {item_id} (offset={offset}, len={length})"
            ),
            Self::InvalidYuvDimensions(msg) => write!(f, "invalid YUV frame dimensions: {msg}"),
        }
    }
}

impl std::error::Error for AvifError {}

// ─────────────────────────────────────────────────────────────────────────────
// 2. ISO-BMFF Box Reader
// ─────────────────────────────────────────────────────────────────────────────

/// Header and byte range of a single ISO-BMFF box inside a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxHeader {
    pub box_type: FourCC,
    /// Offset of the start of this box (relative to the parent slice).
    pub start: usize,
    /// Offset where the box payload begins (after size, type, optional largesize & uuid).
    pub payload_start: usize,
    /// Offset where this box ends (exclusive).
    pub end: usize,
    /// Extended 16-byte UUID if `box_type == FourCC::UUID`.
    pub uuid: Option<[u8; 16]>,
}

impl BoxHeader {
    #[inline]
    pub fn payload<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.payload_start..self.end]
    }
}

/// Iterator over sibling ISO-BMFF boxes within a byte slice.
pub struct BoxIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BoxIter<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn next_box(&mut self) -> Result<Option<BoxHeader>, AvifError> {
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        if self.pos + 8 > self.data.len() {
            return Err(AvifError::UnexpectedEof {
                context: "box header",
            });
        }
        let start = self.pos;
        let size32 = read_be_u32(self.data, start)? as u64;
        let box_type = FourCC(self.data[start + 4..start + 8].try_into().unwrap());
        let mut hdr_len = 8usize;

        let total_size: u64 = if size32 == 1 {
            if start + 16 > self.data.len() {
                return Err(AvifError::UnexpectedEof {
                    context: "64-bit largesize",
                });
            }
            hdr_len = 16;
            read_be_u64(self.data, start + 8)?
        } else if size32 == 0 {
            (self.data.len() - start) as u64
        } else {
            size32
        };

        let uuid = if box_type == FourCC::UUID {
            if start + hdr_len + 16 > self.data.len() {
                return Err(AvifError::UnexpectedEof { context: "uuid" });
            }
            let u: [u8; 16] = self.data[start + hdr_len..start + hdr_len + 16]
                .try_into()
                .unwrap();
            hdr_len += 16;
            Some(u)
        } else {
            None
        };

        if total_size < hdr_len as u64 {
            return Err(AvifError::InvalidBoxSize {
                box_type,
                size: total_size,
            });
        }
        let end = start
            .checked_add(total_size as usize)
            .ok_or(AvifError::InvalidBoxSize {
                box_type,
                size: total_size,
            })?;
        if end > self.data.len() {
            return Err(AvifError::InvalidBoxSize {
                box_type,
                size: total_size,
            });
        }

        self.pos = end;
        Ok(Some(BoxHeader {
            box_type,
            start,
            payload_start: start + hdr_len,
            end,
            uuid,
        }))
    }
}

/// Reads the 4-byte FullBox header (`version: u8`, `flags: u32` (24-bit)) and returns `(version, flags, rest)`.
fn parse_full_box<'a>(payload: &'a [u8], ctx: &'static str) -> Result<(u8, u32, &'a [u8]), AvifError> {
    if payload.len() < 4 {
        return Err(AvifError::UnexpectedEof { context: ctx });
    }
    let version = payload[0];
    let flags = ((payload[1] as u32) << 16) | ((payload[2] as u32) << 8) | (payload[3] as u32);
    Ok((version, flags, &payload[4..]))
}

// ─────────────────────────────────────────────────────────────────────────────
// 3. Container Metadata Structures (`ftyp`, `meta`, `ipco`, `moov`)
// ─────────────────────────────────────────────────────────────────────────────

/// Parsed `ftyp` (File Type) box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTypeBox {
    pub major_brand: FourCC,
    pub minor_version: u32,
    pub compatible_brands: Vec<FourCC>,
}

impl FileTypeBox {
    pub fn has_brand(&self, brand: FourCC) -> bool {
        self.major_brand == brand || self.compatible_brands.contains(&brand)
    }

    pub fn is_avif(&self) -> bool {
        self.has_brand(FourCC::AVIF) || self.has_brand(FourCC::AVIS)
    }

    pub fn is_animated_avis(&self) -> bool {
        self.has_brand(FourCC::AVIS)
    }

    pub fn is_heif_mif1(&self) -> bool {
        self.has_brand(FourCC::MIF1) || self.has_brand(FourCC::MSF1) || self.has_brand(FourCC::MIAF)
    }
}

/// Parsed `infe` (Item Info Entry) inside `iinf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemInfoEntry {
    pub item_id: u32,
    pub item_protection_index: u16,
    pub item_type: FourCC,
    pub item_name: String,
    pub content_type: Option<String>,
    pub hidden: bool,
}

/// Parsed `iref` reference (`from_item_id` -> `to_item_ids` with type `auxl`/`dimg`/`thmb`/`cdsc`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemReference {
    pub ref_type: FourCC,
    pub from_item_id: u32,
    pub to_item_ids: Vec<u32>,
}

/// Single byte extent within an `iloc` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ItemExtent {
    pub extent_index: Option<u64>,
    pub offset: u64,
    pub length: u64,
}

/// Construction method for `iloc` v1/v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstructionMethod {
    /// 0: file offset relative to start of file.
    FileOffset = 0,
    /// 1: offset relative to the `idat` box payload inside `meta`.
    IdatOffset = 1,
    /// 2: offset within referenced item (`iref` `iloc`).
    ItemOffset = 2,
}

/// Parsed `iloc` (Item Location) entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLocation {
    pub item_id: u32,
    pub construction_method: ConstructionMethod,
    pub data_reference_index: u16,
    pub base_offset: u64,
    pub extents: Vec<ItemExtent>,
}

/// Parsed `av1C` (AV1 Codec Configuration Record, AV1-ISOBMFF spec §2.3.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Av1CodecConfig {
    pub version: u8,
    /// 0 = Main (8/10-bit 4:2:0/4:0:0), 1 = High (8/10-bit 4:4:4), 2 = Professional (12-bit / 4:2:2).
    pub seq_profile: u8,
    pub seq_level_idx_0: u8,
    pub seq_tier_0: u8,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    pub monochrome: bool,
    pub chroma_subsampling_x: bool,
    pub chroma_subsampling_y: bool,
    pub chroma_sample_position: ChromaSamplePosition,
    pub initial_presentation_delay_minus_one: Option<u8>,
    pub config_obus: Vec<u8>,
}

impl Av1CodecConfig {
    /// Returns the effective bit depth (8, 10, or 12).
    pub const fn bit_depth(&self) -> BitDepth {
        if self.seq_profile == 2 && self.high_bitdepth && self.twelve_bit {
            BitDepth::Bits12
        } else if self.high_bitdepth {
            BitDepth::Bits10
        } else {
            BitDepth::Bits8
        }
    }

    /// Returns the chroma subsampling layout encoded in `av1C`.
    pub const fn subsampling(&self) -> ChromaSubsampling {
        if self.monochrome {
            ChromaSubsampling::Monochrome400
        } else if self.chroma_subsampling_x && self.chroma_subsampling_y {
            ChromaSubsampling::Yuv420
        } else if self.chroma_subsampling_x && !self.chroma_subsampling_y {
            ChromaSubsampling::Yuv422
        } else {
            ChromaSubsampling::Yuv444
        }
    }

    /// Serializes this `av1C` record into ISO-BMFF bytes (4-byte header + `config_obus`).
    pub fn to_bytes(&self) -> Vec<u8> {
        let b0 = 0x80 | (self.version & 0x7F);
        let b1 = ((self.seq_profile & 0x07) << 5) | (self.seq_level_idx_0 & 0x1F);
        let csp = match self.chroma_sample_position {
            ChromaSamplePosition::Unknown => 0u8,
            ChromaSamplePosition::Vertical => 1u8,
            ChromaSamplePosition::Colocated => 2u8,
        };
        let b2 = ((self.seq_tier_0 & 1) << 7)
            | ((self.high_bitdepth as u8) << 6)
            | ((self.twelve_bit as u8) << 5)
            | ((self.monochrome as u8) << 4)
            | ((self.chroma_subsampling_x as u8) << 3)
            | ((self.chroma_subsampling_y as u8) << 2)
            | (csp & 0x03);
        let b3 = match self.initial_presentation_delay_minus_one {
            Some(d) => 0x10 | (d & 0x0F),
            None => 0x00,
        };
        let mut out = Vec::with_capacity(4 + self.config_obus.len());
        out.extend_from_slice(&[b0, b1, b2, b3]);
        out.extend_from_slice(&self.config_obus);
        out
    }
}

/// Parsed `colr` (Colour Information) property (`nclx` or ICC profile `rICC`/`prof`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorInfo {
    Nclx {
        colour_primaries: u16,
        transfer_characteristics: u16,
        matrix_coefficients: u16,
        full_range: bool,
    },
    IccProfile {
        restricted: bool,
        data: Vec<u8>,
    },
}

/// Parsed `auxC` (Auxiliary Type) property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuxType {
    pub urn: String,
    pub subtype: Vec<u8>,
}

impl AuxType {
    /// Returns `true` if this auxiliary item represents an alpha plane (AVIF / HEIF standard URNs).
    pub fn is_alpha(&self) -> bool {
        self.urn == "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"
            || self.urn == "urn:mpeg:hevc:2015:auxid:1"
    }

    /// Returns `true` if this auxiliary item represents a depth map.
    pub fn is_depth(&self) -> bool {
        self.urn == "urn:mpeg:mpegB:cicp:systems:auxiliary:depth"
            || self.urn == "urn:mpeg:hevc:2015:auxid:2"
    }
}

/// Parsed `irot` (Image Rotation, counter-clockwise degrees).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRotation {
    Deg0 = 0,
    Deg90Ccw = 1,
    Deg180 = 2,
    Deg270Ccw = 3,
}

/// Parsed `imir` (Image Mirror).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMirror {
    /// Axis 0: vertical axis (top-to-bottom flip per ISO/IEC 23008-12).
    TopBottom = 0,
    /// Axis 1: horizontal axis (left-to-right flip per ISO/IEC 23008-12).
    LeftRight = 1,
}

/// Parsed `clap` (Clean Aperture) rational crop rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanAperture {
    pub width_n: u32,
    pub width_d: u32,
    pub height_n: u32,
    pub height_d: u32,
    pub horiz_off_n: i32,
    pub horiz_off_d: u32,
    pub vert_off_n: i32,
    pub vert_off_d: u32,
}

impl CleanAperture {
    /// Computes the integer crop rectangle `(x, y, width, height)` clamped to `(img_w, img_h)`.
    pub fn crop_rect(&self, img_w: u32, img_h: u32) -> Option<(u32, u32, u32, u32)> {
        if self.width_d == 0 || self.height_d == 0 || self.horiz_off_d == 0 || self.vert_off_d == 0 {
            return None;
        }
        let cw = (self.width_n as f64 / self.width_d as f64).round();
        let ch = (self.height_n as f64 / self.height_d as f64).round();
        if cw <= 0.0 || ch <= 0.0 {
            return None;
        }
        let cx = (img_w as f64 - 1.0) * 0.5 + (self.horiz_off_n as f64 / self.horiz_off_d as f64);
        let cy = (img_h as f64 - 1.0) * 0.5 + (self.vert_off_n as f64 / self.vert_off_d as f64);
        let left = (cx - (cw - 1.0) * 0.5).round().max(0.0) as u32;
        let top = (cy - (ch - 1.0) * 0.5).round().max(0.0) as u32;
        let w = (cw as u32).min(img_w.saturating_sub(left));
        let h = (ch as u32).min(img_h.saturating_sub(top));
        if w == 0 || h == 0 {
            None
        } else {
            Some((left, top, w, h))
        }
    }
}

/// Parsed item property inside `ipco` (1-indexed when referenced by `ipma`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemProperty {
    Ispe { width: u32, height: u32 },
    Av1C(Av1CodecConfig),
    Colr(ColorInfo),
    Pixi { channel_bits: Vec<u8> },
    AuxC(AuxType),
    Irot(ImageRotation),
    Imir(ImageMirror),
    Clap(CleanAperture),
    Pasp { h_spacing: u32, v_spacing: u32 },
    Unknown { box_type: FourCC, size: usize },
}

/// Property association record from `ipma`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyAssociation {
    pub essential: bool,
    /// 1-based index into `MetaBox::properties`.
    pub property_index: u16,
}

/// Parsed `grid` (`ImageGrid`) payload for tiled AVIF images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageGrid {
    pub rows: u16,
    pub columns: u16,
    pub output_width: u32,
    pub output_height: u32,
}

impl ImageGrid {
    pub fn parse(data: &[u8]) -> Result<Self, AvifError> {
        if data.len() < 8 {
            return Err(AvifError::InvalidGrid("grid payload shorter than 8 bytes"));
        }
        let version = data[0];
        if version != 0 {
            return Err(AvifError::InvalidGrid("unsupported grid version"));
        }
        let flags = data[1];
        let rows = data[2] as u16 + 1;
        let columns = data[3] as u16 + 1;
        let (output_width, output_height) = if (flags & 1) != 0 {
            if data.len() < 12 {
                return Err(AvifError::InvalidGrid("32-bit grid payload truncated"));
            }
            (read_be_u32(data, 4)?, read_be_u32(data, 8)?)
        } else {
            (read_be_u16(data, 4)? as u32, read_be_u16(data, 6)? as u32)
        };
        Ok(Self {
            rows,
            columns,
            output_width,
            output_height,
        })
    }
}

/// Parsed `meta` box containing HEIF/AVIF item tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetaBox {
    pub handler_type: Option<FourCC>,
    pub primary_item_id: Option<u32>,
    pub items: HashMap<u32, ItemInfoEntry>,
    pub references: Vec<ItemReference>,
    pub locations: HashMap<u32, ItemLocation>,
    pub properties: Vec<ItemProperty>,
    pub property_associations: HashMap<u32, Vec<PropertyAssociation>>,
    pub idat: Vec<u8>,
}

/// Single frame entry in an animated `avis` sequence track (`moov`/`trak`/`stbl`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvisFrame {
    pub index: u32,
    pub file_offset: u64,
    pub size: u32,
    pub dts_ticks: u64,
    pub pts_ticks: i64,
    pub duration_ticks: u32,
    pub pts_ms: f64,
    pub duration_ms: f64,
    pub is_keyframe: bool,
}

/// Parsed video track from `moov`/`trak` for animated `avis`.
#[derive(Debug, Clone, PartialEq)]
pub struct AvisAnimationTrack {
    pub track_id: u32,
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    pub duration_ticks: u64,
    pub codec: Option<FourCC>,
    pub av1c: Option<Av1CodecConfig>,
    pub frames: Vec<AvisFrame>,
}

/// Fully parsed AVIF / HEIF / AVIS container.
#[derive(Debug, Clone, PartialEq)]
pub struct AvifContainer {
    pub ftyp: FileTypeBox,
    pub meta: MetaBox,
    pub animation_tracks: Vec<AvisAnimationTrack>,
    pub mdat_ranges: Vec<(usize, usize)>,
}

impl AvifContainer {
    /// Parses a complete ISO-BMFF / HEIF / AVIF / AVIS byte stream.
    pub fn parse(data: &[u8]) -> Result<Self, AvifError> {
        let mut iter = BoxIter::new(data);
        let mut ftyp: Option<FileTypeBox> = None;
        let mut meta: Option<MetaBox> = None;
        let mut animation_tracks: Vec<AvisAnimationTrack> = Vec::new();
        let mut mdat_ranges: Vec<(usize, usize)> = Vec::new();

        while let Some(bx) = iter.next_box()? {
            let payload = bx.payload(data);
            match bx.box_type {
                FourCC::FTYP => {
                    ftyp = Some(parse_ftyp(payload)?);
                }
                FourCC::META => {
                    meta = Some(parse_meta(payload)?);
                }
                FourCC::MOOV => {
                    let tracks = parse_moov(payload)?;
                    animation_tracks.extend(tracks);
                }
                FourCC::MDAT => {
                    mdat_ranges.push((bx.payload_start, bx.end));
                }
                _ => {}
            }
        }

        let ftyp = ftyp.ok_or(AvifError::MissingBox(FourCC::FTYP))?;
        if !ftyp.is_avif() && !ftyp.is_heif_mif1() {
            return Err(AvifError::InvalidBrand);
        }
        let meta = meta.unwrap_or_default();

        Ok(Self {
            ftyp,
            meta,
            animation_tracks,
            mdat_ranges,
        })
    }

    /// Returns the primary item's `ItemInfoEntry`, if present.
    pub fn primary_item(&self) -> Option<&ItemInfoEntry> {
        let id = self.meta.primary_item_id?;
        self.meta.items.get(&id)
    }

    /// Returns all resolved `ItemProperty` references associated with `item_id` (in `ipma` order).
    pub fn properties_for_item(&self, item_id: u32) -> Vec<&ItemProperty> {
        let Some(assocs) = self.meta.property_associations.get(&item_id) else {
            return Vec::new();
        };
        assocs
            .iter()
            .filter_map(|a| {
                if a.property_index == 0 {
                    None
                } else {
                    self.meta.properties.get((a.property_index - 1) as usize)
                }
            })
            .collect()
    }

    /// Returns the `(width, height)` from `ispe` for `item_id`.
    pub fn item_dimensions(&self, item_id: u32) -> Option<(u32, u32)> {
        self.properties_for_item(item_id)
            .into_iter()
            .find_map(|p| match *p {
                ItemProperty::Ispe { width, height } => Some((width, height)),
                _ => None,
            })
    }

    /// Returns the `Av1CodecConfig` (`av1C`) for `item_id`.
    pub fn item_av1c(&self, item_id: u32) -> Option<&Av1CodecConfig> {
        self.properties_for_item(item_id)
            .into_iter()
            .find_map(|p| match p {
                ItemProperty::Av1C(c) => Some(c),
                _ => None,
            })
    }

    /// Returns the `ColorInfo` (`colr`) for `item_id`.
    pub fn item_color_info(&self, item_id: u32) -> Option<&ColorInfo> {
        self.properties_for_item(item_id)
            .into_iter()
            .find_map(|p| match p {
                ItemProperty::Colr(c) => Some(c),
                _ => None,
            })
    }

    /// Returns the `(clap, irot, imir)` transformative properties for `item_id`.
    pub fn item_transforms(
        &self,
        item_id: u32,
    ) -> (Option<CleanAperture>, Option<ImageRotation>, Option<ImageMirror>) {
        let mut clap = None;
        let mut irot = None;
        let mut imir = None;
        for p in self.properties_for_item(item_id) {
            match *p {
                ItemProperty::Clap(c) => clap = Some(c),
                ItemProperty::Irot(r) => irot = Some(r),
                ItemProperty::Imir(m) => imir = Some(m),
                _ => {}
            }
        }
        (clap, irot, imir)
    }

    /// Finds the auxiliary alpha plane item ID associated with `target_item_id` (via `iref` `auxl` + `auxC`).
    pub fn alpha_item_id_for(&self, target_item_id: u32) -> Option<u32> {
        for r in &self.meta.references {
            if r.ref_type == FourCC::AUXL && r.to_item_ids.contains(&target_item_id) {
                let is_alpha = self.properties_for_item(r.from_item_id).into_iter().any(|p| {
                    matches!(p, ItemProperty::AuxC(aux) if aux.is_alpha())
                });
                if is_alpha {
                    return Some(r.from_item_id);
                }
            }
        }
        None
    }

    /// Finds the `dimg` tile item IDs referenced by a `grid` derived image `grid_item_id`.
    pub fn grid_tile_ids(&self, grid_item_id: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for r in &self.meta.references {
            if r.ref_type == FourCC::DIMG && r.from_item_id == grid_item_id {
                out.extend_from_slice(&r.to_item_ids);
            }
        }
        out
    }

    /// Resolves and concatenates all `iloc` extents for `item_id` from `file_bytes` (or `idat`).
    pub fn resolve_item_data(&self, item_id: u32, file_bytes: &[u8]) -> Result<Vec<u8>, AvifError> {
        let loc = self
            .meta
            .locations
            .get(&item_id)
            .ok_or(AvifError::ItemNotFound(item_id))?;

        let source: &[u8] = match loc.construction_method {
            ConstructionMethod::FileOffset => file_bytes,
            ConstructionMethod::IdatOffset => &self.meta.idat,
            ConstructionMethod::ItemOffset => {
                // ItemOffset references another item; fall back to file_bytes if base is absolute.
                file_bytes
            }
        };

        let mut total_len = 0usize;
        for ext in &loc.extents {
            total_len = total_len.saturating_add(ext.length as usize);
        }
        let mut out = Vec::with_capacity(total_len);
        for ext in &loc.extents {
            let start = loc
                .base_offset
                .checked_add(ext.offset)
                .ok_or(AvifError::InvalidExtent {
                    item_id,
                    offset: ext.offset,
                    length: ext.length,
                })?;
            let end = start
                .checked_add(ext.length)
                .ok_or(AvifError::InvalidExtent {
                    item_id,
                    offset: start,
                    length: ext.length,
                })?;
            if (end as usize) > source.len() {
                return Err(AvifError::InvalidExtent {
                    item_id,
                    offset: start,
                    length: ext.length,
                });
            }
            out.extend_from_slice(&source[start as usize..end as usize]);
        }
        Ok(out)
    }

    /// Extracts the raw AV1 OBU payload for an animated `avis` frame.
    pub fn read_avis_frame<'a>(
        &self,
        frame: &AvisFrame,
        file_bytes: &'a [u8],
    ) -> Result<&'a [u8], AvifError> {
        let start = frame.file_offset as usize;
        let end = start
            .checked_add(frame.size as usize)
            .ok_or(AvifError::UnexpectedEof {
                context: "avis frame",
            })?;
        file_bytes.get(start..end).ok_or(AvifError::UnexpectedEof {
            context: "avis frame",
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 4. ISO-BMFF Box Parsers (`ftyp`, `meta`, `iloc`, `ipco`, `ipma`, `moov`)
// ─────────────────────────────────────────────────────────────────────────────

fn parse_ftyp(payload: &[u8]) -> Result<FileTypeBox, AvifError> {
    if payload.len() < 8 {
        return Err(AvifError::UnexpectedEof { context: "ftyp" });
    }
    let major_brand = FourCC(payload[0..4].try_into().unwrap());
    let minor_version = read_be_u32(payload, 4)?;
    let mut compatible_brands = Vec::new();
    let mut off = 8;
    while off + 4 <= payload.len() {
        compatible_brands.push(FourCC(payload[off..off + 4].try_into().unwrap()));
        off += 4;
    }
    Ok(FileTypeBox {
        major_brand,
        minor_version,
        compatible_brands,
    })
}

fn parse_meta(payload: &[u8]) -> Result<MetaBox, AvifError> {
    let (_ver, _flags, rest) = parse_full_box(payload, "meta")?;
    let mut meta = MetaBox::default();
    let mut iter = BoxIter::new(rest);

    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(rest);
        match bx.box_type {
            FourCC::HDLR => {
                let (_v, _f, b) = parse_full_box(body, "hdlr")?;
                if b.len() >= 8 {
                    meta.handler_type = Some(FourCC(b[4..8].try_into().unwrap()));
                }
            }
            FourCC::PITM => {
                let (v, _f, b) = parse_full_box(body, "pitm")?;
                meta.primary_item_id = match v {
                    0 => Some(read_be_u16(b, 0)? as u32),
                    1 => Some(read_be_u32(b, 0)?),
                    _ => {
                        return Err(AvifError::UnsupportedVersion {
                            box_type: FourCC::PITM,
                            version: v,
                        })
                    }
                };
            }
            FourCC::IINF => {
                parse_iinf(body, &mut meta.items)?;
            }
            FourCC::IREF => {
                parse_iref(body, &mut meta.references)?;
            }
            FourCC::ILOC => {
                parse_iloc(body, &mut meta.locations)?;
            }
            FourCC::IDAT => {
                meta.idat = body.to_vec();
            }
            FourCC::IPRP => {
                parse_iprp(body, &mut meta.properties, &mut meta.property_associations)?;
            }
            _ => {}
        }
    }
    Ok(meta)
}

fn parse_iinf(payload: &[u8], items: &mut HashMap<u32, ItemInfoEntry>) -> Result<(), AvifError> {
    let (v, _f, b) = parse_full_box(payload, "iinf")?;
    let (count, rest) = if v == 0 {
        (read_be_u16(b, 0)? as usize, b.get(2..).unwrap_or(&[]))
    } else {
        (read_be_u32(b, 0)? as usize, b.get(4..).unwrap_or(&[]))
    };
    let mut iter = BoxIter::new(rest);
    let mut parsed = 0;
    while parsed < count {
        let Some(bx) = iter.next_box()? else {
            break;
        };
        if bx.box_type == FourCC::INFE {
            if let Some(entry) = parse_infe(bx.payload(rest))? {
                items.insert(entry.item_id, entry);
            }
            parsed += 1;
        }
    }
    Ok(())
}

fn parse_infe(payload: &[u8]) -> Result<Option<ItemInfoEntry>, AvifError> {
    let (v, flags, b) = parse_full_box(payload, "infe")?;
    if v < 2 {
        return Ok(None);
    }
    let (item_id, off) = if v == 2 {
        (read_be_u16(b, 0)? as u32, 2usize)
    } else {
        (read_be_u32(b, 0)?, 4usize)
    };
    if off + 6 > b.len() {
        return Err(AvifError::UnexpectedEof { context: "infe" });
    }
    let item_protection_index = read_be_u16(b, off)?;
    let item_type = FourCC(b[off + 2..off + 6].try_into().unwrap());
    let (item_name, next_off) = read_cstr(b, off + 6);
    let content_type = if item_type == FourCC(*b"mime") && next_off < b.len() {
        let (ct, _) = read_cstr(b, next_off);
        Some(ct)
    } else {
        None
    };
    Ok(Some(ItemInfoEntry {
        item_id,
        item_protection_index,
        item_type,
        item_name,
        content_type,
        hidden: (flags & 1) != 0,
    }))
}

fn parse_iref(payload: &[u8], refs: &mut Vec<ItemReference>) -> Result<(), AvifError> {
    let (v, _f, rest) = parse_full_box(payload, "iref")?;
    let mut iter = BoxIter::new(rest);
    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(rest);
        let (from_id, mut off) = if v == 0 {
            (read_be_u16(body, 0)? as u32, 2usize)
        } else {
            (read_be_u32(body, 0)?, 4usize)
        };
        let ref_count = read_be_u16(body, off)? as usize;
        off += 2;
        let mut to_ids = Vec::with_capacity(ref_count);
        for _ in 0..ref_count {
            let to_id = if v == 0 {
                let id = read_be_u16(body, off)? as u32;
                off += 2;
                id
            } else {
                let id = read_be_u32(body, off)?;
                off += 4;
                id
            };
            to_ids.push(to_id);
        }
        refs.push(ItemReference {
            ref_type: bx.box_type,
            from_item_id: from_id,
            to_item_ids: to_ids,
        });
    }
    Ok(())
}

fn parse_iloc(
    payload: &[u8],
    locations: &mut HashMap<u32, ItemLocation>,
) -> Result<(), AvifError> {
    let (v, _f, b) = parse_full_box(payload, "iloc")?;
    if v > 2 {
        return Err(AvifError::UnsupportedVersion {
            box_type: FourCC::ILOC,
            version: v,
        });
    }
    if b.len() < 4 {
        return Err(AvifError::UnexpectedEof { context: "iloc" });
    }
    let offset_size = (b[0] >> 4) as usize;
    let length_size = (b[0] & 0x0F) as usize;
    let base_offset_size = (b[1] >> 4) as usize;
    let index_size = if v == 1 || v == 2 {
        (b[1] & 0x0F) as usize
    } else {
        0
    };

    let (item_count, mut off) = if v < 2 {
        (read_be_u16(b, 2)? as usize, 4usize)
    } else {
        (read_be_u32(b, 2)? as usize, 6usize)
    };

    for _ in 0..item_count {
        let item_id = if v < 2 {
            let id = read_be_u16(b, off)? as u32;
            off += 2;
            id
        } else {
            let id = read_be_u32(b, off)?;
            off += 4;
            id
        };
        let construction_method = if v == 1 || v == 2 {
            let cm = read_be_u16(b, off)? & 0x0F;
            off += 2;
            match cm {
                0 => ConstructionMethod::FileOffset,
                1 => ConstructionMethod::IdatOffset,
                2 => ConstructionMethod::ItemOffset,
                _ => ConstructionMethod::FileOffset,
            }
        } else {
            ConstructionMethod::FileOffset
        };
        let data_reference_index = read_be_u16(b, off)?;
        off += 2;
        let base_offset = read_be_var(b, off, base_offset_size)?;
        off += base_offset_size;
        let extent_count = read_be_u16(b, off)? as usize;
        off += 2;

        let mut extents = Vec::with_capacity(extent_count);
        for _ in 0..extent_count {
            let extent_index = if (v == 1 || v == 2) && index_size > 0 {
                let idx = read_be_var(b, off, index_size)?;
                off += index_size;
                Some(idx)
            } else {
                None
            };
            let ext_offset = read_be_var(b, off, offset_size)?;
            off += offset_size;
            let ext_length = read_be_var(b, off, length_size)?;
            off += length_size;
            extents.push(ItemExtent {
                extent_index,
                offset: ext_offset,
                length: ext_length,
            });
        }
        locations.insert(
            item_id,
            ItemLocation {
                item_id,
                construction_method,
                data_reference_index,
                base_offset,
                extents,
            },
        );
    }
    Ok(())
}

fn parse_iprp(
    payload: &[u8],
    properties: &mut Vec<ItemProperty>,
    associations: &mut HashMap<u32, Vec<PropertyAssociation>>,
) -> Result<(), AvifError> {
    let mut iter = BoxIter::new(payload);
    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(payload);
        match bx.box_type {
            FourCC::IPCO => parse_ipco(body, properties)?,
            FourCC::IPMA => parse_ipma(body, associations)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_ipco(payload: &[u8], properties: &mut Vec<ItemProperty>) -> Result<(), AvifError> {
    let mut iter = BoxIter::new(payload);
    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(payload);
        let prop = match bx.box_type {
            FourCC::ISPE => {
                let (_v, _f, b) = parse_full_box(body, "ispe")?;
                let width = read_be_u32(b, 0)?;
                let height = read_be_u32(b, 4)?;
                ItemProperty::Ispe { width, height }
            }
            FourCC::AV1C => ItemProperty::Av1C(parse_av1c(body)?),
            FourCC::COLR => ItemProperty::Colr(parse_colr(body)?),
            FourCC::PIXI => {
                let (_v, _f, b) = parse_full_box(body, "pixi")?;
                if b.is_empty() {
                    return Err(AvifError::UnexpectedEof { context: "pixi" });
                }
                let n = b[0] as usize;
                if 1 + n > b.len() {
                    return Err(AvifError::UnexpectedEof { context: "pixi" });
                }
                ItemProperty::Pixi {
                    channel_bits: b[1..1 + n].to_vec(),
                }
            }
            FourCC::AUXC => {
                let (_v, _f, b) = parse_full_box(body, "auxC")?;
                let (urn, next_off) = read_cstr(b, 0);
                let subtype = b.get(next_off..).unwrap_or(&[]).to_vec();
                ItemProperty::AuxC(AuxType { urn, subtype })
            }
            FourCC::IROT => {
                if body.is_empty() {
                    return Err(AvifError::UnexpectedEof { context: "irot" });
                }
                let rot = match body[0] & 0x03 {
                    0 => ImageRotation::Deg0,
                    1 => ImageRotation::Deg90Ccw,
                    2 => ImageRotation::Deg180,
                    _ => ImageRotation::Deg270Ccw,
                };
                ItemProperty::Irot(rot)
            }
            FourCC::IMIR => {
                if body.is_empty() {
                    return Err(AvifError::UnexpectedEof { context: "imir" });
                }
                let mir = if (body[0] & 0x01) == 0 {
                    ImageMirror::TopBottom
                } else {
                    ImageMirror::LeftRight
                };
                ItemProperty::Imir(mir)
            }
            FourCC::CLAP => {
                if body.len() < 32 {
                    return Err(AvifError::UnexpectedEof { context: "clap" });
                }
                ItemProperty::Clap(CleanAperture {
                    width_n: read_be_u32(body, 0)?,
                    width_d: read_be_u32(body, 4)?,
                    height_n: read_be_u32(body, 8)?,
                    height_d: read_be_u32(body, 12)?,
                    horiz_off_n: read_be_i32(body, 16)?,
                    horiz_off_d: read_be_u32(body, 20)?,
                    vert_off_n: read_be_i32(body, 24)?,
                    vert_off_d: read_be_u32(body, 28)?,
                })
            }
            FourCC::PASP => {
                if body.len() < 8 {
                    return Err(AvifError::UnexpectedEof { context: "pasp" });
                }
                ItemProperty::Pasp {
                    h_spacing: read_be_u32(body, 0)?,
                    v_spacing: read_be_u32(body, 4)?,
                }
            }
            other => ItemProperty::Unknown {
                box_type: other,
                size: body.len(),
            },
        };
        properties.push(prop);
    }
    Ok(())
}

fn parse_ipma(
    payload: &[u8],
    associations: &mut HashMap<u32, Vec<PropertyAssociation>>,
) -> Result<(), AvifError> {
    let (v, flags, b) = parse_full_box(payload, "ipma")?;
    let entry_count = read_be_u32(b, 0)? as usize;
    let mut off = 4usize;
    let large_prop_idx = (flags & 1) != 0;

    for _ in 0..entry_count {
        let item_id = if v < 1 {
            let id = read_be_u16(b, off)? as u32;
            off += 2;
            id
        } else {
            let id = read_be_u32(b, off)?;
            off += 4;
            id
        };
        if off >= b.len() {
            return Err(AvifError::UnexpectedEof { context: "ipma" });
        }
        let assoc_count = b[off] as usize;
        off += 1;
        let list = associations.entry(item_id).or_default();
        for _ in 0..assoc_count {
            if large_prop_idx {
                let raw = read_be_u16(b, off)?;
                off += 2;
                list.push(PropertyAssociation {
                    essential: (raw & 0x8000) != 0,
                    property_index: raw & 0x7FFF,
                });
            } else {
                if off >= b.len() {
                    return Err(AvifError::UnexpectedEof { context: "ipma" });
                }
                let raw = b[off];
                off += 1;
                list.push(PropertyAssociation {
                    essential: (raw & 0x80) != 0,
                    property_index: (raw & 0x7F) as u16,
                });
            }
        }
    }
    Ok(())
}

/// Parses an `av1C` (AV1CodecConfigurationRecord) payload.
pub fn parse_av1c(data: &[u8]) -> Result<Av1CodecConfig, AvifError> {
    if data.len() < 4 {
        return Err(AvifError::InvalidAv1Config("shorter than 4 bytes"));
    }
    if (data[0] & 0x80) == 0 {
        return Err(AvifError::InvalidAv1Config("marker bit must be 1"));
    }
    let version = data[0] & 0x7F;
    if version != 1 {
        return Err(AvifError::InvalidAv1Config("version must be 1"));
    }
    let seq_profile = (data[1] >> 5) & 0x07;
    let seq_level_idx_0 = data[1] & 0x1F;
    let seq_tier_0 = (data[2] >> 7) & 0x01;
    let high_bitdepth = ((data[2] >> 6) & 0x01) != 0;
    let twelve_bit = ((data[2] >> 5) & 0x01) != 0;
    let monochrome = ((data[2] >> 4) & 0x01) != 0;
    let chroma_subsampling_x = ((data[2] >> 3) & 0x01) != 0;
    let chroma_subsampling_y = ((data[2] >> 2) & 0x01) != 0;
    let chroma_sample_position = match data[2] & 0x03 {
        1 => ChromaSamplePosition::Vertical,
        2 => ChromaSamplePosition::Colocated,
        _ => ChromaSamplePosition::Unknown,
    };
    let initial_presentation_delay_minus_one = if ((data[3] >> 4) & 0x01) != 0 {
        Some(data[3] & 0x0F)
    } else {
        None
    };

    Ok(Av1CodecConfig {
        version,
        seq_profile,
        seq_level_idx_0,
        seq_tier_0,
        high_bitdepth,
        twelve_bit,
        monochrome,
        chroma_subsampling_x,
        chroma_subsampling_y,
        chroma_sample_position,
        initial_presentation_delay_minus_one,
        config_obus: data[4..].to_vec(),
    })
}

fn parse_colr(data: &[u8]) -> Result<ColorInfo, AvifError> {
    if data.len() < 4 {
        return Err(AvifError::UnexpectedEof { context: "colr" });
    }
    let kind = FourCC(data[0..4].try_into().unwrap());
    match kind {
        FourCC::NCLX => {
            if data.len() < 11 {
                return Err(AvifError::UnexpectedEof {
                    context: "colr nclx",
                });
            }
            Ok(ColorInfo::Nclx {
                colour_primaries: read_be_u16(data, 4)?,
                transfer_characteristics: read_be_u16(data, 6)?,
                matrix_coefficients: read_be_u16(data, 8)?,
                full_range: (data[10] & 0x80) != 0,
            })
        }
        FourCC::RICC => Ok(ColorInfo::IccProfile {
            restricted: true,
            data: data[4..].to_vec(),
        }),
        FourCC::PROF => Ok(ColorInfo::IccProfile {
            restricted: false,
            data: data[4..].to_vec(),
        }),
        _ => Ok(ColorInfo::IccProfile {
            restricted: false,
            data: data[4..].to_vec(),
        }),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 5. Animated `avis` (`moov`/`trak`/`stbl`) Frame Index Parser
// ─────────────────────────────────────────────────────────────────────────────

fn parse_moov(payload: &[u8]) -> Result<Vec<AvisAnimationTrack>, AvifError> {
    let mut tracks = Vec::new();
    let mut iter = BoxIter::new(payload);
    while let Some(bx) = iter.next_box()? {
        if bx.box_type == FourCC::TRAK
            && let Some(track) = parse_trak(bx.payload(payload))? {
                tracks.push(track);
            }
    }
    Ok(tracks)
}

fn parse_trak(payload: &[u8]) -> Result<Option<AvisAnimationTrack>, AvifError> {
    let mut track_id = 0u32;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut timescale = 1000u32;
    let mut duration_ticks = 0u64;
    let mut stbl_data: Option<&[u8]> = None;

    let mut iter = BoxIter::new(payload);
    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(payload);
        match bx.box_type {
            FourCC::TKHD => {
                let (v, _f, b) = parse_full_box(body, "tkhd")?;
                if v == 0 && b.len() >= 80 {
                    track_id = read_be_u32(b, 8)?;
                    width = read_be_u32(b, 72)? >> 16;
                    height = read_be_u32(b, 76)? >> 16;
                } else if v == 1 && b.len() >= 92 {
                    track_id = read_be_u32(b, 16)?;
                    width = read_be_u32(b, 84)? >> 16;
                    height = read_be_u32(b, 88)? >> 16;
                }
            }
            FourCC::MDIA => {
                let mut m_iter = BoxIter::new(body);
                while let Some(mbx) = m_iter.next_box()? {
                    let mbody = mbx.payload(body);
                    match mbx.box_type {
                        FourCC::MDHD => {
                            let (v, _f, b) = parse_full_box(mbody, "mdhd")?;
                            if v == 0 && b.len() >= 16 {
                                timescale = read_be_u32(b, 8)?.max(1);
                                duration_ticks = read_be_u32(b, 12)? as u64;
                            } else if v == 1 && b.len() >= 28 {
                                timescale = read_be_u32(b, 16)?.max(1);
                                duration_ticks = read_be_u64(b, 20)?;
                            }
                        }
                        FourCC::MINF => {
                            let mut n_iter = BoxIter::new(mbody);
                            while let Some(nbx) = n_iter.next_box()? {
                                if nbx.box_type == FourCC::STBL {
                                    stbl_data = Some(nbx.payload(mbody));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let Some(stbl) = stbl_data else {
        return Ok(None);
    };

    let (codec, av1c, frames) = parse_stbl(stbl, timescale)?;
    Ok(Some(AvisAnimationTrack {
        track_id,
        width,
        height,
        timescale,
        duration_ticks,
        codec,
        av1c,
        frames,
    }))
}

#[derive(Debug, Clone, Copy)]
struct StscEntry {
    first_chunk: u32,
    samples_per_chunk: u32,
}

/// An image sequence track: its handler type, its AV1 configuration and its frames.
type AvisTrack = (Option<FourCC>, Option<Av1CodecConfig>, Vec<AvisFrame>);

fn parse_stbl(
    stbl: &[u8],
    timescale: u32,
) -> Result<AvisTrack, AvifError> {
    let mut codec: Option<FourCC> = None;
    let mut av1c: Option<Av1CodecConfig> = None;
    let mut stts: Vec<(u32, u32)> = Vec::new(); // (sample_count, sample_delta)
    let mut ctts: Vec<(u32, i32)> = Vec::new(); // (sample_count, composition_offset)
    let mut sample_sizes: Vec<u32> = Vec::new();
    let mut chunk_offsets: Vec<u64> = Vec::new();
    let mut stsc: Vec<StscEntry> = Vec::new();
    let mut sync_samples: Option<Vec<u32>> = None;

    let mut iter = BoxIter::new(stbl);
    while let Some(bx) = iter.next_box()? {
        let body = bx.payload(stbl);
        match bx.box_type {
            FourCC::STSD => {
                let (_v, _f, b) = parse_full_box(body, "stsd")?;
                if b.len() >= 12 {
                    let mut entry_iter = BoxIter::new(&b[4..]);
                    if let Some(entry) = entry_iter.next_box()? {
                        codec = Some(entry.box_type);
                        // VisualSampleEntry has 78 bytes of fixed header before child boxes (e.g. av1C).
                        let ep = entry.payload(&b[4..]);
                        if ep.len() > 78 {
                            let mut sub_iter = BoxIter::new(&ep[78..]);
                            while let Some(sbx) = sub_iter.next_box()? {
                                if sbx.box_type == FourCC::AV1C {
                                    av1c = Some(parse_av1c(sbx.payload(&ep[78..]))?);
                                }
                            }
                        }
                    }
                }
            }
            FourCC::STTS => {
                let (_v, _f, b) = parse_full_box(body, "stts")?;
                let count = read_be_u32(b, 0)? as usize;
                for i in 0..count {
                    let sc = read_be_u32(b, 4 + i * 8)?;
                    let sd = read_be_u32(b, 8 + i * 8)?;
                    stts.push((sc, sd));
                }
            }
            FourCC::CTTS => {
                let (v, _f, b) = parse_full_box(body, "ctts")?;
                let count = read_be_u32(b, 0)? as usize;
                for i in 0..count {
                    let sc = read_be_u32(b, 4 + i * 8)?;
                    let co = if v == 0 {
                        read_be_u32(b, 8 + i * 8)? as i32
                    } else {
                        read_be_i32(b, 8 + i * 8)?
                    };
                    ctts.push((sc, co));
                }
            }
            FourCC::STSZ => {
                let (_v, _f, b) = parse_full_box(body, "stsz")?;
                let uniform_size = read_be_u32(b, 0)?;
                let count = read_be_u32(b, 4)? as usize;
                if uniform_size != 0 {
                    sample_sizes = vec![uniform_size; count];
                } else {
                    sample_sizes.reserve(count);
                    for i in 0..count {
                        sample_sizes.push(read_be_u32(b, 8 + i * 4)?);
                    }
                }
            }
            FourCC::STCO => {
                let (_v, _f, b) = parse_full_box(body, "stco")?;
                let count = read_be_u32(b, 0)? as usize;
                chunk_offsets.reserve(count);
                for i in 0..count {
                    chunk_offsets.push(read_be_u32(b, 4 + i * 4)? as u64);
                }
            }
            FourCC::CO64 => {
                let (_v, _f, b) = parse_full_box(body, "co64")?;
                let count = read_be_u32(b, 0)? as usize;
                chunk_offsets.reserve(count);
                for i in 0..count {
                    chunk_offsets.push(read_be_u64(b, 4 + i * 8)?);
                }
            }
            FourCC::STSC => {
                let (_v, _f, b) = parse_full_box(body, "stsc")?;
                let count = read_be_u32(b, 0)? as usize;
                for i in 0..count {
                    stsc.push(StscEntry {
                        first_chunk: read_be_u32(b, 4 + i * 12)?,
                        samples_per_chunk: read_be_u32(b, 8 + i * 12)?,
                    });
                }
            }
            FourCC::STSS => {
                let (_v, _f, b) = parse_full_box(body, "stss")?;
                let count = read_be_u32(b, 0)? as usize;
                let mut list = Vec::with_capacity(count);
                for i in 0..count {
                    list.push(read_be_u32(b, 4 + i * 4)?);
                }
                sync_samples = Some(list);
            }
            _ => {}
        }
    }

    // Expand sample durations from `stts` and composition offsets from `ctts`.
    let total_samples = sample_sizes.len();
    let mut durations = Vec::with_capacity(total_samples);
    for (cnt, delta) in stts {
        for _ in 0..cnt {
            if durations.len() < total_samples {
                durations.push(delta);
            }
        }
    }
    durations.resize(total_samples, 0);

    let mut comp_offsets = Vec::with_capacity(total_samples);
    for (cnt, co) in ctts {
        for _ in 0..cnt {
            if comp_offsets.len() < total_samples {
                comp_offsets.push(co);
            }
        }
    }
    comp_offsets.resize(total_samples, 0);

    // Resolve per-sample file offsets using `stsc` + `stco`/`co64` + `stsz`.
    let mut sample_offsets = vec![0u64; total_samples];
    if !chunk_offsets.is_empty() {
        let mut sample_idx = 0usize;
        for (chunk_zero_idx, &chunk_off) in chunk_offsets.iter().enumerate() {
            let chunk_1based = (chunk_zero_idx + 1) as u32;
            let spc = stsc
                .iter()
                .rev()
                .find(|e| e.first_chunk <= chunk_1based)
                .map(|e| e.samples_per_chunk)
                .unwrap_or(1) as usize;
            let mut cur_off = chunk_off;
            for _ in 0..spc {
                if sample_idx >= total_samples {
                    break;
                }
                sample_offsets[sample_idx] = cur_off;
                cur_off = cur_off.saturating_add(sample_sizes[sample_idx] as u64);
                sample_idx += 1;
            }
        }
    }

    let ts = timescale.max(1) as f64;
    let mut frames = Vec::with_capacity(total_samples);
    let mut dts = 0u64;
    for i in 0..total_samples {
        let dur = durations[i];
        let pts = dts as i64 + comp_offsets[i] as i64;
        let is_keyframe = match &sync_samples {
            None => true, // Per ISO-BMFF spec, absence of stss means every sample is a sync sample.
            Some(list) => list.binary_search(&((i + 1) as u32)).is_ok(),
        };
        frames.push(AvisFrame {
            index: i as u32,
            file_offset: sample_offsets[i],
            size: sample_sizes[i],
            dts_ticks: dts,
            pts_ticks: pts,
            duration_ticks: dur,
            pts_ms: (pts as f64) * 1000.0 / ts,
            duration_ms: (dur as f64) * 1000.0 / ts,
            is_keyframe,
        });
        dts = dts.saturating_add(dur as u64);
    }

    Ok((codec, av1c, frames))
}

// ─────────────────────────────────────────────────────────────────────────────
// 6. YCbCr -> RGBA8 Color Matrix, Bit-Depth & Chroma Upsampling Pipeline
// ─────────────────────────────────────────────────────────────────────────────

/// CICP / ITU-T H.273 color matrix coefficients.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMatrix {
    /// Identity (GBR / RGB) — CICP MC = 0.
    IdentityGbr,
    /// ITU-R BT.709 (HDTV / sRGB standard) — CICP MC = 1.
    Bt709,
    /// ITU-R BT.601 (SDTV / NTSC / PAL) — CICP MC = 5 or 6.
    Bt601,
    /// YCgCo — CICP MC = 8.
    YCgCo,
    /// ITU-R BT.2020 NCL (UHDTV / HDR) — CICP MC = 9.
    Bt2020,
}

impl ColorMatrix {
    /// Maps an ISO/IEC 23091-2 (CICP) `matrix_coefficients` code to `ColorMatrix`.
    pub const fn from_cicp(mc: u16) -> Self {
        match mc {
            0 => Self::IdentityGbr,
            1 => Self::Bt709,
            5 | 6 => Self::Bt601,
            8 => Self::YCgCo,
            9 | 10 => Self::Bt2020,
            _ => Self::Bt709,
        }
    }

    /// Returns `(Kr, Kb)` luma weights for YCbCr matrices.
    pub const fn kr_kb(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Bt2020 => (0.2627, 0.0593),
            Self::IdentityGbr | Self::YCgCo => (0.0, 0.0),
        }
    }
}

/// Signal quantization range (studio/limited vs full).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorRange {
    /// Studio / TV / Limited range (8-bit: Y 16..235, C 16..240; scaled by 4 for 10-bit and 16 for 12-bit).
    Limited,
    /// Full / PC range (0..255, 0..1023, 0..4095).
    Full,
}

/// Chroma subsampling format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaSubsampling {
    Yuv444,
    Yuv422,
    Yuv420,
    Monochrome400,
}

/// Chroma sample siting for 4:2:0 subsampling (AV1 `chroma_sample_position`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaSamplePosition {
    /// 0: Unknown / MPEG-2 center-sited (0.5, 0.5).
    Unknown,
    /// 1: Vertically colocated with left luma column (0.0, 0.5).
    Vertical,
    /// 2: Colocated with top-left luma sample (0.0, 0.0).
    Colocated,
}

/// Sample bit depth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitDepth {
    Bits8 = 8,
    Bits10 = 10,
    Bits12 = 12,
}

impl BitDepth {
    #[inline]
    pub const fn bits(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn max_val(self) -> f32 {
        ((1u32 << (self as u32)) - 1) as f32
    }

    /// Returns `(y_offset, y_scale, c_mid, c_scale)` for normalizing raw integer samples
    /// to `y_norm in [0, 1]` and `cb_norm, cr_norm in [-0.5, 0.5]`.
    #[inline]
    pub const fn range_params(self, range: ColorRange) -> (f32, f32, f32, f32) {
        let shift = (self as u32) - 8;
        let mul = (1u32 << shift) as f32;
        match range {
            ColorRange::Limited => {
                let y_off = 16.0 * mul;
                let y_span = 219.0 * mul;
                let c_mid = 128.0 * mul;
                let c_span = 224.0 * mul;
                (y_off, 1.0 / y_span, c_mid, 1.0 / c_span)
            }
            ColorRange::Full => {
                let max = self.max_val();
                let c_mid = (1u32 << ((self as u32) - 1)) as f32;
                (0.0, 1.0 / max, c_mid, 1.0 / max)
            }
        }
    }
}

/// A single planar channel stored as 16-bit samples (valid for 8, 10, and 12-bit pipelines).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YuvPlane {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub samples: Vec<u16>,
}

impl YuvPlane {
    pub fn new(width: u32, height: u32, samples: Vec<u16>) -> Result<Self, AvifError> {
        let expected = (width as usize).saturating_mul(height as usize);
        if samples.len() < expected {
            return Err(AvifError::InvalidYuvDimensions(
                "plane sample buffer smaller than width*height",
            ));
        }
        Ok(Self {
            width,
            height,
            stride: width,
            samples,
        })
    }

    /// Samples a clamped coordinate `(x, y)` in this plane.
    #[inline]
    pub fn sample_clamped(&self, x: i32, y: i32) -> f32 {
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        self.samples[cy * self.stride as usize + cx] as f32
    }

    /// Bilinear interpolation at floating-point chroma coordinate `(fx, fy)`.
    #[inline]
    pub fn sample_bilinear(&self, fx: f32, fy: f32) -> f32 {
        let x0 = fx.floor() as i32;
        let y0 = fy.floor() as i32;
        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        let s00 = self.sample_clamped(x0, y0);
        let s10 = self.sample_clamped(x0 + 1, y0);
        let s01 = self.sample_clamped(x0, y0 + 1);
        let s11 = self.sample_clamped(x0 + 1, y0 + 1);

        let top = s00 + (s10 - s00) * tx;
        let bot = s01 + (s11 - s01) * tx;
        top + (bot - top) * ty
    }
}

/// Complete decoded YCbCr frame ready for color-matrix conversion to RGBA8.
#[derive(Debug, Clone)]
pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    pub y: YuvPlane,
    pub u: Option<YuvPlane>,
    pub v: Option<YuvPlane>,
    pub alpha: Option<YuvPlane>,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    pub subsampling: ChromaSubsampling,
    pub chroma_pos: ChromaSamplePosition,
    pub bit_depth: BitDepth,
    pub premultiplied_alpha: bool,
}

impl YuvFrame {
    /// Converts this YCbCr(+A) frame into packed RGBA8 (`width * height * 4` bytes).
    ///
    /// Handles BT.601, BT.709, BT.2020, Identity (GBR), and YCgCo in both Limited and Full range,
    /// across 8/10/12-bit depths and 4:4:4 / 4:2:2 / 4:2:0 / 4:0:0 chroma subsampling!
    pub fn to_rgba8(&self) -> Result<Vec<u8>, AvifError> {
        if self.width == 0 || self.height == 0 {
            return Err(AvifError::InvalidYuvDimensions("zero width or height"));
        }
        if self.y.width < self.width || self.y.height < self.height {
            return Err(AvifError::InvalidYuvDimensions("Y plane too small"));
        }
        if self.subsampling != ChromaSubsampling::Monochrome400
            && (self.u.is_none() || self.v.is_none())
        {
            return Err(AvifError::InvalidYuvDimensions(
                "non-monochrome frame missing U/V chroma planes",
            ));
        }

        let (y_off, y_scale, c_mid, c_scale) = self.bit_depth.range_params(self.range);
        let max_val = self.bit_depth.max_val();
        let (kr, kb) = self.matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let r_cr = 2.0 * (1.0 - kr);
        let b_cb = 2.0 * (1.0 - kb);
        let g_cb = if kg > 0.0 {
            -2.0 * kb * (1.0 - kb) / kg
        } else {
            0.0
        };
        let g_cr = if kg > 0.0 {
            -2.0 * kr * (1.0 - kr) / kg
        } else {
            0.0
        };

        // Chroma siting phase offsets for 4:2:0 bilinear upsampling.
        let (phase_x, phase_y) = match self.chroma_pos {
            ChromaSamplePosition::Colocated => (0.0f32, 0.0f32),
            ChromaSamplePosition::Vertical => (0.0f32, -0.25f32),
            ChromaSamplePosition::Unknown => (-0.25f32, -0.25f32),
        };

        let mut rgba = vec![0u8; (self.width as usize) * (self.height as usize) * 4];
        let u_plane = self.u.as_ref();
        let v_plane = self.v.as_ref();
        let a_plane = self.alpha.as_ref();

        for y in 0..self.height {
            let fy = y as f32;
            let row_base = (y as usize) * (self.width as usize) * 4;
            for x in 0..self.width {
                let fx = x as f32;
                let y_raw = self.y.sample_clamped(x as i32, y as i32);

                let (u_raw, v_raw) = match self.subsampling {
                    ChromaSubsampling::Monochrome400 => (c_mid, c_mid),
                    ChromaSubsampling::Yuv444 => (
                        u_plane.unwrap().sample_clamped(x as i32, y as i32),
                        v_plane.unwrap().sample_clamped(x as i32, y as i32),
                    ),
                    ChromaSubsampling::Yuv422 => {
                        let cx = fx * 0.5 - 0.25;
                        (
                            u_plane.unwrap().sample_bilinear(cx, fy),
                            v_plane.unwrap().sample_bilinear(cx, fy),
                        )
                    }
                    ChromaSubsampling::Yuv420 => {
                        let cx = fx * 0.5 + phase_x;
                        let cy = fy * 0.5 + phase_y;
                        (
                            u_plane.unwrap().sample_bilinear(cx, cy),
                            v_plane.unwrap().sample_bilinear(cx, cy),
                        )
                    }
                };

                let (mut r, mut g, mut b) = match self.matrix {
                    ColorMatrix::IdentityGbr => {
                        // In CICP Identity (MC=0): Plane 0 = G, Plane 1 = B, Plane 2 = R.
                        let gf = (y_raw - y_off) * y_scale;
                        let bf = (u_raw - y_off) * y_scale;
                        let rf = (v_raw - y_off) * y_scale;
                        (rf, gf, bf)
                    }
                    ColorMatrix::YCgCo => {
                        let yf = (y_raw - y_off) * y_scale;
                        let cg = (u_raw - c_mid) * c_scale;
                        let co = (v_raw - c_mid) * c_scale;
                        let t = yf - cg;
                        (t + co, yf + cg, t - co)
                    }
                    ColorMatrix::Bt601 | ColorMatrix::Bt709 | ColorMatrix::Bt2020 => {
                        let yf = (y_raw - y_off) * y_scale;
                        let cb = (u_raw - c_mid) * c_scale;
                        let cr = (v_raw - c_mid) * c_scale;
                        let rf = yf + r_cr * cr;
                        let gf = yf + g_cb * cb + g_cr * cr;
                        let bf = yf + b_cb * cb;
                        (rf, gf, bf)
                    }
                };

                let a_f = if let Some(ap) = a_plane {
                    (ap.sample_clamped(x as i32, y as i32) / max_val).clamp(0.0, 1.0)
                } else {
                    1.0
                };

                // Un-premultiply if the AVIF alpha plane is marked premultiplied.
                if self.premultiplied_alpha && a_f > 1e-5 && a_f < 1.0 {
                    r /= a_f;
                    g /= a_f;
                    b /= a_f;
                }

                let dst = row_base + (x as usize) * 4;
                rgba[dst] = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[dst + 1] = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[dst + 2] = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[dst + 3] = (a_f * 255.0 + 0.5) as u8;
            }
        }

        Ok(rgba)
    }
}

/// Converts an RGBA8 image into a `YuvFrame` with the specified matrix, range, subsampling, and bit depth.
/// Useful for round-trip verification and synthetic AVIF pipeline testing.
pub fn rgba8_to_yuv_frame(
    rgba: &[u8],
    width: u32,
    height: u32,
    matrix: ColorMatrix,
    range: ColorRange,
    subsampling: ChromaSubsampling,
    bit_depth: BitDepth,
) -> Result<YuvFrame, AvifError> {
    let expected = (width as usize) * (height as usize) * 4;
    if rgba.len() < expected || width == 0 || height == 0 {
        return Err(AvifError::InvalidYuvDimensions("invalid RGBA8 buffer"));
    }

    let (y_off, y_inv_scale, c_mid, c_inv_scale) = bit_depth.range_params(range);
    let y_span = 1.0 / y_inv_scale;
    let c_span = 1.0 / c_inv_scale;
    let max_u16 = bit_depth.max_val() as u16;
    let (kr, kb) = matrix.kr_kb();
    let kg = 1.0 - kr - kb;

    let mut y_full = vec![0u16; (width * height) as usize];
    let mut u_full = vec![0f32; (width * height) as usize];
    let mut v_full = vec![0f32; (width * height) as usize];
    let mut a_full = vec![0u16; (width * height) as usize];
    let mut has_alpha = false;

    for py in 0..height {
        for px in 0..width {
            let idx = (py * width + px) as usize;
            let p = idx * 4;
            let r = rgba[p] as f32 / 255.0;
            let g = rgba[p + 1] as f32 / 255.0;
            let b = rgba[p + 2] as f32 / 255.0;
            let a = rgba[p + 3];
            if a != 255 {
                has_alpha = true;
            }
            a_full[idx] = ((a as f32 / 255.0) * max_u16 as f32).round() as u16;

            let (yv, uv, vv) = match matrix {
                ColorMatrix::IdentityGbr => (
                    (g * y_span + y_off),
                    (b * y_span + y_off),
                    (r * y_span + y_off),
                ),
                ColorMatrix::YCgCo => {
                    let co = 0.5 * (r - b);
                    let t = b + co;
                    let cg = 0.5 * (g - t);
                    let yf = t + cg;
                    (yf * y_span + y_off, cg * c_span + c_mid, co * c_span + c_mid)
                }
                ColorMatrix::Bt601 | ColorMatrix::Bt709 | ColorMatrix::Bt2020 => {
                    let yf = kr * r + kg * g + kb * b;
                    let cb = 0.5 * (b - yf) / (1.0 - kb);
                    let cr = 0.5 * (r - yf) / (1.0 - kr);
                    (yf * y_span + y_off, cb * c_span + c_mid, cr * c_span + c_mid)
                }
            };
            y_full[idx] = yv.round().clamp(0.0, max_u16 as f32) as u16;
            u_full[idx] = uv.clamp(0.0, max_u16 as f32);
            v_full[idx] = vv.clamp(0.0, max_u16 as f32);
        }
    }

    let y_plane = YuvPlane::new(width, height, y_full)?;
    let alpha_plane = if has_alpha {
        Some(YuvPlane::new(width, height, a_full)?)
    } else {
        None
    };

    let (u_plane, v_plane) = match subsampling {
        ChromaSubsampling::Monochrome400 => (None, None),
        ChromaSubsampling::Yuv444 => {
            let us: Vec<u16> = u_full.iter().map(|&v| v.round() as u16).collect();
            let vs: Vec<u16> = v_full.iter().map(|&v| v.round() as u16).collect();
            (
                Some(YuvPlane::new(width, height, us)?),
                Some(YuvPlane::new(width, height, vs)?),
            )
        }
        ChromaSubsampling::Yuv422 => {
            let cw = width.div_ceil(2);
            let mut us = vec![0u16; (cw * height) as usize];
            let mut vs = vec![0u16; (cw * height) as usize];
            for py in 0..height {
                for cx in 0..cw {
                    let x0 = (cx * 2) as usize;
                    let x1 = ((cx * 2 + 1).min(width - 1)) as usize;
                    let r = (py * width) as usize;
                    let di = (py * cw + cx) as usize;
                    us[di] = ((u_full[r + x0] + u_full[r + x1]) * 0.5).round() as u16;
                    vs[di] = ((v_full[r + x0] + v_full[r + x1]) * 0.5).round() as u16;
                }
            }
            (
                Some(YuvPlane::new(cw, height, us)?),
                Some(YuvPlane::new(cw, height, vs)?),
            )
        }
        ChromaSubsampling::Yuv420 => {
            let cw = width.div_ceil(2);
            let ch = height.div_ceil(2);
            let mut us = vec![0u16; (cw * ch) as usize];
            let mut vs = vec![0u16; (cw * ch) as usize];
            for cy in 0..ch {
                let y0 = (cy * 2) as usize;
                let y1 = ((cy * 2 + 1).min(height - 1)) as usize;
                for cx in 0..cw {
                    let x0 = (cx * 2) as usize;
                    let x1 = ((cx * 2 + 1).min(width - 1)) as usize;
                    let w = width as usize;
                    let di = (cy * cw + cx) as usize;
                    let u_avg = (u_full[y0 * w + x0]
                        + u_full[y0 * w + x1]
                        + u_full[y1 * w + x0]
                        + u_full[y1 * w + x1])
                        * 0.25;
                    let v_avg = (v_full[y0 * w + x0]
                        + v_full[y0 * w + x1]
                        + v_full[y1 * w + x0]
                        + v_full[y1 * w + x1])
                        * 0.25;
                    us[di] = u_avg.round() as u16;
                    vs[di] = v_avg.round() as u16;
                }
            }
            (
                Some(YuvPlane::new(cw, ch, us)?),
                Some(YuvPlane::new(cw, ch, vs)?),
            )
        }
    };

    Ok(YuvFrame {
        width,
        height,
        y: y_plane,
        u: u_plane,
        v: v_plane,
        alpha: alpha_plane,
        matrix,
        range,
        subsampling,
        chroma_pos: ChromaSamplePosition::Unknown,
        bit_depth,
        premultiplied_alpha: false,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 7. Geometric Transforms (`clap`, `irot`, `imir`) on RGBA8 Buffers
// ─────────────────────────────────────────────────────────────────────────────

/// Applies AVIF transformative properties in ISO/IEC 23008-12 §6.5.10 canonical order:
/// 1. `clap` (clean aperture crop)
/// 2. `irot` (counter-clockwise rotation by 0/90/180/270°)
/// 3. `imir` (mirror across vertical or horizontal axis)
pub fn apply_avif_transforms(
    rgba: &[u8],
    width: u32,
    height: u32,
    clap: Option<CleanAperture>,
    irot: Option<ImageRotation>,
    imir: Option<ImageMirror>,
) -> (Vec<u8>, u32, u32) {
    let mut cur = rgba.to_vec();
    let mut w = width;
    let mut h = height;

    // 1. Clean aperture crop
    if let Some(c) = clap
        && let Some((cx, cy, cw, ch)) = c.crop_rect(w, h) {
            let mut cropped = vec![0u8; (cw * ch * 4) as usize];
            for row in 0..ch {
                let src_off = (((cy + row) * w + cx) * 4) as usize;
                let dst_off = ((row * cw) * 4) as usize;
                let len = (cw * 4) as usize;
                cropped[dst_off..dst_off + len].copy_from_slice(&cur[src_off..src_off + len]);
            }
            cur = cropped;
            w = cw;
            h = ch;
        }

    // 2. Rotation (CCW)
    if let Some(rot) = irot {
        match rot {
            ImageRotation::Deg0 => {}
            ImageRotation::Deg90Ccw => {
                let nw = h;
                let nh = w;
                let mut out = vec![0u8; (nw * nh * 4) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let nx = y;
                        let ny = w - 1 - x;
                        let s = ((y * w + x) * 4) as usize;
                        let d = ((ny * nw + nx) * 4) as usize;
                        out[d..d + 4].copy_from_slice(&cur[s..s + 4]);
                    }
                }
                cur = out;
                w = nw;
                h = nh;
            }
            ImageRotation::Deg180 => {
                let mut out = vec![0u8; cur.len()];
                for y in 0..h {
                    for x in 0..w {
                        let nx = w - 1 - x;
                        let ny = h - 1 - y;
                        let s = ((y * w + x) * 4) as usize;
                        let d = ((ny * w + nx) * 4) as usize;
                        out[d..d + 4].copy_from_slice(&cur[s..s + 4]);
                    }
                }
                cur = out;
            }
            ImageRotation::Deg270Ccw => {
                let nw = h;
                let nh = w;
                let mut out = vec![0u8; (nw * nh * 4) as usize];
                for y in 0..h {
                    for x in 0..w {
                        let nx = h - 1 - y;
                        let ny = x;
                        let s = ((y * w + x) * 4) as usize;
                        let d = ((ny * nw + nx) * 4) as usize;
                        out[d..d + 4].copy_from_slice(&cur[s..s + 4]);
                    }
                }
                cur = out;
                w = nw;
                h = nh;
            }
        }
    }

    // 3. Mirror
    if let Some(mir) = imir {
        let mut out = vec![0u8; cur.len()];
        match mir {
            ImageMirror::TopBottom => {
                let row_bytes = (w * 4) as usize;
                for y in 0..h {
                    let s = (y as usize) * row_bytes;
                    let d = ((h - 1 - y) as usize) * row_bytes;
                    out[d..d + row_bytes].copy_from_slice(&cur[s..s + row_bytes]);
                }
            }
            ImageMirror::LeftRight => {
                for y in 0..h {
                    for x in 0..w {
                        let s = ((y * w + x) * 4) as usize;
                        let d = ((y * w + (w - 1 - x)) * 4) as usize;
                        out[d..d + 4].copy_from_slice(&cur[s..s + 4]);
                    }
                }
            }
        }
        cur = out;
    }

    (cur, w, h)
}

// ─────────────────────────────────────────────────────────────────────────────
// 8. Spec-Compliant ISO-BMFF AVIF / AVIS Container Builder
// ─────────────────────────────────────────────────────────────────────────────

/// Specification-compliant ISO-BMFF builder for constructing AVIF (still + alpha + transforms + color)
/// and animated `avis` (`moov`/`trak`/`stbl`) containers.
#[derive(Debug, Clone)]
pub struct AvifBuilder {
    pub major_brand: FourCC,
    pub compatible_brands: Vec<FourCC>,
    pub width: u32,
    pub height: u32,
    pub av1c: Av1CodecConfig,
    pub color: Option<ColorInfo>,
    pub channel_bits: Vec<u8>,
    pub irot: Option<ImageRotation>,
    pub imir: Option<ImageMirror>,
    pub clap: Option<CleanAperture>,
    pub primary_payload: Vec<u8>,
    pub alpha_payload: Option<Vec<u8>>,
    pub iloc_version: u8,
    pub avis_frames: Vec<(Vec<u8>, u32, bool)>, // (payload, duration_ticks, is_keyframe)
    pub avis_timescale: u32,
}

impl AvifBuilder {
    pub fn new(width: u32, height: u32, primary_payload: Vec<u8>) -> Self {
        Self {
            major_brand: FourCC::AVIF,
            compatible_brands: vec![FourCC::AVIF, FourCC::MIF1, FourCC::MIAF],
            width,
            height,
            av1c: Av1CodecConfig {
                version: 1,
                seq_profile: 0,
                seq_level_idx_0: 0,
                seq_tier_0: 0,
                high_bitdepth: false,
                twelve_bit: false,
                monochrome: false,
                chroma_subsampling_x: true,
                chroma_subsampling_y: true,
                chroma_sample_position: ChromaSamplePosition::Unknown,
                initial_presentation_delay_minus_one: None,
                config_obus: Vec::new(),
            },
            color: Some(ColorInfo::Nclx {
                colour_primaries: 1,
                transfer_characteristics: 13,
                matrix_coefficients: 1,
                full_range: true,
            }),
            channel_bits: vec![8, 8, 8],
            irot: None,
            imir: None,
            clap: None,
            primary_payload,
            alpha_payload: None,
            iloc_version: 0,
            avis_frames: Vec::new(),
            avis_timescale: 1000,
        }
    }

    /// Serializes the configured container into a valid ISO-BMFF byte stream.
    pub fn build(&self) -> Vec<u8> {
        let mut out = Vec::new();

        // 1. `ftyp`
        let mut ftyp_body = Vec::new();
        ftyp_body.extend_from_slice(&self.major_brand.0);
        ftyp_body.extend_from_slice(&0u32.to_be_bytes());
        for b in &self.compatible_brands {
            ftyp_body.extend_from_slice(&b.0);
        }
        write_box(&mut out, FourCC::FTYP, &ftyp_body);

        // 2. Build `meta` sub-boxes (with placeholder offsets in `iloc`, patched after `mdat` offset is known).
        let has_alpha = self.alpha_payload.is_some();

        // `hdlr`
        let mut hdlr_body = Vec::new();
        hdlr_body.extend_from_slice(&[0u8; 4]); // version/flags
        hdlr_body.extend_from_slice(&[0u8; 4]); // pre_defined
        hdlr_body.extend_from_slice(b"pict");
        hdlr_body.extend_from_slice(&[0u8; 12]); // reserved
        hdlr_body.push(0); // name
        let hdlr_box = make_box(FourCC::HDLR, &hdlr_body);

        // `pitm` (v0, primary item = 1)
        let mut pitm_body = vec![0, 0, 0, 0];
        pitm_body.extend_from_slice(&1u16.to_be_bytes());
        let pitm_box = make_box(FourCC::PITM, &pitm_body);

        // `iinf`
        let mut iinf_body = vec![0, 0, 0, 0];
        let item_count: u16 = if has_alpha { 2 } else { 1 };
        iinf_body.extend_from_slice(&item_count.to_be_bytes());
        iinf_body.extend_from_slice(&make_infe_v2(1, FourCC::AV01, "Color"));
        if has_alpha {
            iinf_body.extend_from_slice(&make_infe_v2(2, FourCC::AV01, "Alpha"));
        }
        let iinf_box = make_box(FourCC::IINF, &iinf_body);

        // `iref` (if alpha)
        let iref_box = if has_alpha {
            let mut auxl_body = Vec::new();
            auxl_body.extend_from_slice(&2u16.to_be_bytes()); // from item 2 (alpha)
            auxl_body.extend_from_slice(&1u16.to_be_bytes()); // ref_count = 1
            auxl_body.extend_from_slice(&1u16.to_be_bytes()); // to item 1 (primary)
            let mut iref_body = vec![0, 0, 0, 0];
            iref_body.extend_from_slice(&make_box(FourCC::AUXL, &auxl_body));
            Some(make_box(FourCC::IREF, &iref_body))
        } else {
            None
        };

        // `ipco` + `ipma`
        let mut ipco_body = Vec::new();
        let mut primary_props: Vec<(bool, u8)> = Vec::new();
        let mut alpha_props: Vec<(bool, u8)> = Vec::new();
        let mut prop_idx = 0u8;

        // Prop 1: `ispe`
        prop_idx += 1;
        let mut ispe_b = vec![0, 0, 0, 0];
        ispe_b.extend_from_slice(&self.width.to_be_bytes());
        ispe_b.extend_from_slice(&self.height.to_be_bytes());
        ipco_body.extend_from_slice(&make_box(FourCC::ISPE, &ispe_b));
        primary_props.push((false, prop_idx));
        alpha_props.push((false, prop_idx));

        // Prop 2: `av1C`
        prop_idx += 1;
        ipco_body.extend_from_slice(&make_box(FourCC::AV1C, &self.av1c.to_bytes()));
        primary_props.push((true, prop_idx));
        alpha_props.push((true, prop_idx));

        // Prop 3: `pixi`
        if !self.channel_bits.is_empty() {
            prop_idx += 1;
            let mut pixi_b = vec![0, 0, 0, 0, self.channel_bits.len() as u8];
            pixi_b.extend_from_slice(&self.channel_bits);
            ipco_body.extend_from_slice(&make_box(FourCC::PIXI, &pixi_b));
            primary_props.push((false, prop_idx));
        }

        // Prop 4: `colr`
        if let Some(colr) = &self.color {
            prop_idx += 1;
            let mut cb = Vec::new();
            match colr {
                ColorInfo::Nclx {
                    colour_primaries,
                    transfer_characteristics,
                    matrix_coefficients,
                    full_range,
                } => {
                    cb.extend_from_slice(&FourCC::NCLX.0);
                    cb.extend_from_slice(&colour_primaries.to_be_bytes());
                    cb.extend_from_slice(&transfer_characteristics.to_be_bytes());
                    cb.extend_from_slice(&matrix_coefficients.to_be_bytes());
                    cb.push(if *full_range { 0x80 } else { 0x00 });
                }
                ColorInfo::IccProfile { restricted, data } => {
                    cb.extend_from_slice(if *restricted {
                        &FourCC::RICC.0
                    } else {
                        &FourCC::PROF.0
                    });
                    cb.extend_from_slice(data);
                }
            }
            ipco_body.extend_from_slice(&make_box(FourCC::COLR, &cb));
            primary_props.push((false, prop_idx));
        }

        // Optional `clap`, `irot`, `imir`
        if let Some(clap) = self.clap {
            prop_idx += 1;
            let mut b = Vec::with_capacity(32);
            b.extend_from_slice(&clap.width_n.to_be_bytes());
            b.extend_from_slice(&clap.width_d.to_be_bytes());
            b.extend_from_slice(&clap.height_n.to_be_bytes());
            b.extend_from_slice(&clap.height_d.to_be_bytes());
            b.extend_from_slice(&clap.horiz_off_n.to_be_bytes());
            b.extend_from_slice(&clap.horiz_off_d.to_be_bytes());
            b.extend_from_slice(&clap.vert_off_n.to_be_bytes());
            b.extend_from_slice(&clap.vert_off_d.to_be_bytes());
            ipco_body.extend_from_slice(&make_box(FourCC::CLAP, &b));
            primary_props.push((true, prop_idx));
        }
        if let Some(irot) = self.irot {
            prop_idx += 1;
            ipco_body.extend_from_slice(&make_box(FourCC::IROT, &[irot as u8]));
            primary_props.push((true, prop_idx));
        }
        if let Some(imir) = self.imir {
            prop_idx += 1;
            ipco_body.extend_from_slice(&make_box(FourCC::IMIR, &[imir as u8]));
            primary_props.push((true, prop_idx));
        }

        // Alpha `auxC`
        if has_alpha {
            prop_idx += 1;
            let mut aux_b = vec![0, 0, 0, 0];
            aux_b.extend_from_slice(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0");
            ipco_body.extend_from_slice(&make_box(FourCC::AUXC, &aux_b));
            alpha_props.push((true, prop_idx));
        }

        let mut ipma_body = vec![0, 0, 0, 0];
        let entry_cnt: u32 = if has_alpha { 2 } else { 1 };
        ipma_body.extend_from_slice(&entry_cnt.to_be_bytes());
        // Item 1
        ipma_body.extend_from_slice(&1u16.to_be_bytes());
        ipma_body.push(primary_props.len() as u8);
        for &(ess, idx) in &primary_props {
            ipma_body.push((if ess { 0x80 } else { 0 }) | (idx & 0x7F));
        }
        if has_alpha {
            ipma_body.extend_from_slice(&2u16.to_be_bytes());
            ipma_body.push(alpha_props.len() as u8);
            for &(ess, idx) in &alpha_props {
                ipma_body.push((if ess { 0x80 } else { 0 }) | (idx & 0x7F));
            }
        }

        let mut iprp_body = Vec::new();
        iprp_body.extend_from_slice(&make_box(FourCC::IPCO, &ipco_body));
        iprp_body.extend_from_slice(&make_box(FourCC::IPMA, &ipma_body));
        let iprp_box = make_box(FourCC::IPRP, &iprp_body);

        // Compute `iloc` size to know exact `mdat` file offset.
        let dummy_iloc = self.build_iloc(0, 0);
        let mut meta_inner_len =
            4 + hdlr_box.len() + pitm_box.len() + iinf_box.len() + iprp_box.len() + dummy_iloc.len();
        if let Some(ref ir) = iref_box {
            meta_inner_len += ir.len();
        }
        let meta_total_len = 8 + meta_inner_len;

        // If animated `avis`, compute `moov` size first so `mdat` follows `moov`.
        let dummy_moov = if !self.avis_frames.is_empty() {
            Some(self.build_moov(0))
        } else {
            None
        };
        let moov_len = dummy_moov.as_ref().map(|m| m.len()).unwrap_or(0);

        let mdat_payload_start = (out.len() + meta_total_len + moov_len + 8) as u32;
        let primary_off = mdat_payload_start;
        let alpha_off = primary_off + self.primary_payload.len() as u32;
        let avis_start = alpha_off + self.alpha_payload.as_ref().map(|a| a.len() as u32).unwrap_or(0);

        let real_iloc = self.build_iloc(primary_off, alpha_off);
        let mut meta_body = vec![0, 0, 0, 0];
        meta_body.extend_from_slice(&hdlr_box);
        meta_body.extend_from_slice(&pitm_box);
        meta_body.extend_from_slice(&iinf_box);
        if let Some(ir) = iref_box {
            meta_body.extend_from_slice(&ir);
        }
        meta_body.extend_from_slice(&iprp_box);
        meta_body.extend_from_slice(&real_iloc);
        write_box(&mut out, FourCC::META, &meta_body);

        if !self.avis_frames.is_empty() {
            let moov_box = self.build_moov(avis_start);
            out.extend_from_slice(&moov_box);
        }

        let mut mdat_body = Vec::new();
        mdat_body.extend_from_slice(&self.primary_payload);
        if let Some(ref a) = self.alpha_payload {
            mdat_body.extend_from_slice(a);
        }
        for (payload, _, _) in &self.avis_frames {
            mdat_body.extend_from_slice(payload);
        }
        write_box(&mut out, FourCC::MDAT, &mdat_body);

        out
    }

    fn build_iloc(&self, primary_off: u32, alpha_off: u32) -> Vec<u8> {
        let v = self.iloc_version.min(2);
        let mut b = vec![v, 0, 0, 0];
        b.push(0x44); // offset_size=4, length_size=4
        b.push(0x00); // base_offset_size=0, index_size=0
        let count: u32 = if self.alpha_payload.is_some() { 2 } else { 1 };
        if v < 2 {
            b.extend_from_slice(&(count as u16).to_be_bytes());
        } else {
            b.extend_from_slice(&count.to_be_bytes());
        }
        let entries: Vec<(u32, u32, u32)> = if let Some(ref a) = self.alpha_payload {
            vec![
                (1, primary_off, self.primary_payload.len() as u32),
                (2, alpha_off, a.len() as u32),
            ]
        } else {
            vec![(1, primary_off, self.primary_payload.len() as u32)]
        };
        for (id, off, len) in entries {
            if v < 2 {
                b.extend_from_slice(&(id as u16).to_be_bytes());
            } else {
                b.extend_from_slice(&id.to_be_bytes());
            }
            if v >= 1 {
                b.extend_from_slice(&0u16.to_be_bytes()); // construction_method = 0 (FileOffset)
            }
            b.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index = 0
            b.extend_from_slice(&1u16.to_be_bytes()); // extent_count = 1
            b.extend_from_slice(&off.to_be_bytes());
            b.extend_from_slice(&len.to_be_bytes());
        }
        make_box(FourCC::ILOC, &b)
    }

    fn build_moov(&self, first_frame_off: u32) -> Vec<u8> {
        let total_dur: u32 = self.avis_frames.iter().map(|f| f.1).sum();

        // `tkhd` v0 (84 bytes payload)
        let mut tkhd = vec![0u8; 84];
        tkhd[3] = 3; // flags = enabled | in_movie
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes()); // track_id = 1
        tkhd[20..24].copy_from_slice(&total_dur.to_be_bytes());
        tkhd[76..80].copy_from_slice(&(self.width << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(self.height << 16).to_be_bytes());
        let tkhd_box = make_box(FourCC::TKHD, &tkhd);

        // `mdhd` v0 (24 bytes payload)
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&self.avis_timescale.to_be_bytes());
        mdhd[16..20].copy_from_slice(&total_dur.to_be_bytes());
        let mdhd_box = make_box(FourCC::MDHD, &mdhd);

        // `stsd` with `av01` + `av1C`
        let mut av01_entry = vec![0u8; 78];
        av01_entry[24..26].copy_from_slice(&(self.width as u16).to_be_bytes());
        av01_entry[26..28].copy_from_slice(&(self.height as u16).to_be_bytes());
        av01_entry.extend_from_slice(&make_box(FourCC::AV1C, &self.av1c.to_bytes()));
        let mut stsd = vec![0, 0, 0, 0];
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&make_box(FourCC::AV01, &av01_entry));
        let stsd_box = make_box(FourCC::STSD, &stsd);

        // `stts`
        let mut stts = vec![0, 0, 0, 0];
        stts.extend_from_slice(&(self.avis_frames.len() as u32).to_be_bytes());
        for (_, dur, _) in &self.avis_frames {
            stts.extend_from_slice(&1u32.to_be_bytes());
            stts.extend_from_slice(&dur.to_be_bytes());
        }
        let stts_box = make_box(FourCC::STTS, &stts);

        // `stsz`
        let mut stsz = vec![0, 0, 0, 0];
        stsz.extend_from_slice(&0u32.to_be_bytes());
        stsz.extend_from_slice(&(self.avis_frames.len() as u32).to_be_bytes());
        for (p, _, _) in &self.avis_frames {
            stsz.extend_from_slice(&(p.len() as u32).to_be_bytes());
        }
        let stsz_box = make_box(FourCC::STSZ, &stsz);

        // `stsc` (1 chunk containing all frames)
        let mut stsc = vec![0, 0, 0, 0];
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&(self.avis_frames.len() as u32).to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
        let stsc_box = make_box(FourCC::STSC, &stsc);

        // `stco`
        let mut stco = vec![0, 0, 0, 0];
        stco.extend_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&first_frame_off.to_be_bytes());
        let stco_box = make_box(FourCC::STCO, &stco);

        // `stss`
        let syncs: Vec<u32> = self
            .avis_frames
            .iter()
            .enumerate()
            .filter(|(_, (_, _, kf))| *kf)
            .map(|(i, _)| (i + 1) as u32)
            .collect();
        let mut stss = vec![0, 0, 0, 0];
        stss.extend_from_slice(&(syncs.len() as u32).to_be_bytes());
        for s in syncs {
            stss.extend_from_slice(&s.to_be_bytes());
        }
        let stss_box = make_box(FourCC::STSS, &stss);

        let mut stbl = Vec::new();
        stbl.extend_from_slice(&stsd_box);
        stbl.extend_from_slice(&stts_box);
        stbl.extend_from_slice(&stsz_box);
        stbl.extend_from_slice(&stsc_box);
        stbl.extend_from_slice(&stco_box);
        stbl.extend_from_slice(&stss_box);
        let minf_box = make_box(FourCC::MINF, &make_box(FourCC::STBL, &stbl));

        let mut mdia = Vec::new();
        mdia.extend_from_slice(&mdhd_box);
        mdia.extend_from_slice(&minf_box);
        let mdia_box = make_box(FourCC::MDIA, &mdia);

        let mut trak = Vec::new();
        trak.extend_from_slice(&tkhd_box);
        trak.extend_from_slice(&mdia_box);
        make_box(FourCC::MOOV, &make_box(FourCC::TRAK, &trak))
    }
}

fn make_infe_v2(item_id: u16, item_type: FourCC, name: &str) -> Vec<u8> {
    let mut b = vec![2, 0, 0, 0];
    b.extend_from_slice(&item_id.to_be_bytes());
    b.extend_from_slice(&0u16.to_be_bytes()); // protection_index
    b.extend_from_slice(&item_type.0);
    b.extend_from_slice(name.as_bytes());
    b.push(0);
    make_box(FourCC::INFE, &b)
}

fn make_box(box_type: FourCC, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    write_box(&mut out, box_type, payload);
    out
}

fn write_box(out: &mut Vec<u8>, box_type: FourCC, payload: &[u8]) {
    let size = (8 + payload.len()) as u32;
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&box_type.0);
    out.extend_from_slice(payload);
}

// ─────────────────────────────────────────────────────────────────────────────
// 9. Low-Level Big-Endian Readers
// ─────────────────────────────────────────────────────────────────────────────

#[inline]
fn read_be_u16(data: &[u8], off: usize) -> Result<u16, AvifError> {
    let s = data
        .get(off..off + 2)
        .ok_or(AvifError::UnexpectedEof { context: "u16" })?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_be_u32(data: &[u8], off: usize) -> Result<u32, AvifError> {
    let s = data
        .get(off..off + 4)
        .ok_or(AvifError::UnexpectedEof { context: "u32" })?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_be_i32(data: &[u8], off: usize) -> Result<i32, AvifError> {
    let s = data
        .get(off..off + 4)
        .ok_or(AvifError::UnexpectedEof { context: "i32" })?;
    Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn read_be_u64(data: &[u8], off: usize) -> Result<u64, AvifError> {
    let s = data
        .get(off..off + 8)
        .ok_or(AvifError::UnexpectedEof { context: "u64" })?;
    Ok(u64::from_be_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn read_be_var(data: &[u8], off: usize, size: usize) -> Result<u64, AvifError> {
    match size {
        0 => Ok(0),
        4 => Ok(read_be_u32(data, off)? as u64),
        8 => read_be_u64(data, off),
        _ => {
            let s = data
                .get(off..off + size)
                .ok_or(AvifError::UnexpectedEof { context: "varint" })?;
            let mut v = 0u64;
            for &b in s {
                v = (v << 8) | (b as u64);
            }
            Ok(v)
        }
    }
}

fn read_cstr(data: &[u8], start: usize) -> (String, usize) {
    if start >= data.len() {
        return (String::new(), data.len());
    }
    let slice = &data[start..];
    if let Some(nul) = slice.iter().position(|&b| b == 0) {
        let s = String::from_utf8_lossy(&slice[..nul]).into_owned();
        (s, start + nul + 1)
    } else {
        let s = String::from_utf8_lossy(slice).into_owned();
        (s, data.len())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 10. AV1 Open Bitstream Unit (OBU) Header & Sequence Header Parser
// ─────────────────────────────────────────────────────────────────────────────

/// AV1 OBU type codes (AV1 Bitstream Spec §6.2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ObuType {
    SequenceHeader = 1,
    TemporalDelimiter = 2,
    FrameHeader = 3,
    TileGroup = 4,
    Metadata = 5,
    Frame = 6,
    RedundantFrameHeader = 7,
    TileList = 8,
    Padding = 15,
    Reserved(u8),
}

impl ObuType {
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
}

/// A parsed AV1 OBU packet header + payload slice range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObuPacket {
    pub obu_type: ObuType,
    pub temporal_id: u8,
    pub spatial_id: u8,
    pub payload_start: usize,
    pub payload_end: usize,
}

/// Reads an unsigned LEB128 integer (up to 8 bytes per AV1 spec §4.10.5).
pub fn read_leb128(data: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for i in 0..8 {
        let b = *data.get(start + i)?;
        value |= ((b & 0x7F) as u64) << (i * 7);
        if (b & 0x80) == 0 {
            return Some((value, start + i + 1));
        }
    }
    None
}

/// Parses all AV1 OBUs in a contiguous bitstream buffer (e.g., an `mdat` item or `av1C.config_obus`).
pub fn parse_av1_obus(data: &[u8]) -> Result<Vec<ObuPacket>, AvifError> {
    let mut packets = Vec::new();
    let mut pos = 0usize;

    while pos < data.len() {
        let header = data[pos];
        pos += 1;
        if (header & 0x80) != 0 {
            return Err(AvifError::InvalidAv1Config("OBU forbidden bit set"));
        }
        let obu_type = ObuType::from_u8((header >> 3) & 0x0F);
        let has_extension = ((header >> 2) & 0x01) != 0;
        let has_size_field = ((header >> 1) & 0x01) != 0;

        let (temporal_id, spatial_id) = if has_extension {
            let ext = *data.get(pos).ok_or(AvifError::UnexpectedEof {
                context: "OBU extension",
            })?;
            pos += 1;
            ((ext >> 5) & 0x07, (ext >> 3) & 0x03)
        } else {
            (0, 0)
        };

        let payload_len = if has_size_field {
            let (sz, next_pos) = read_leb128(data, pos).ok_or(AvifError::UnexpectedEof {
                context: "OBU leb128 size",
            })?;
            pos = next_pos;
            sz as usize
        } else {
            data.len() - pos
        };

        let end = pos
            .checked_add(payload_len)
            .ok_or(AvifError::UnexpectedEof {
                context: "OBU payload",
            })?;
        if end > data.len() {
            return Err(AvifError::UnexpectedEof {
                context: "OBU payload",
            });
        }

        packets.push(ObuPacket {
            obu_type,
            temporal_id,
            spatial_id,
            payload_start: pos,
            payload_end: end,
        });
        pos = end;
    }

    Ok(packets)
}

/// Bit-level MSB-first reader for AV1 Sequence Header parsing.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Option<bool> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let b = *self.data.get(byte_idx)?;
        self.bit_pos += 1;
        Some(((b >> bit_idx) & 1) != 0)
    }

    fn read_bits(&mut self, n: u32) -> Option<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | (self.read_bit()? as u32);
        }
        Some(val)
    }

    fn skip_bits(&mut self, n: usize) -> Option<()> {
        if self.bit_pos + n > self.data.len() * 8 {
            return None;
        }
        self.bit_pos += n;
        Some(())
    }
}

/// Decoded AV1 Sequence Header summary (reduced still-picture & general profiles).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Av1SequenceHeader {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub max_frame_width: u32,
    pub max_frame_height: u32,
    pub bit_depth: BitDepth,
    pub monochrome: bool,
    pub subsampling: ChromaSubsampling,
    pub color_range: ColorRange,
    pub color_primaries: u16,
    pub transfer_characteristics: u16,
    pub matrix_coefficients: u16,
}

/// Parses an AV1 `OBU_SEQUENCE_HEADER` payload (supports reduced still-picture headers common in AVIF).
pub fn parse_av1_sequence_header(payload: &[u8]) -> Result<Av1SequenceHeader, AvifError> {
    let mut br = BitReader::new(payload);
    let eof = || AvifError::UnexpectedEof {
        context: "AV1 sequence header",
    };

    let seq_profile = br.read_bits(3).ok_or_else(eof)? as u8;
    let still_picture = br.read_bit().ok_or_else(eof)?;
    let reduced_still_picture_header = br.read_bit().ok_or_else(eof)?;

    if reduced_still_picture_header {
        // seq_level_idx[0] (5 bits)
        br.skip_bits(5).ok_or_else(eof)?;
    } else {
        let timing_info_present = br.read_bit().ok_or_else(eof)?;
        if timing_info_present {
            br.skip_bits(64).ok_or_else(eof)?; // num_units_in_display_tick + time_scale
            let equal_pic_interval = br.read_bit().ok_or_else(eof)?;
            if equal_pic_interval {
                // uvlc: skip leading zeros + 1 + trailing bits
                let mut zeros = 0u32;
                while !br.read_bit().ok_or_else(eof)? {
                    zeros += 1;
                    if zeros >= 32 {
                        break;
                    }
                }
                br.skip_bits(zeros as usize).ok_or_else(eof)?;
            }
            let decoder_model_info = br.read_bit().ok_or_else(eof)?;
            if decoder_model_info {
                br.skip_bits(5 + 32 + 5 + 5).ok_or_else(eof)?;
            }
        }
        let initial_display_delay = br.read_bit().ok_or_else(eof)?;
        let op_points_cnt_minus_1 = br.read_bits(5).ok_or_else(eof)?;
        for _ in 0..=op_points_cnt_minus_1 {
            br.skip_bits(12).ok_or_else(eof)?; // operating_point_idc
            let level_idx = br.read_bits(5).ok_or_else(eof)?;
            if level_idx > 7 {
                br.skip_bits(1).ok_or_else(eof)?; // seq_tier
            }
            if initial_display_delay {
                let present = br.read_bit().ok_or_else(eof)?;
                if present {
                    br.skip_bits(4).ok_or_else(eof)?;
                }
            }
        }
    }

    let frame_width_bits = br.read_bits(4).ok_or_else(eof)? + 1;
    let frame_height_bits = br.read_bits(4).ok_or_else(eof)? + 1;
    let max_frame_width = br.read_bits(frame_width_bits).ok_or_else(eof)? + 1;
    let max_frame_height = br.read_bits(frame_height_bits).ok_or_else(eof)? + 1;

    if !reduced_still_picture_header {
        let frame_id_present = br.read_bit().ok_or_else(eof)?;
        if frame_id_present {
            br.skip_bits(7).ok_or_else(eof)?;
        }
    }

    // use_128x128_superblock, enable_filter_intra, enable_intra_edge_filter
    br.skip_bits(3).ok_or_else(eof)?;
    if !reduced_still_picture_header {
        // enable_interintra_compound, enable_masked_compound, enable_warped_motion, enable_dual_filter
        br.skip_bits(4).ok_or_else(eof)?;
        let enable_order_hint = br.read_bit().ok_or_else(eof)?;
        if enable_order_hint {
            br.skip_bits(2).ok_or_else(eof)?; // jnt_comp, ref_frame_mvs
        }
        let force_screen = if br.read_bit().ok_or_else(eof)? {
            2
        } else {
            br.read_bits(1).ok_or_else(eof)?
        };
        if force_screen > 0
            && !br.read_bit().ok_or_else(eof)? {
                br.skip_bits(1).ok_or_else(eof)?;
            }
        if enable_order_hint {
            br.skip_bits(3).ok_or_else(eof)?;
        }
    }
    // enable_superres, enable_cdef, enable_restoration
    br.skip_bits(3).ok_or_else(eof)?;

    // color_config()
    let high_bitdepth = br.read_bit().ok_or_else(eof)?;
    let bit_depth = if seq_profile == 2 && high_bitdepth {
        if br.read_bit().ok_or_else(eof)? {
            BitDepth::Bits12
        } else {
            BitDepth::Bits10
        }
    } else if high_bitdepth {
        BitDepth::Bits10
    } else {
        BitDepth::Bits8
    };

    let monochrome = if seq_profile == 1 {
        false
    } else {
        br.read_bit().ok_or_else(eof)?
    };
    let color_desc_present = br.read_bit().ok_or_else(eof)?;
    let (color_primaries, transfer_characteristics, matrix_coefficients) = if color_desc_present {
        (
            br.read_bits(8).ok_or_else(eof)? as u16,
            br.read_bits(8).ok_or_else(eof)? as u16,
            br.read_bits(8).ok_or_else(eof)? as u16,
        )
    } else {
        (2, 2, 2)
    };

    let (color_range, subsampling) = if monochrome {
        let cr = if br.read_bit().ok_or_else(eof)? {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
        (cr, ChromaSubsampling::Monochrome400)
    } else if color_primaries == 1 && transfer_characteristics == 13 && matrix_coefficients == 0 {
        (ColorRange::Full, ChromaSubsampling::Yuv444)
    } else {
        let cr = if br.read_bit().ok_or_else(eof)? {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
        let (sx, sy) = match seq_profile {
            0 => (true, true),
            1 => (false, false),
            _ => {
                if bit_depth == BitDepth::Bits12 {
                    let x = br.read_bit().ok_or_else(eof)?;
                    let y = if x { br.read_bit().ok_or_else(eof)? } else { false };
                    (x, y)
                } else {
                    (true, false)
                }
            }
        };
        let ss = match (sx, sy) {
            (true, true) => ChromaSubsampling::Yuv420,
            (true, false) => ChromaSubsampling::Yuv422,
            _ => ChromaSubsampling::Yuv444,
        };
        (cr, ss)
    };

    Ok(Av1SequenceHeader {
        seq_profile,
        still_picture,
        reduced_still_picture_header,
        max_frame_width,
        max_frame_height,
        bit_depth,
        monochrome,
        subsampling,
        color_range,
        color_primaries,
        transfer_characteristics,
        matrix_coefficients,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// 11. HDR Transfer Characteristics (PQ / HLG / sRGB / BT.709) & Gamut Mapping
// ─────────────────────────────────────────────────────────────────────────────

/// ITU-T H.273 / CICP transfer characteristic curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferFunction {
    /// CICP TC = 13 (sRGB / IEC 61966-2-1).
    Srgb,
    /// CICP TC = 1 / 6 (BT.709 / BT.601).
    Bt709,
    /// CICP TC = 8 (Linear).
    Linear,
    /// CICP TC = 16 (SMPTE ST 2084 Perceptual Quantizer — HDR10).
    PqSt2084,
    /// CICP TC = 18 (ARIB STD-B67 Hybrid Log-Gamma — HLG).
    Hlg,
}

impl TransferFunction {
    pub const fn from_cicp(tc: u16) -> Self {
        match tc {
            1 | 6 | 14 | 15 => Self::Bt709,
            8 => Self::Linear,
            13 => Self::Srgb,
            16 => Self::PqSt2084,
            18 => Self::Hlg,
            _ => Self::Srgb,
        }
    }

    /// Evaluates the Electro-Optical Transfer Function (EOTF): non-linear signal `v in [0, 1]` -> linear light.
    /// For PQ, returns linear light normalized to 1.0 = 10,000 nits (or SDR-scaled via `pq_to_sdr`).
    pub fn to_linear(self, v: f32) -> f32 {
        let x = v.clamp(0.0, 1.0);
        match self {
            Self::Linear => x,
            Self::Srgb => {
                if x <= 0.04045 {
                    x / 12.92
                } else {
                    ((x + 0.055) / 1.055).powf(2.4)
                }
            }
            Self::Bt709 => {
                if x < 0.081 {
                    x / 4.5
                } else {
                    ((x + 0.099) / 1.099).powf(1.0 / 0.45)
                }
            }
            Self::PqSt2084 => {
                const M1: f32 = 2610.0 / 16384.0;
                const M2: f32 = 2523.0 / 4096.0 * 128.0;
                const C1: f32 = 3424.0 / 4096.0;
                const C2: f32 = 2413.0 / 4096.0 * 32.0;
                const C3: f32 = 2392.0 / 4096.0 * 32.0;
                let vp = x.powf(1.0 / M2);
                let num = (vp - C1).max(0.0);
                let den = (C2 - C3 * vp).max(1e-7);
                (num / den).powf(1.0 / M1)
            }
            Self::Hlg => {
                const A: f32 = 0.17883277;
                const B: f32 = 0.28466892;
                const C: f32 = 0.55991073;
                if x <= 0.5 {
                    (x * x) / 3.0
                } else {
                    (((x - C) / A).exp() + B) / 12.0
                }
            }
        }
    }

    /// Evaluates the Opto-Electronic Transfer Function (OETF): linear light -> sRGB encoded `[0, 1]`.
    #[inline]
    pub fn linear_to_srgb(linear: f32) -> f32 {
        let x = linear.clamp(0.0, 1.0);
        if x <= 0.0031308 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
    }
}

/// Converts a linear BT.2020 RGB triplet into linear BT.709/sRGB gamut (exact ITU-R BT.2087 matrix).
#[inline]
pub fn bt2020_to_srgb_linear(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let sr = 1.660491 * r - 0.587641 * g - 0.072850 * b;
    let sg = -0.124550 * r + 1.132900 * g - 0.008349 * b;
    let sb = -0.018151 * r - 0.100579 * g + 1.118730 * b;
    (sr, sg, sb)
}

/// Tone-maps a PQ/HLG/BT.2020 RGBA8 buffer in-place to display sRGB using Reinhard extended tone mapping.
pub fn tonemap_hdr_to_srgb(
    rgba: &mut [u8],
    transfer: TransferFunction,
    bt2020_primaries: bool,
    sdr_white_nits: f32,
) {
    let scale = match transfer {
        TransferFunction::PqSt2084 => 10000.0 / sdr_white_nits.max(80.0),
        TransferFunction::Hlg => 1000.0 / sdr_white_nits.max(80.0),
        _ => 1.0,
    };
    for px in rgba.as_chunks_mut::<4>().0.iter_mut() {
        let mut r = transfer.to_linear(px[0] as f32 / 255.0) * scale;
        let mut g = transfer.to_linear(px[1] as f32 / 255.0) * scale;
        let mut b = transfer.to_linear(px[2] as f32 / 255.0) * scale;
        if bt2020_primaries {
            let (sr, sg, sb) = bt2020_to_srgb_linear(r, g, b);
            r = sr.max(0.0);
            g = sg.max(0.0);
            b = sb.max(0.0);
        }
        // Luminance-preserving Reinhard tone mapping for values > 1.0
        if matches!(transfer, TransferFunction::PqSt2084 | TransferFunction::Hlg) {
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            if lum > 1e-6 {
                let mapped = lum / (1.0 + lum);
                let ratio = mapped / lum;
                r *= ratio;
                g *= ratio;
                b *= ratio;
            }
        }
        px[0] = (TransferFunction::linear_to_srgb(r) * 255.0 + 0.5) as u8;
        px[1] = (TransferFunction::linear_to_srgb(g) * 255.0 + 0.5) as u8;
        px[2] = (TransferFunction::linear_to_srgb(b) * 255.0 + 0.5) as u8;
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// 12. AVIF Grid Tile Compositor
// ─────────────────────────────────────────────────────────────────────────────

/// Composes decoded RGBA8 tiles (in row-major order) for an AVIF `grid` derived image
/// into a single RGBA8 output buffer of `grid.output_width x grid.output_height`.
pub fn compose_avif_grid(
    grid: ImageGrid,
    tile_w: u32,
    tile_h: u32,
    tiles: &[&[u8]],
) -> Result<Vec<u8>, AvifError> {
    let expected_tiles = (grid.rows as usize) * (grid.columns as usize);
    if tiles.len() < expected_tiles {
        return Err(AvifError::InvalidGrid("fewer tiles than rows * columns"));
    }
    let out_w = grid.output_width;
    let out_h = grid.output_height;
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];

    for r in 0..grid.rows as u32 {
        for c in 0..grid.columns as u32 {
            let tile_idx = (r * grid.columns as u32 + c) as usize;
            let tile = tiles[tile_idx];
            if tile.len() < (tile_w as usize) * (tile_h as usize) * 4 {
                return Err(AvifError::InvalidGrid("tile buffer too small"));
            }
            let dst_x0 = c * tile_w;
            let dst_y0 = r * tile_h;
            if dst_x0 >= out_w || dst_y0 >= out_h {
                continue;
            }
            let copy_w = tile_w.min(out_w - dst_x0) as usize;
            let copy_h = tile_h.min(out_h - dst_y0) as usize;
            for ty in 0..copy_h {
                let src_off = ty * (tile_w as usize) * 4;
                let dst_off = ((dst_y0 as usize + ty) * (out_w as usize) + dst_x0 as usize) * 4;
                out[dst_off..dst_off + copy_w * 4]
                    .copy_from_slice(&tile[src_off..src_off + copy_w * 4]);
            }
        }
    }

    Ok(out)
}
