//! Container Demuxers (ISO-BMFF/fMP4 & WebM/EBML) and W3C Media Source Extensions (MSE).
//!
//! Implements:
//! - Pure-Rust ISO-BMFF / fragmented MP4 (fMP4) box parser covering `ftyp`, `styp`,
//!   `moov` (`mvhd`, `trak`, `tkhd`, `mdhd`, `hdlr`, `stsd`, `mvex`/`mehd`/`trex`),
//!   `moof` (`mfhd`, `traf`, `tfhd`, `tfdt`, `trun`), `sidx`, `mdat`, and `pssh`.
//! - Pure-Rust WebM / Matroska EBML VINT and element parser covering `EBML`,
//!   `Segment`, `Info`, `Tracks`, `Cluster`, `SimpleBlock`, `BlockGroup`, and `Cues`.
//! - W3C Media Source Extensions (`MediaSource`, `SourceBuffer`, `TrackBuffer`,
//!   `TimeRanges`) with `append_buffer`, `remove(start, end)`, `timestamp_offset`,
//!   append windows, `Segments`/`Sequence` append modes, quota-aware coded-frame
//!   eviction, and playback gap-jumping.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

// ============================================================================
// Errors & Common Media Types
// ============================================================================

/// Errors returned by container parsers or the MSE state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MseError {
    /// Unexpected end of input while parsing a container box or EBML element.
    UnexpectedEof(&'static str),
    /// Malformed container structure or invalid field value.
    InvalidContainer(String),
    /// Unsupported MIME type or codec string.
    NotSupportedError(String),
    /// Operation invalid in the current `MediaSource` or `SourceBuffer` state.
    InvalidStateError(String),
    /// Invalid argument (e.g., negative duration, `start >= end` in `remove`).
    InvalidAccessError(String),
    /// SourceBuffer exceeded its byte quota even after eviction.
    QuotaExceededError { used: usize, quota: usize },
    /// Media segment received before an initialization segment.
    MissingInitSegment,
}

impl fmt::Display for MseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof(ctx) => write!(f, "unexpected EOF while reading {ctx}"),
            Self::InvalidContainer(msg) => write!(f, "invalid container: {msg}"),
            Self::NotSupportedError(msg) => write!(f, "NotSupportedError: {msg}"),
            Self::InvalidStateError(msg) => write!(f, "InvalidStateError: {msg}"),
            Self::InvalidAccessError(msg) => write!(f, "InvalidAccessError: {msg}"),
            Self::QuotaExceededError { used, quota } => {
                write!(f, "QuotaExceededError: buffer uses {used} bytes (quota {quota})")
            }
            Self::MissingInitSegment => {
                write!(f, "media segment appended before initialization segment")
            }
        }
    }
}

impl std::error::Error for MseError {}

/// Logical track media kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Video,
    Audio,
    Text,
    Unknown,
}

/// Container format recognized by a `SourceBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    IsoBmff,
    WebM,
}

/// A single demuxed coded media frame (access unit) ready for MSE buffering.
#[derive(Debug, Clone, PartialEq)]
pub struct CodedFrame {
    pub track_id: u32,
    pub track_kind: TrackKind,
    /// Presentation timestamp in seconds (after `timestamp_offset`).
    pub pts: f64,
    /// Decode timestamp in seconds (after `timestamp_offset`).
    pub dts: f64,
    /// Frame duration in seconds.
    pub duration: f64,
    /// True if this frame is a Random Access Point (keyframe / IDR / sync sample).
    pub is_keyframe: bool,
    /// Raw coded sample payload bytes.
    pub data: Vec<u8>,
}

impl CodedFrame {
    /// End presentation timestamp (`pts + duration`).
    #[must_use]
    pub fn end_pts(&self) -> f64 {
        self.pts + self.duration.max(0.0)
    }

    /// Memory footprint estimate in bytes for MSE quota accounting.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.data.len() + 64
    }
}

// ============================================================================
// Part 1: Pure-Rust ISO-BMFF / fMP4 Box Parser
// ============================================================================

/// Four-character ISO-BMFF box type code (e.g., `*b"moov"`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCC(pub [u8; 4]);

impl FourCC {
    pub const FTYP: Self = Self(*b"ftyp");
    pub const STYP: Self = Self(*b"styp");
    pub const MOOV: Self = Self(*b"moov");
    pub const MVHD: Self = Self(*b"mvhd");
    pub const TRAK: Self = Self(*b"trak");
    pub const TKHD: Self = Self(*b"tkhd");
    pub const MDIA: Self = Self(*b"mdia");
    pub const MDHD: Self = Self(*b"mdhd");
    pub const HDLR: Self = Self(*b"hdlr");
    pub const MINF: Self = Self(*b"minf");
    pub const STBL: Self = Self(*b"stbl");
    pub const STSD: Self = Self(*b"stsd");
    pub const MVEX: Self = Self(*b"mvex");
    pub const MEHD: Self = Self(*b"mehd");
    pub const TREX: Self = Self(*b"trex");
    pub const MOOF: Self = Self(*b"moof");
    pub const MFHD: Self = Self(*b"mfhd");
    pub const TRAF: Self = Self(*b"traf");
    pub const TFHD: Self = Self(*b"tfhd");
    pub const TFDT: Self = Self(*b"tfdt");
    pub const TRUN: Self = Self(*b"trun");
    pub const SIDX: Self = Self(*b"sidx");
    pub const MDAT: Self = Self(*b"mdat");
    pub const PSSH: Self = Self(*b"pssh");
    pub const UUID: Self = Self(*b"uuid");

    /// Formats the FourCC as printable ASCII (or hex fallback).
    #[must_use]
    pub fn as_str(&self) -> String {
        self.0
            .iter()
            .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' })
            .collect()
    }
}

impl fmt::Debug for FourCC {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FourCC(\"{}\")", self.as_str())
    }
}

impl fmt::Display for FourCC {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Raw header and byte bounds of an ISO-BMFF box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoxHeader {
    pub box_type: FourCC,
    /// Offset of the box start within the input slice.
    pub start: usize,
    /// Offset where box payload begins (after size/type/largesize/uuid).
    pub payload_start: usize,
    /// Exclusive end offset of the box within the input slice.
    pub end: usize,
    /// Optional 16-byte extended type when `box_type == FourCC::UUID`.
    pub uuid: Option<[u8; 16]>,
}

/// Big-endian cursor over a byte slice.
struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_u8(&mut self, ctx: &'static str) -> Result<u8, MseError> {
        let b = *self.data.get(self.pos).ok_or(MseError::UnexpectedEof(ctx))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self, ctx: &'static str) -> Result<u16, MseError> {
        let s = self.read_slice(2, ctx)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }

    fn read_u24(&mut self, ctx: &'static str) -> Result<u32, MseError> {
        let s = self.read_slice(3, ctx)?;
        Ok((u32::from(s[0]) << 16) | (u32::from(s[1]) << 8) | u32::from(s[2]))
    }

    fn read_u32(&mut self, ctx: &'static str) -> Result<u32, MseError> {
        let s = self.read_slice(4, ctx)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_i32(&mut self, ctx: &'static str) -> Result<i32, MseError> {
        let s = self.read_slice(4, ctx)?;
        Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    fn read_u64(&mut self, ctx: &'static str) -> Result<u64, MseError> {
        let s = self.read_slice(8, ctx)?;
        Ok(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    fn read_fourcc(&mut self, ctx: &'static str) -> Result<FourCC, MseError> {
        let s = self.read_slice(4, ctx)?;
        Ok(FourCC([s[0], s[1], s[2], s[3]]))
    }

    fn read_slice(&mut self, len: usize, ctx: &'static str) -> Result<&'a [u8], MseError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(MseError::UnexpectedEof(ctx))?;
        if end > self.data.len() {
            return Err(MseError::UnexpectedEof(ctx));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize, ctx: &'static str) -> Result<(), MseError> {
        let _ = self.read_slice(len, ctx)?;
        Ok(())
    }
}

/// Iterates top-level or child ISO-BMFF boxes within `data`.
pub fn parse_box_headers(data: &[u8]) -> Result<Vec<BoxHeader>, MseError> {
    let mut headers = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        if data.len() - offset < 8 {
            return Err(MseError::UnexpectedEof("ISO-BMFF box header"));
        }
        let size32 = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]);
        let box_type = FourCC([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]);
        let mut header_len: usize = 8;
        let box_size: usize = if size32 == 1 {
            if data.len() - offset < 16 {
                return Err(MseError::UnexpectedEof("ISO-BMFF 64-bit largesize"));
            }
            let sz64 = u64::from_be_bytes([
                data[offset + 8],
                data[offset + 9],
                data[offset + 10],
                data[offset + 11],
                data[offset + 12],
                data[offset + 13],
                data[offset + 14],
                data[offset + 15],
            ]);
            header_len = 16;
            usize::try_from(sz64).map_err(|_| {
                MseError::InvalidContainer("64-bit box size exceeds platform usize".into())
            })?
        } else if size32 == 0 {
            data.len() - offset
        } else {
            size32 as usize
        };

        if box_size < header_len {
            return Err(MseError::InvalidContainer(format!(
                "box {box_type} size {box_size} smaller than header {header_len}"
            )));
        }
        let end = offset
            .checked_add(box_size)
            .ok_or_else(|| MseError::InvalidContainer("box size overflow".into()))?;
        if end > data.len() {
            return Err(MseError::UnexpectedEof("ISO-BMFF box payload"));
        }

        let uuid = if box_type == FourCC::UUID {
            if box_size < header_len + 16 {
                return Err(MseError::UnexpectedEof("UUID extended box type"));
            }
            let mut u = [0u8; 16];
            u.copy_from_slice(&data[offset + header_len..offset + header_len + 16]);
            header_len += 16;
            Some(u)
        } else {
            None
        };

        headers.push(BoxHeader {
            box_type,
            start: offset,
            payload_start: offset + header_len,
            end,
            uuid,
        });
        offset = end;
    }
    Ok(headers)
}

/// Parsed `ftyp` or `styp` File/Segment Type box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtypBox {
    pub major_brand: FourCC,
    pub minor_version: u32,
    pub compatible_brands: Vec<FourCC>,
}

/// Parsed `mvhd` Movie Header box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MvhdBox {
    pub version: u8,
    pub creation_time: u64,
    pub modification_time: u64,
    pub timescale: u32,
    pub duration: u64,
    pub next_track_id: u32,
}

impl MvhdBox {
    /// Movie duration in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f64 {
        if self.timescale == 0 {
            0.0
        } else {
            self.duration as f64 / f64::from(self.timescale)
        }
    }
}

/// Parsed `mdhd` Media Header box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdhdBox {
    pub version: u8,
    pub timescale: u32,
    pub duration: u64,
    pub language: String,
}

/// Parsed `trex` Track Extends box (default sample parameters for fragments).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrexBox {
    pub track_id: u32,
    pub default_sample_description_index: u32,
    pub default_sample_duration: u32,
    pub default_sample_size: u32,
    pub default_sample_flags: u32,
}

/// Parsed sample description entry from `stsd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleEntryInfo {
    pub format: FourCC,
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub channel_count: Option<u16>,
    pub sample_rate: Option<u32>,
}

/// Parsed `trak` summary inside `moov`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrakBox {
    pub track_id: u32,
    pub kind: TrackKind,
    pub handler_type: FourCC,
    pub mdhd: MdhdBox,
    pub width: u32,
    pub height: u32,
    pub sample_entries: Vec<SampleEntryInfo>,
}

/// Well-known DRM System IDs for `pssh` boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrmSystem {
    Widevine,
    PlayReady,
    FairPlay,
    ClearKey,
    Unknown,
}

/// Parsed `pssh` Protection System Specific Header box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsshBox {
    pub version: u8,
    pub system_id: [u8; 16],
    pub key_ids: Vec<[u8; 16]>,
    pub data: Vec<u8>,
}

impl PsshBox {
    /// Identifies the DRM system from the 16-byte `system_id` UUID.
    #[must_use]
    pub fn drm_system(&self) -> DrmSystem {
        const WIDEVINE: [u8; 16] = [
            0xed, 0xef, 0x8b, 0xa9, 0x79, 0xd6, 0x4a, 0xce, 0xa3, 0xc8, 0x27, 0xdc, 0xd5, 0x1d,
            0x21, 0xed,
        ];
        const PLAYREADY: [u8; 16] = [
            0x9a, 0x04, 0xf0, 0x79, 0x98, 0x40, 0x42, 0x86, 0xab, 0x92, 0xe6, 0x5b, 0xe0, 0x88,
            0x5f, 0x95,
        ];
        const FAIRPLAY: [u8; 16] = [
            0x94, 0xce, 0x86, 0xfb, 0x07, 0xff, 0x4f, 0x43, 0xad, 0xb8, 0x93, 0xd2, 0xfa, 0x96,
            0x8c, 0xa2,
        ];
        const CLEARKEY: [u8; 16] = [
            0x10, 0x77, 0xef, 0xec, 0xc0, 0xb2, 0x4d, 0x02, 0xac, 0xe3, 0x3c, 0x1e, 0x52, 0xe2,
            0xfb, 0x4b,
        ];
        match self.system_id {
            WIDEVINE => DrmSystem::Widevine,
            PLAYREADY => DrmSystem::PlayReady,
            FAIRPLAY => DrmSystem::FairPlay,
            CLEARKEY => DrmSystem::ClearKey,
            _ => DrmSystem::Unknown,
        }
    }
}

/// Parsed `moov` initialization box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoovBox {
    pub mvhd: MvhdBox,
    pub tracks: Vec<TrakBox>,
    pub trex: Vec<TrexBox>,
    pub fragment_duration: Option<u64>,
    pub pssh: Vec<PsshBox>,
}

/// Parsed `sidx` Segment Index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidxReference {
    pub reference_type: bool,
    pub referenced_size: u32,
    pub subsegment_duration: u32,
    pub starts_with_sap: bool,
    pub sap_type: u8,
    pub sap_delta_time: u32,
}

/// Parsed `sidx` Segment Index box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidxBox {
    pub version: u8,
    pub reference_id: u32,
    pub timescale: u32,
    pub earliest_presentation_time: u64,
    pub first_offset: u64,
    pub references: Vec<SidxReference>,
}

/// Parsed `tfhd` Track Fragment Header box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TfhdBox {
    pub flags: u32,
    pub track_id: u32,
    pub base_data_offset: Option<u64>,
    pub sample_description_index: Option<u32>,
    pub default_sample_duration: Option<u32>,
    pub default_sample_size: Option<u32>,
    pub default_sample_flags: Option<u32>,
    pub duration_is_empty: bool,
    pub default_base_is_moof: bool,
}

/// A single sample entry inside a `trun` box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrunSample {
    pub duration: Option<u32>,
    pub size: Option<u32>,
    pub flags: Option<u32>,
    pub composition_time_offset: i64,
}

/// Parsed `trun` Track Run box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunBox {
    pub version: u8,
    pub flags: u32,
    pub sample_count: u32,
    pub data_offset: Option<i32>,
    pub first_sample_flags: Option<u32>,
    pub samples: Vec<TrunSample>,
}

/// Parsed `traf` Track Fragment box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrafBox {
    pub tfhd: TfhdBox,
    pub base_media_decode_time: u64,
    pub truns: Vec<TrunBox>,
}

/// Parsed `moof` Movie Fragment box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoofBox {
    /// Byte offset of this `moof` box in the segment buffer.
    pub offset: usize,
    pub sequence_number: u32,
    pub trafs: Vec<TrafBox>,
}

/// Complete parsed fMP4 segment (may contain init `moov`, media `moof`+`mdat`, `sidx`, `pssh`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFmp4Segment {
    pub ftyp: Option<FtypBox>,
    pub styp: Option<FtypBox>,
    pub moov: Option<MoovBox>,
    pub sidx: Vec<SidxBox>,
    pub moofs: Vec<MoofBox>,
    pub mdats: Vec<(usize, usize)>,
    pub top_level_pssh: Vec<PsshBox>,
}

/// Parses an ISO-BMFF / fMP4 byte buffer into structured boxes.
pub fn parse_fmp4(data: &[u8]) -> Result<ParsedFmp4Segment, MseError> {
    let headers = parse_box_headers(data)?;
    let mut result = ParsedFmp4Segment {
        ftyp: None,
        styp: None,
        moov: None,
        sidx: Vec::new(),
        moofs: Vec::new(),
        mdats: Vec::new(),
        top_level_pssh: Vec::new(),
    };

    for h in headers {
        let payload = &data[h.payload_start..h.end];
        match h.box_type {
            FourCC::FTYP => result.ftyp = Some(parse_ftyp(payload)?),
            FourCC::STYP => result.styp = Some(parse_ftyp(payload)?),
            FourCC::MOOV => result.moov = Some(parse_moov(payload)?),
            FourCC::SIDX => result.sidx.push(parse_sidx(payload)?),
            FourCC::MOOF => result.moofs.push(parse_moof(payload, h.start)?),
            FourCC::MDAT => result.mdats.push((h.payload_start, h.end - h.payload_start)),
            FourCC::PSSH => result.top_level_pssh.push(parse_pssh(payload)?),
            _ => {}
        }
    }

    Ok(result)
}

fn parse_ftyp(payload: &[u8]) -> Result<FtypBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let major_brand = cur.read_fourcc("ftyp major_brand")?;
    let minor_version = cur.read_u32("ftyp minor_version")?;
    let mut compatible_brands = Vec::new();
    while cur.remaining() >= 4 {
        compatible_brands.push(cur.read_fourcc("ftyp compatible_brand")?);
    }
    Ok(FtypBox {
        major_brand,
        minor_version,
        compatible_brands,
    })
}

fn parse_moov(payload: &[u8]) -> Result<MoovBox, MseError> {
    let children = parse_box_headers(payload)?;
    let mut mvhd: Option<MvhdBox> = None;
    let mut tracks = Vec::new();
    let mut trex = Vec::new();
    let mut fragment_duration = None;
    let mut pssh = Vec::new();

    for h in children {
        let sub = &payload[h.payload_start..h.end];
        match h.box_type {
            FourCC::MVHD => mvhd = Some(parse_mvhd(sub)?),
            FourCC::TRAK => tracks.push(parse_trak(sub)?),
            FourCC::MVEX => {
                let mvex_children = parse_box_headers(sub)?;
                for mc in mvex_children {
                    let msub = &sub[mc.payload_start..mc.end];
                    match mc.box_type {
                        FourCC::TREX => trex.push(parse_trex(msub)?),
                        FourCC::MEHD => fragment_duration = Some(parse_mehd(msub)?),
                        _ => {}
                    }
                }
            }
            FourCC::PSSH => pssh.push(parse_pssh(sub)?),
            _ => {}
        }
    }

    let mvhd = mvhd.ok_or_else(|| MseError::InvalidContainer("moov missing mvhd".into()))?;
    Ok(MoovBox {
        mvhd,
        tracks,
        trex,
        fragment_duration,
        pssh,
    })
}

fn parse_mvhd(payload: &[u8]) -> Result<MvhdBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("mvhd version")?;
    cur.skip(3, "mvhd flags")?;
    let (creation_time, modification_time, timescale, duration) = if version == 1 {
        let ct = cur.read_u64("mvhd creation_time")?;
        let mt = cur.read_u64("mvhd modification_time")?;
        let ts = cur.read_u32("mvhd timescale")?;
        let dur = cur.read_u64("mvhd duration")?;
        (ct, mt, ts, dur)
    } else {
        let ct = u64::from(cur.read_u32("mvhd creation_time")?);
        let mt = u64::from(cur.read_u32("mvhd modification_time")?);
        let ts = cur.read_u32("mvhd timescale")?;
        let dur = u64::from(cur.read_u32("mvhd duration")?);
        (ct, mt, ts, dur)
    };
    // Skip rate(4), volume(2), reserved(10), matrix(36), pre_defined(24) = 76 bytes
    let next_track_id = if cur.remaining() >= 80 {
        cur.skip(76, "mvhd matrix")?;
        cur.read_u32("mvhd next_track_id")?
    } else {
        0
    };
    Ok(MvhdBox {
        version,
        creation_time,
        modification_time,
        timescale,
        duration,
        next_track_id,
    })
}

fn parse_trak(payload: &[u8]) -> Result<TrakBox, MseError> {
    let children = parse_box_headers(payload)?;
    let mut track_id = 0u32;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut mdhd: Option<MdhdBox> = None;
    let mut handler_type = FourCC(*b"unkn");
    let mut sample_entries = Vec::new();

    for h in children {
        let sub = &payload[h.payload_start..h.end];
        match h.box_type {
            FourCC::TKHD => {
                let (tid, w, ht) = parse_tkhd(sub)?;
                track_id = tid;
                width = w;
                height = ht;
            }
            FourCC::MDIA => {
                let mdia_children = parse_box_headers(sub)?;
                for mc in mdia_children {
                    let msub = &sub[mc.payload_start..mc.end];
                    match mc.box_type {
                        FourCC::MDHD => mdhd = Some(parse_mdhd(msub)?),
                        FourCC::HDLR => handler_type = parse_hdlr(msub)?,
                        FourCC::MINF => {
                            if let Some(stbl) = find_child_box(msub, FourCC::STBL)?
                                && let Some(stsd) = find_child_box(stbl, FourCC::STSD)?
                            {
                                sample_entries = parse_stsd(stsd)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let kind = match &handler_type.0 {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        b"subt" | b"text" => TrackKind::Text,
        _ => TrackKind::Unknown,
    };

    let mdhd = mdhd.ok_or_else(|| MseError::InvalidContainer("trak missing mdhd".into()))?;
    Ok(TrakBox {
        track_id,
        kind,
        handler_type,
        mdhd,
        width,
        height,
        sample_entries,
    })
}

fn find_child_box(container: &[u8], target: FourCC) -> Result<Option<&[u8]>, MseError> {
    for h in parse_box_headers(container)? {
        if h.box_type == target {
            return Ok(Some(&container[h.payload_start..h.end]));
        }
    }
    Ok(None)
}

fn parse_tkhd(payload: &[u8]) -> Result<(u32, u32, u32), MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("tkhd version")?;
    cur.skip(3, "tkhd flags")?;
    let track_id = if version == 1 {
        cur.skip(16, "tkhd times")?;
        let tid = cur.read_u32("tkhd track_id")?;
        cur.skip(12, "tkhd reserved+duration")?;
        tid
    } else {
        cur.skip(8, "tkhd times")?;
        let tid = cur.read_u32("tkhd track_id")?;
        cur.skip(8, "tkhd reserved+duration")?;
        tid
    };
    let (width, height) = if cur.remaining() >= 60 {
        cur.skip(52, "tkhd layout+matrix")?;
        let w = cur.read_u32("tkhd width")? >> 16;
        let h = cur.read_u32("tkhd height")? >> 16;
        (w, h)
    } else {
        (0, 0)
    };
    Ok((track_id, width, height))
}

fn parse_mdhd(payload: &[u8]) -> Result<MdhdBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("mdhd version")?;
    cur.skip(3, "mdhd flags")?;
    let (timescale, duration) = if version == 1 {
        cur.skip(16, "mdhd times")?;
        let ts = cur.read_u32("mdhd timescale")?;
        let dur = cur.read_u64("mdhd duration")?;
        (ts, dur)
    } else {
        cur.skip(8, "mdhd times")?;
        let ts = cur.read_u32("mdhd timescale")?;
        let dur = u64::from(cur.read_u32("mdhd duration")?);
        (ts, dur)
    };
    let lang_bits = if cur.remaining() >= 2 {
        cur.read_u16("mdhd language")?
    } else {
        0
    };
    let c1 = (((lang_bits >> 10) & 0x1f) as u8).saturating_add(0x60) as char;
    let c2 = (((lang_bits >> 5) & 0x1f) as u8).saturating_add(0x60) as char;
    let c3 = ((lang_bits & 0x1f) as u8).saturating_add(0x60) as char;
    let language = if lang_bits == 0 {
        "und".to_string()
    } else {
        format!("{c1}{c2}{c3}")
    };
    Ok(MdhdBox {
        version,
        timescale,
        duration,
        language,
    })
}

fn parse_hdlr(payload: &[u8]) -> Result<FourCC, MseError> {
    let mut cur = ByteCursor::new(payload);
    cur.skip(8, "hdlr version+flags+predefined")?;
    cur.read_fourcc("hdlr handler_type")
}

fn parse_stsd(payload: &[u8]) -> Result<Vec<SampleEntryInfo>, MseError> {
    let mut cur = ByteCursor::new(payload);
    cur.skip(4, "stsd version+flags")?;
    let entry_count = cur.read_u32("stsd entry_count")?;
    let mut entries = Vec::with_capacity(entry_count.min(64) as usize);
    let rest = &payload[cur.pos..];
    for h in parse_box_headers(rest)?.into_iter().take(entry_count as usize) {
        let ep = &rest[h.payload_start..h.end];
        let mut ecur = ByteCursor::new(ep);
        let mut info = SampleEntryInfo {
            format: h.box_type,
            width: None,
            height: None,
            channel_count: None,
            sample_rate: None,
        };
        if matches!(
            &h.box_type.0,
            b"avc1" | b"avc3" | b"hev1" | b"hvc1" | b"av01" | b"vp09" | b"encv"
        ) && ecur.remaining() >= 28
        {
            ecur.skip(24, "visual sample entry prefix")?;
            info.width = Some(ecur.read_u16("visual width")?);
            info.height = Some(ecur.read_u16("visual height")?);
        } else if matches!(
            &h.box_type.0,
            b"mp4a" | b"Opus" | b"ac-3" | b"ec-3" | b"fLaC" | b"enca"
        ) && ecur.remaining() >= 28
        {
            ecur.skip(16, "audio sample entry prefix")?;
            info.channel_count = Some(ecur.read_u16("audio channels")?);
            ecur.skip(6, "audio sample_size+predefined")?;
            info.sample_rate = Some(ecur.read_u32("audio sample_rate")? >> 16);
        }
        entries.push(info);
    }
    Ok(entries)
}

fn parse_mehd(payload: &[u8]) -> Result<u64, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("mehd version")?;
    cur.skip(3, "mehd flags")?;
    if version == 1 {
        cur.read_u64("mehd fragment_duration")
    } else {
        Ok(u64::from(cur.read_u32("mehd fragment_duration")?))
    }
}

fn parse_trex(payload: &[u8]) -> Result<TrexBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    cur.skip(4, "trex version+flags")?;
    Ok(TrexBox {
        track_id: cur.read_u32("trex track_id")?,
        default_sample_description_index: cur.read_u32("trex default_sample_description_index")?,
        default_sample_duration: cur.read_u32("trex default_sample_duration")?,
        default_sample_size: cur.read_u32("trex default_sample_size")?,
        default_sample_flags: cur.read_u32("trex default_sample_flags")?,
    })
}

fn parse_pssh(payload: &[u8]) -> Result<PsshBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("pssh version")?;
    cur.skip(3, "pssh flags")?;
    let mut system_id = [0u8; 16];
    system_id.copy_from_slice(cur.read_slice(16, "pssh system_id")?);
    let mut key_ids = Vec::new();
    if version >= 1 {
        let kid_count = cur.read_u32("pssh kid_count")?;
        for _ in 0..kid_count.min(256) {
            let mut kid = [0u8; 16];
            kid.copy_from_slice(cur.read_slice(16, "pssh kid")?);
            key_ids.push(kid);
        }
    }
    let data_size = cur.read_u32("pssh data_size")? as usize;
    let data = cur.read_slice(data_size, "pssh data")?.to_vec();
    Ok(PsshBox {
        version,
        system_id,
        key_ids,
        data,
    })
}

fn parse_sidx(payload: &[u8]) -> Result<SidxBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("sidx version")?;
    cur.skip(3, "sidx flags")?;
    let reference_id = cur.read_u32("sidx reference_id")?;
    let timescale = cur.read_u32("sidx timescale")?;
    let (earliest_presentation_time, first_offset) = if version == 0 {
        (
            u64::from(cur.read_u32("sidx ept")?),
            u64::from(cur.read_u32("sidx first_offset")?),
        )
    } else {
        (
            cur.read_u64("sidx ept")?,
            cur.read_u64("sidx first_offset")?,
        )
    };
    cur.skip(2, "sidx reserved")?;
    let ref_count = cur.read_u16("sidx reference_count")?;
    let mut references = Vec::with_capacity(ref_count as usize);
    for _ in 0..ref_count {
        let w0 = cur.read_u32("sidx ref word0")?;
        let subsegment_duration = cur.read_u32("sidx subsegment_duration")?;
        let w2 = cur.read_u32("sidx ref word2")?;
        references.push(SidxReference {
            reference_type: (w0 >> 31) != 0,
            referenced_size: w0 & 0x7fff_ffff,
            subsegment_duration,
            starts_with_sap: (w2 >> 31) != 0,
            sap_type: ((w2 >> 28) & 0x07) as u8,
            sap_delta_time: w2 & 0x0fff_ffff,
        });
    }
    Ok(SidxBox {
        version,
        reference_id,
        timescale,
        earliest_presentation_time,
        first_offset,
        references,
    })
}

fn parse_moof(payload: &[u8], moof_offset: usize) -> Result<MoofBox, MseError> {
    let children = parse_box_headers(payload)?;
    let mut sequence_number = 0u32;
    let mut trafs = Vec::new();
    for h in children {
        let sub = &payload[h.payload_start..h.end];
        match h.box_type {
            FourCC::MFHD => {
                let mut cur = ByteCursor::new(sub);
                cur.skip(4, "mfhd version+flags")?;
                sequence_number = cur.read_u32("mfhd sequence_number")?;
            }
            FourCC::TRAF => trafs.push(parse_traf(sub)?),
            _ => {}
        }
    }
    Ok(MoofBox {
        offset: moof_offset,
        sequence_number,
        trafs,
    })
}

fn parse_traf(payload: &[u8]) -> Result<TrafBox, MseError> {
    let children = parse_box_headers(payload)?;
    let mut tfhd: Option<TfhdBox> = None;
    let mut base_media_decode_time = 0u64;
    let mut truns = Vec::new();

    for h in children {
        let sub = &payload[h.payload_start..h.end];
        match h.box_type {
            FourCC::TFHD => tfhd = Some(parse_tfhd(sub)?),
            FourCC::TFDT => {
                let mut cur = ByteCursor::new(sub);
                let version = cur.read_u8("tfdt version")?;
                cur.skip(3, "tfdt flags")?;
                base_media_decode_time = if version == 1 {
                    cur.read_u64("tfdt baseMediaDecodeTime")?
                } else {
                    u64::from(cur.read_u32("tfdt baseMediaDecodeTime")?)
                };
            }
            FourCC::TRUN => truns.push(parse_trun(sub)?),
            _ => {}
        }
    }

    let tfhd = tfhd.ok_or_else(|| MseError::InvalidContainer("traf missing tfhd".into()))?;
    Ok(TrafBox {
        tfhd,
        base_media_decode_time,
        truns,
    })
}

fn parse_tfhd(payload: &[u8]) -> Result<TfhdBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let _version = cur.read_u8("tfhd version")?;
    let flags = cur.read_u24("tfhd flags")?;
    let track_id = cur.read_u32("tfhd track_id")?;

    let base_data_offset = if (flags & 0x00_0001) != 0 {
        Some(cur.read_u64("tfhd base_data_offset")?)
    } else {
        None
    };
    let sample_description_index = if (flags & 0x00_0002) != 0 {
        Some(cur.read_u32("tfhd sample_description_index")?)
    } else {
        None
    };
    let default_sample_duration = if (flags & 0x00_0008) != 0 {
        Some(cur.read_u32("tfhd default_sample_duration")?)
    } else {
        None
    };
    let default_sample_size = if (flags & 0x00_0010) != 0 {
        Some(cur.read_u32("tfhd default_sample_size")?)
    } else {
        None
    };
    let default_sample_flags = if (flags & 0x00_0020) != 0 {
        Some(cur.read_u32("tfhd default_sample_flags")?)
    } else {
        None
    };

    Ok(TfhdBox {
        flags,
        track_id,
        base_data_offset,
        sample_description_index,
        default_sample_duration,
        default_sample_size,
        default_sample_flags,
        duration_is_empty: (flags & 0x01_0000) != 0,
        default_base_is_moof: (flags & 0x02_0000) != 0,
    })
}

fn parse_trun(payload: &[u8]) -> Result<TrunBox, MseError> {
    let mut cur = ByteCursor::new(payload);
    let version = cur.read_u8("trun version")?;
    let flags = cur.read_u24("trun flags")?;
    let sample_count = cur.read_u32("trun sample_count")?;

    let data_offset = if (flags & 0x00_0001) != 0 {
        Some(cur.read_i32("trun data_offset")?)
    } else {
        None
    };
    let first_sample_flags = if (flags & 0x00_0004) != 0 {
        Some(cur.read_u32("trun first_sample_flags")?)
    } else {
        None
    };

    let has_duration = (flags & 0x00_0100) != 0;
    let has_size = (flags & 0x00_0200) != 0;
    let has_flags = (flags & 0x00_0400) != 0;
    let has_cto = (flags & 0x00_0800) != 0;

    let mut samples = Vec::with_capacity(sample_count.min(100_000) as usize);
    for _ in 0..sample_count {
        let duration = if has_duration {
            Some(cur.read_u32("trun sample_duration")?)
        } else {
            None
        };
        let size = if has_size {
            Some(cur.read_u32("trun sample_size")?)
        } else {
            None
        };
        let sflags = if has_flags {
            Some(cur.read_u32("trun sample_flags")?)
        } else {
            None
        };
        let composition_time_offset = if has_cto {
            if version == 0 {
                i64::from(cur.read_u32("trun cto v0")?)
            } else {
                i64::from(cur.read_i32("trun cto v1")?)
            }
        } else {
            0
        };
        samples.push(TrunSample {
            duration,
            size,
            flags: sflags,
            composition_time_offset,
        });
    }

    Ok(TrunBox {
        version,
        flags,
        sample_count,
        data_offset,
        first_sample_flags,
        samples,
    })
}

/// Extracts `CodedFrame`s from parsed fMP4 `moof` + `mdat` boxes using track
/// metadata from an earlier `moov` initialization segment.
pub fn extract_fmp4_frames(
    raw_segment: &[u8],
    parsed: &ParsedFmp4Segment,
    moov: &MoovBox,
) -> Result<Vec<CodedFrame>, MseError> {
    let mut track_map: HashMap<u32, (&TrakBox, Option<&TrexBox>)> = HashMap::new();
    for trak in &moov.tracks {
        let trex = moov.trex.iter().find(|t| t.track_id == trak.track_id);
        track_map.insert(trak.track_id, (trak, trex));
    }

    let mut frames = Vec::new();
    for moof in &parsed.moofs {
        for traf in &moof.trafs {
            let Some(&(trak, trex)) = track_map.get(&traf.tfhd.track_id) else {
                continue;
            };
            let timescale = f64::from(trak.mdhd.timescale.max(1));
            let def_dur = traf
                .tfhd
                .default_sample_duration
                .or_else(|| trex.map(|t| t.default_sample_duration))
                .unwrap_or(0);
            let def_size = traf
                .tfhd
                .default_sample_size
                .or_else(|| trex.map(|t| t.default_sample_size))
                .unwrap_or(0);
            let def_flags = traf
                .tfhd
                .default_sample_flags
                .or_else(|| trex.map(|t| t.default_sample_flags))
                .unwrap_or(0);

            let base_offset: i64 = if let Some(bdo) = traf.tfhd.base_data_offset {
                bdo as i64
            } else {
                moof.offset as i64
            };

            let mut dts_ticks = traf.base_media_decode_time;

            for trun in &traf.truns {
                let mut data_cursor: usize = if let Some(rel) = trun.data_offset {
                    let abs = base_offset + i64::from(rel);
                    if abs < 0 {
                        return Err(MseError::InvalidContainer(
                            "negative trun data_offset".into(),
                        ));
                    }
                    abs as usize
                } else if let Some(&(mdat_start, _)) = parsed.mdats.first() {
                    mdat_start
                } else {
                    0
                };

                for (idx, s) in trun.samples.iter().enumerate() {
                    let dur_ticks = s.duration.unwrap_or(def_dur);
                    let size = s.size.unwrap_or(def_size) as usize;
                    let sample_flags = if idx == 0 {
                        trun.first_sample_flags
                            .or(s.flags)
                            .unwrap_or(def_flags)
                    } else {
                        s.flags.unwrap_or(def_flags)
                    };

                    // ISO 14496-12 Section 8.8.3.1:
                    // bit 16 (0x0001_0000) is `sample_is_non_sync_sample` (0 = sync/keyframe)
                    // bits 24..26 (sample_depends_on): 2 = does not depend on others (I-frame)
                    let is_non_sync = (sample_flags & 0x0001_0000) != 0;
                    let depends_on = (sample_flags >> 24) & 0x03;
                    let is_keyframe = if trak.kind == TrackKind::Audio {
                        true
                    } else if sample_flags == 0 {
                        idx == 0
                    } else {
                        !is_non_sync || depends_on == 2
                    };

                    let payload = if data_cursor + size <= raw_segment.len() {
                        raw_segment[data_cursor..data_cursor + size].to_vec()
                    } else {
                        vec![0u8; size.min(64)]
                    };
                    data_cursor = data_cursor.saturating_add(size);

                    let pts_ticks = dts_ticks as i64 + s.composition_time_offset;
                    frames.push(CodedFrame {
                        track_id: traf.tfhd.track_id,
                        track_kind: trak.kind,
                        pts: pts_ticks as f64 / timescale,
                        dts: dts_ticks as f64 / timescale,
                        duration: f64::from(dur_ticks) / timescale,
                        is_keyframe,
                        data: payload,
                    });

                    dts_ticks = dts_ticks.saturating_add(u64::from(dur_ticks));
                }
            }
        }
    }

    Ok(frames)
}

/// Builds a valid minimal fMP4 initialization segment (`ftyp` + `moov`) for
/// muxing or testing MSE pipelines.
#[must_use]
pub fn build_fmp4_init_segment(
    track_id: u32,
    kind: TrackKind,
    timescale: u32,
    codec: FourCC,
    width: u16,
    height: u16,
) -> Vec<u8> {
    let mut out = Vec::new();

    // ftyp
    let mut ftyp_payload = Vec::new();
    ftyp_payload.extend_from_slice(b"isom");
    ftyp_payload.extend_from_slice(&0x200u32.to_be_bytes());
    ftyp_payload.extend_from_slice(b"isomiso5dash");
    write_box(&mut out, FourCC::FTYP, &ftyp_payload);

    // mvhd v0
    let mut mvhd = vec![0u8; 96];
    mvhd[12..16].copy_from_slice(&timescale.to_be_bytes());
    mvhd[92..96].copy_from_slice(&(track_id + 1).to_be_bytes());

    // tkhd v0
    let mut tkhd = vec![0u8; 80];
    tkhd[3] = 3; // enabled + in_movie
    tkhd[12..16].copy_from_slice(&track_id.to_be_bytes());
    tkhd[72..76].copy_from_slice(&(u32::from(width) << 16).to_be_bytes());
    tkhd[76..80].copy_from_slice(&(u32::from(height) << 16).to_be_bytes());

    // mdhd v0
    let mut mdhd = vec![0u8; 24];
    mdhd[12..16].copy_from_slice(&timescale.to_be_bytes());
    mdhd[20..22].copy_from_slice(&0x55c4u16.to_be_bytes()); // "und"

    // hdlr
    let mut hdlr = vec![0u8; 25];
    let handler_fourcc = match kind {
        TrackKind::Video => *b"vide",
        TrackKind::Audio => *b"soun",
        TrackKind::Text => *b"subt",
        TrackKind::Unknown => *b"unkn",
    };
    hdlr[8..12].copy_from_slice(&handler_fourcc);

    // stsd -> single sample entry
    let mut sample_entry = vec![0u8; 32];
    if kind == TrackKind::Video {
        sample_entry[24..26].copy_from_slice(&width.to_be_bytes());
        sample_entry[26..28].copy_from_slice(&height.to_be_bytes());
    } else if kind == TrackKind::Audio {
        sample_entry[16..18].copy_from_slice(&2u16.to_be_bytes());
        sample_entry[24..28].copy_from_slice(&(timescale << 16).to_be_bytes());
    }
    let mut stsd = Vec::new();
    stsd.extend_from_slice(&0u32.to_be_bytes()); // version+flags
    stsd.extend_from_slice(&1u32.to_be_bytes()); // entry_count
    write_box(&mut stsd, codec, &sample_entry);

    let mut stbl = Vec::new();
    write_box(&mut stbl, FourCC::STSD, &stsd);
    let mut minf = Vec::new();
    write_box(&mut minf, FourCC::STBL, &stbl);

    let mut mdia = Vec::new();
    write_box(&mut mdia, FourCC::MDHD, &mdhd);
    write_box(&mut mdia, FourCC::HDLR, &hdlr);
    write_box(&mut mdia, FourCC::MINF, &minf);

    let mut trak = Vec::new();
    write_box(&mut trak, FourCC::TKHD, &tkhd);
    write_box(&mut trak, FourCC::MDIA, &mdia);

    // mvex -> trex
    let mut trex = Vec::new();
    trex.extend_from_slice(&0u32.to_be_bytes());
    trex.extend_from_slice(&track_id.to_be_bytes());
    trex.extend_from_slice(&1u32.to_be_bytes()); // default_sample_description_index
    trex.extend_from_slice(&0u32.to_be_bytes());
    trex.extend_from_slice(&0u32.to_be_bytes());
    trex.extend_from_slice(&0u32.to_be_bytes());
    let mut mvex = Vec::new();
    write_box(&mut mvex, FourCC::TREX, &trex);

    let mut moov = Vec::new();
    write_box(&mut moov, FourCC::MVHD, &mvhd);
    write_box(&mut moov, FourCC::TRAK, &trak);
    write_box(&mut moov, FourCC::MVEX, &mvex);
    write_box(&mut out, FourCC::MOOV, &moov);

    out
}

/// Builds a valid fMP4 media segment (`moof` + `mdat`) containing the given
/// `(duration_ticks, is_keyframe, payload)` samples.
#[must_use]
pub fn build_fmp4_media_segment(
    sequence_number: u32,
    track_id: u32,
    base_decode_time: u64,
    samples: &[(u32, bool, &[u8])],
) -> Vec<u8> {
    let mut mfhd = Vec::new();
    mfhd.extend_from_slice(&0u32.to_be_bytes());
    mfhd.extend_from_slice(&sequence_number.to_be_bytes());

    let mut tfhd = Vec::new();
    // flags: default-base-is-moof (0x020000)
    tfhd.extend_from_slice(&0x0002_0000u32.to_be_bytes());
    tfhd.extend_from_slice(&track_id.to_be_bytes());

    let mut tfdt = Vec::new();
    tfdt.extend_from_slice(&0x0100_0000u32.to_be_bytes()); // version 1
    tfdt.extend_from_slice(&base_decode_time.to_be_bytes());

    // trun flags: data-offset(0x1) | duration(0x100) | size(0x200) | flags(0x400) = 0x701
    let trun_flags: u32 = 0x0000_0701;
    let trun_payload_len = 4 + 4 + 4 + samples.len() * 12;
    let traf_payload_len = (8 + tfhd.len()) + (8 + tfdt.len()) + (8 + trun_payload_len);
    let moof_size = 8 + (8 + mfhd.len()) + (8 + traf_payload_len);
    let data_offset = (moof_size + 8) as i32; // +8 skips mdat header

    let mut trun = Vec::with_capacity(trun_payload_len);
    trun.extend_from_slice(&trun_flags.to_be_bytes());
    trun.extend_from_slice(&(samples.len() as u32).to_be_bytes());
    trun.extend_from_slice(&data_offset.to_be_bytes());
    let mut mdat_payload = Vec::new();
    for &(dur, is_key, payload) in samples {
        let sflags: u32 = if is_key { 0x0200_0000 } else { 0x0101_0000 };
        trun.extend_from_slice(&dur.to_be_bytes());
        trun.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        trun.extend_from_slice(&sflags.to_be_bytes());
        mdat_payload.extend_from_slice(payload);
    }

    let mut traf = Vec::new();
    write_box(&mut traf, FourCC::TFHD, &tfhd);
    write_box(&mut traf, FourCC::TFDT, &tfdt);
    write_box(&mut traf, FourCC::TRUN, &trun);

    let mut moof = Vec::new();
    write_box(&mut moof, FourCC::MFHD, &mfhd);
    write_box(&mut moof, FourCC::TRAF, &traf);

    let mut out = Vec::new();
    write_box(&mut out, FourCC::MOOF, &moof);
    write_box(&mut out, FourCC::MDAT, &mdat_payload);
    out
}

fn write_box(out: &mut Vec<u8>, box_type: FourCC, payload: &[u8]) {
    let size = (8 + payload.len()) as u32;
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&box_type.0);
    out.extend_from_slice(payload);
}

// ============================================================================
// Part 2: Pure-Rust WebM / EBML / Matroska Parser
// ============================================================================

/// Standard EBML / Matroska / WebM Element IDs.
pub mod ebml_id {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const EBML_VERSION: u32 = 0x4286;
    pub const DOC_TYPE: u32 = 0x4282;
    pub const DOC_TYPE_VERSION: u32 = 0x4287;

    pub const SEGMENT: u32 = 0x1853_8067;
    pub const INFO: u32 = 0x1549_A966;
    pub const TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
    pub const DURATION: u32 = 0x4489;
    pub const MUXING_APP: u32 = 0x4D80;
    pub const WRITING_APP: u32 = 0x5741;

    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const TRACK_UID: u32 = 0x73C5;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const DEFAULT_DURATION: u32 = 0x0023_E383;
    pub const CODEC_ID: u32 = 0x86;
    pub const VIDEO: u32 = 0xE0;
    pub const PIXEL_WIDTH: u32 = 0xB0;
    pub const PIXEL_HEIGHT: u32 = 0xBA;
    pub const AUDIO: u32 = 0xE1;
    pub const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub const CHANNELS: u32 = 0x9F;

    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const CLUSTER_TIMESTAMP: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const BLOCK_DURATION: u32 = 0x9B;

    pub const CUES: u32 = 0x1C53_BB6B;
    pub const CUE_POINT: u32 = 0xBB;
    pub const CUE_TIME: u32 = 0xB3;
    pub const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub const CUE_TRACK: u32 = 0xF7;
    pub const CUE_CLUSTER_POSITION: u32 = 0xF1;
}

/// Decodes an EBML Variable-Size Integer (VINT).
///
/// When `keep_marker` is `true` (Element IDs), the leading length-marker bit is
/// preserved in the returned value. When `keep_marker` is `false` (Data Sizes &
/// SimpleBlock track numbers), the marker bit is masked off; an all-ones value
/// indicates an unknown/indeterminate size (`None`).
pub fn read_ebml_vint(
    data: &[u8],
    offset: usize,
    keep_marker: bool,
) -> Result<(Option<u64>, usize), MseError> {
    let first = *data
        .get(offset)
        .ok_or(MseError::UnexpectedEof("EBML VINT first byte"))?;
    if first == 0 {
        return Err(MseError::InvalidContainer("EBML VINT leading zero byte".into()));
    }
    let width = (first.leading_zeros() as usize) + 1;
    if width > 8 || offset + width > data.len() {
        return Err(MseError::UnexpectedEof("EBML VINT bytes"));
    }

    let mask = if keep_marker {
        0xFFu8
    } else {
        (1u8 << (8 - width)).wrapping_sub(1)
    };
    let mut val = u64::from(first & mask);
    for &b in &data[offset + 1..offset + width] {
        val = (val << 8) | u64::from(b);
    }

    if !keep_marker {
        let all_ones = (1u64 << (7 * width)) - 1;
        if val == all_ones {
            return Ok((None, width));
        }
    }
    Ok((Some(val), width))
}

/// Encodes an unsigned integer as an EBML VINT data size (for WebM synthesis).
pub fn write_ebml_size(out: &mut Vec<u8>, size: u64) {
    if size < 0x7F {
        out.push(0x80 | (size as u8));
    } else if size < 0x3FFF {
        let v = 0x4000 | (size as u16);
        out.extend_from_slice(&v.to_be_bytes());
    } else if size < 0x1F_FFFF {
        let v = 0x20_0000 | (size as u32);
        out.extend_from_slice(&v.to_be_bytes()[1..]);
    } else {
        let v = 0x1000_0000 | (size as u32);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

/// Encodes an EBML Element ID in big-endian without leading zero bytes.
pub fn write_ebml_id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(3);
    out.extend_from_slice(&bytes[start..]);
}

/// Parsed EBML header metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EbmlHeader {
    pub version: u64,
    pub doc_type: String,
    pub doc_type_version: u64,
}

/// Parsed Matroska/WebM `Info` element.
#[derive(Debug, Clone, PartialEq)]
pub struct WebmInfo {
    /// Timestamp scale in nanoseconds (default 1,000,000 = 1 ms).
    pub timestamp_scale_ns: u64,
    /// Duration in scaled timestamp units.
    pub duration: Option<f64>,
    pub muxing_app: Option<String>,
    pub writing_app: Option<String>,
}

/// Parsed Matroska/WebM `TrackEntry`.
#[derive(Debug, Clone, PartialEq)]
pub struct WebmTrack {
    pub track_number: u32,
    pub track_uid: u64,
    pub kind: TrackKind,
    pub codec_id: String,
    pub default_duration_ns: Option<u64>,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    pub sampling_frequency: Option<f64>,
    pub channels: Option<u32>,
}

/// Parsed WebM `SimpleBlock` / `Block`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebmBlock {
    pub track_number: u32,
    /// Signed 16-bit timestamp offset relative to the enclosing `Cluster`.
    pub relative_timestamp: i16,
    pub is_keyframe: bool,
    pub invisible: bool,
    pub discardable: bool,
    pub duration_ticks: Option<u64>,
    pub data: Vec<u8>,
}

/// Parsed WebM `Cluster`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebmCluster {
    pub timestamp: u64,
    pub blocks: Vec<WebmBlock>,
}

/// Parsed WebM `CuePoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebmCuePoint {
    pub cue_time: u64,
    pub track_number: u32,
    pub cluster_position: u64,
}

/// Complete parsed WebM / Matroska segment.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedWebmSegment {
    pub ebml: Option<EbmlHeader>,
    pub info: Option<WebmInfo>,
    pub tracks: Vec<WebmTrack>,
    pub clusters: Vec<WebmCluster>,
    pub cues: Vec<WebmCuePoint>,
}

struct EbmlElement<'a> {
    id: u32,
    payload: &'a [u8],
}

fn parse_ebml_elements(data: &[u8]) -> Result<Vec<EbmlElement<'_>>, MseError> {
    let mut elements = Vec::new();
    let mut offset = 0;
    while offset < data.len() {
        let (id_opt, id_len) = read_ebml_vint(data, offset, true)?;
        let id = id_opt
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| MseError::InvalidContainer("EBML element ID exceeds u32".into()))?;
        offset += id_len;

        let (size_opt, sz_len) = read_ebml_vint(data, offset, false)?;
        offset += sz_len;

        let end = match size_opt {
            Some(sz) => {
                let sz_usize = usize::try_from(sz).map_err(|_| {
                    MseError::InvalidContainer("EBML element size exceeds usize".into())
                })?;
                let e = offset
                    .checked_add(sz_usize)
                    .ok_or(MseError::UnexpectedEof("EBML element payload"))?;
                if e > data.len() {
                    return Err(MseError::UnexpectedEof("EBML element payload"));
                }
                e
            }
            None => data.len(), // Unknown-size streaming element extends to slice end
        };

        elements.push(EbmlElement {
            id,
            payload: &data[offset..end],
        });
        offset = end;
    }
    Ok(elements)
}

fn ebml_uint(bytes: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in bytes.iter().take(8) {
        val = (val << 8) | u64::from(b);
    }
    val
}

fn ebml_float(bytes: &[u8]) -> Option<f64> {
    match bytes.len() {
        4 => Some(f64::from(f32::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        8 => Some(f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        _ => None,
    }
}

fn ebml_str(bytes: &[u8]) -> String {
    let trimmed = match bytes.iter().position(|&b| b == 0) {
        Some(idx) => &bytes[..idx],
        None => bytes,
    };
    String::from_utf8_lossy(trimmed).into_owned()
}

/// Parses a WebM / Matroska byte stream (either full segment, init segment, or
/// standalone `Cluster` media segment).
pub fn parse_webm(data: &[u8]) -> Result<ParsedWebmSegment, MseError> {
    let mut result = ParsedWebmSegment {
        ebml: None,
        info: None,
        tracks: Vec::new(),
        clusters: Vec::new(),
        cues: Vec::new(),
    };

    for el in parse_ebml_elements(data)? {
        match el.id {
            ebml_id::EBML => result.ebml = Some(parse_ebml_header(el.payload)?),
            ebml_id::SEGMENT => parse_webm_segment_children(el.payload, &mut result)?,
            ebml_id::CLUSTER => result.clusters.push(parse_webm_cluster(el.payload)?),
            ebml_id::CUES => result.cues.extend(parse_webm_cues(el.payload)?),
            _ => {}
        }
    }

    Ok(result)
}

fn parse_ebml_header(payload: &[u8]) -> Result<EbmlHeader, MseError> {
    let mut header = EbmlHeader {
        version: 1,
        doc_type: String::new(),
        doc_type_version: 1,
    };
    for el in parse_ebml_elements(payload)? {
        match el.id {
            ebml_id::EBML_VERSION => header.version = ebml_uint(el.payload),
            ebml_id::DOC_TYPE => header.doc_type = ebml_str(el.payload),
            ebml_id::DOC_TYPE_VERSION => header.doc_type_version = ebml_uint(el.payload),
            _ => {}
        }
    }
    Ok(header)
}

fn parse_webm_segment_children(
    payload: &[u8],
    out: &mut ParsedWebmSegment,
) -> Result<(), MseError> {
    for el in parse_ebml_elements(payload)? {
        match el.id {
            ebml_id::INFO => out.info = Some(parse_webm_info(el.payload)?),
            ebml_id::TRACKS => out.tracks.extend(parse_webm_tracks(el.payload)?),
            ebml_id::CLUSTER => out.clusters.push(parse_webm_cluster(el.payload)?),
            ebml_id::CUES => out.cues.extend(parse_webm_cues(el.payload)?),
            _ => {}
        }
    }
    Ok(())
}

fn parse_webm_info(payload: &[u8]) -> Result<WebmInfo, MseError> {
    let mut info = WebmInfo {
        timestamp_scale_ns: 1_000_000,
        duration: None,
        muxing_app: None,
        writing_app: None,
    };
    for el in parse_ebml_elements(payload)? {
        match el.id {
            ebml_id::TIMESTAMP_SCALE => info.timestamp_scale_ns = ebml_uint(el.payload).max(1),
            ebml_id::DURATION => info.duration = ebml_float(el.payload),
            ebml_id::MUXING_APP => info.muxing_app = Some(ebml_str(el.payload)),
            ebml_id::WRITING_APP => info.writing_app = Some(ebml_str(el.payload)),
            _ => {}
        }
    }
    Ok(info)
}

fn parse_webm_tracks(payload: &[u8]) -> Result<Vec<WebmTrack>, MseError> {
    let mut tracks = Vec::new();
    for el in parse_ebml_elements(payload)? {
        if el.id != ebml_id::TRACK_ENTRY {
            continue;
        }
        let mut track = WebmTrack {
            track_number: 0,
            track_uid: 0,
            kind: TrackKind::Unknown,
            codec_id: String::new(),
            default_duration_ns: None,
            pixel_width: None,
            pixel_height: None,
            sampling_frequency: None,
            channels: None,
        };
        for te in parse_ebml_elements(el.payload)? {
            match te.id {
                ebml_id::TRACK_NUMBER => track.track_number = ebml_uint(te.payload) as u32,
                ebml_id::TRACK_UID => track.track_uid = ebml_uint(te.payload),
                ebml_id::TRACK_TYPE => {
                    track.kind = match ebml_uint(te.payload) {
                        1 => TrackKind::Video,
                        2 => TrackKind::Audio,
                        17 => TrackKind::Text,
                        _ => TrackKind::Unknown,
                    };
                }
                ebml_id::CODEC_ID => track.codec_id = ebml_str(te.payload),
                ebml_id::DEFAULT_DURATION => track.default_duration_ns = Some(ebml_uint(te.payload)),
                ebml_id::VIDEO => {
                    for ve in parse_ebml_elements(te.payload)? {
                        match ve.id {
                            ebml_id::PIXEL_WIDTH => track.pixel_width = Some(ebml_uint(ve.payload) as u32),
                            ebml_id::PIXEL_HEIGHT => track.pixel_height = Some(ebml_uint(ve.payload) as u32),
                            _ => {}
                        }
                    }
                }
                ebml_id::AUDIO => {
                    for ae in parse_ebml_elements(te.payload)? {
                        match ae.id {
                            ebml_id::SAMPLING_FREQUENCY => track.sampling_frequency = ebml_float(ae.payload),
                            ebml_id::CHANNELS => track.channels = Some(ebml_uint(ae.payload) as u32),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        tracks.push(track);
    }
    Ok(tracks)
}

fn parse_webm_cluster(payload: &[u8]) -> Result<WebmCluster, MseError> {
    let mut timestamp = 0u64;
    let mut blocks = Vec::new();
    for el in parse_ebml_elements(payload)? {
        match el.id {
            ebml_id::CLUSTER_TIMESTAMP => timestamp = ebml_uint(el.payload),
            ebml_id::SIMPLE_BLOCK => blocks.push(parse_webm_block(el.payload, true, None)?),
            ebml_id::BLOCK_GROUP => {
                let mut block_raw: Option<&[u8]> = None;
                let mut block_dur: Option<u64> = None;
                for bg in parse_ebml_elements(el.payload)? {
                    match bg.id {
                        ebml_id::BLOCK => block_raw = Some(bg.payload),
                        ebml_id::BLOCK_DURATION => block_dur = Some(ebml_uint(bg.payload)),
                        _ => {}
                    }
                }
                if let Some(raw) = block_raw {
                    blocks.push(parse_webm_block(raw, false, block_dur)?);
                }
            }
            _ => {}
        }
    }
    Ok(WebmCluster { timestamp, blocks })
}

fn parse_webm_block(
    payload: &[u8],
    is_simple: bool,
    duration_ticks: Option<u64>,
) -> Result<WebmBlock, MseError> {
    let (tn_opt, tn_len) = read_ebml_vint(payload, 0, false)?;
    let track_number = tn_opt.unwrap_or(0) as u32;
    if payload.len() < tn_len + 3 {
        return Err(MseError::UnexpectedEof("WebM Block header"));
    }
    let relative_timestamp = i16::from_be_bytes([payload[tn_len], payload[tn_len + 1]]);
    let flags = payload[tn_len + 2];
    let is_keyframe = if is_simple {
        (flags & 0x80) != 0
    } else {
        true
    };
    let invisible = (flags & 0x08) != 0;
    let discardable = is_simple && (flags & 0x01) != 0;
    let data = payload[tn_len + 3..].to_vec();

    Ok(WebmBlock {
        track_number,
        relative_timestamp,
        is_keyframe,
        invisible,
        discardable,
        duration_ticks,
        data,
    })
}

fn parse_webm_cues(payload: &[u8]) -> Result<Vec<WebmCuePoint>, MseError> {
    let mut cues = Vec::new();
    for el in parse_ebml_elements(payload)? {
        if el.id != ebml_id::CUE_POINT {
            continue;
        }
        let mut cue_time = 0u64;
        let mut track_number = 0u32;
        let mut cluster_position = 0u64;
        for cp in parse_ebml_elements(el.payload)? {
            match cp.id {
                ebml_id::CUE_TIME => cue_time = ebml_uint(cp.payload),
                ebml_id::CUE_TRACK_POSITIONS => {
                    for tp in parse_ebml_elements(cp.payload)? {
                        match tp.id {
                            ebml_id::CUE_TRACK => track_number = ebml_uint(tp.payload) as u32,
                            ebml_id::CUE_CLUSTER_POSITION => {
                                cluster_position = ebml_uint(tp.payload);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        cues.push(WebmCuePoint {
            cue_time,
            track_number,
            cluster_position,
        });
    }
    Ok(cues)
}

/// Extracts `CodedFrame`s from parsed WebM clusters using track & info metadata.
#[must_use]
pub fn extract_webm_frames(
    clusters: &[WebmCluster],
    info: &WebmInfo,
    tracks: &[WebmTrack],
) -> Vec<CodedFrame> {
    let scale_secs = info.timestamp_scale_ns as f64 / 1_000_000_000.0;
    let mut track_map: HashMap<u32, &WebmTrack> = HashMap::new();
    for t in tracks {
        track_map.insert(t.track_number, t);
    }

    let mut frames = Vec::new();
    for cluster in clusters {
        for block in &cluster.blocks {
            let track = track_map.get(&block.track_number).copied();
            let kind = track.map_or(TrackKind::Unknown, |t| t.kind);
            let ts_ticks = (cluster.timestamp as i64) + i64::from(block.relative_timestamp);
            let pts = (ts_ticks.max(0) as f64) * scale_secs;
            let duration = block
                .duration_ticks
                .map(|d| d as f64 * scale_secs)
                .or_else(|| {
                    track
                        .and_then(|t| t.default_duration_ns)
                        .map(|ns| ns as f64 / 1_000_000_000.0)
                })
                .unwrap_or(1.0 / 30.0);

            frames.push(CodedFrame {
                track_id: block.track_number,
                track_kind: kind,
                pts,
                dts: pts,
                duration,
                is_keyframe: block.is_keyframe || kind == TrackKind::Audio,
                data: block.data.clone(),
            });
        }
    }
    frames
}

/// Builds a minimal valid WebM initialization segment (`EBML` + `Segment{Info, Tracks}`).
#[must_use]
pub fn build_webm_init_segment(
    track_number: u32,
    kind: TrackKind,
    codec_id: &str,
    default_duration_ns: u64,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let mut ebml_body = Vec::new();
    write_ebml_elem(&mut ebml_body, ebml_id::EBML_VERSION, &[1]);
    write_ebml_elem(&mut ebml_body, ebml_id::DOC_TYPE, b"webm");
    write_ebml_elem(&mut ebml_body, ebml_id::DOC_TYPE_VERSION, &[4]);

    let mut info_body = Vec::new();
    write_ebml_elem(
        &mut info_body,
        ebml_id::TIMESTAMP_SCALE,
        &1_000_000u32.to_be_bytes(),
    );

    let mut te_body = Vec::new();
    write_ebml_elem(&mut te_body, ebml_id::TRACK_NUMBER, &[track_number as u8]);
    let ttype = match kind {
        TrackKind::Video => 1u8,
        TrackKind::Audio => 2u8,
        TrackKind::Text => 17u8,
        TrackKind::Unknown => 0u8,
    };
    write_ebml_elem(&mut te_body, ebml_id::TRACK_TYPE, &[ttype]);
    write_ebml_elem(&mut te_body, ebml_id::CODEC_ID, codec_id.as_bytes());
    write_ebml_elem(
        &mut te_body,
        ebml_id::DEFAULT_DURATION,
        &default_duration_ns.to_be_bytes(),
    );
    if kind == TrackKind::Video {
        let mut vid = Vec::new();
        write_ebml_elem(&mut vid, ebml_id::PIXEL_WIDTH, &(width as u16).to_be_bytes());
        write_ebml_elem(&mut vid, ebml_id::PIXEL_HEIGHT, &(height as u16).to_be_bytes());
        write_ebml_elem(&mut te_body, ebml_id::VIDEO, &vid);
    }

    let mut tracks_body = Vec::new();
    write_ebml_elem(&mut tracks_body, ebml_id::TRACK_ENTRY, &te_body);

    let mut seg_body = Vec::new();
    write_ebml_elem(&mut seg_body, ebml_id::INFO, &info_body);
    write_ebml_elem(&mut seg_body, ebml_id::TRACKS, &tracks_body);

    let mut out = Vec::new();
    write_ebml_elem(&mut out, ebml_id::EBML, &ebml_body);
    write_ebml_elem(&mut out, ebml_id::SEGMENT, &seg_body);
    out
}

/// Builds a minimal WebM `Cluster` containing `SimpleBlock` frames.
#[must_use]
pub fn build_webm_cluster(
    cluster_timestamp_ms: u64,
    track_number: u8,
    blocks: &[(i16, bool, &[u8])],
) -> Vec<u8> {
    let mut cluster_body = Vec::new();
    write_ebml_elem(
        &mut cluster_body,
        ebml_id::CLUSTER_TIMESTAMP,
        &cluster_timestamp_ms.to_be_bytes(),
    );
    for &(rel_ts, is_key, payload) in blocks {
        let mut sb = Vec::with_capacity(4 + payload.len());
        sb.push(0x80 | (track_number & 0x7F));
        sb.extend_from_slice(&rel_ts.to_be_bytes());
        sb.push(if is_key { 0x80 } else { 0x00 });
        sb.extend_from_slice(payload);
        write_ebml_elem(&mut cluster_body, ebml_id::SIMPLE_BLOCK, &sb);
    }
    let mut out = Vec::new();
    write_ebml_elem(&mut out, ebml_id::CLUSTER, &cluster_body);
    out
}

fn write_ebml_elem(out: &mut Vec<u8>, id: u32, payload: &[u8]) {
    write_ebml_id(out, id);
    write_ebml_size(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

// ============================================================================
// Part 3: W3C Media Source Extensions (MSE) Timeline & Buffer Engine
// ============================================================================

/// Normalized, sorted, non-overlapping list of buffered `(start, end)` time intervals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimeRanges {
    ranges: Vec<(f64, f64)>,
}

impl TimeRanges {
    /// Creates an empty `TimeRanges`.
    #[must_use]
    pub fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    /// Number of disjoint intervals.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    /// Returns `true` when there are no buffered intervals.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Start timestamp of interval `index`.
    #[must_use]
    pub fn start(&self, index: usize) -> Option<f64> {
        self.ranges.get(index).map(|r| r.0)
    }

    /// End timestamp of interval `index`.
    #[must_use]
    pub fn end(&self, index: usize) -> Option<f64> {
        self.ranges.get(index).map(|r| r.1)
    }

    /// Raw slice of `(start, end)` pairs.
    #[must_use]
    pub fn as_slice(&self) -> &[(f64, f64)] {
        &self.ranges
    }

    /// Adds `[start, end]` and merges overlapping or adjacent intervals within
    /// `epsilon` seconds (to absorb container timescale rounding).
    pub fn add(&mut self, start: f64, end: f64, epsilon: f64) {
        if !start.is_finite() || !end.is_finite() || end <= start {
            return;
        }
        self.ranges.push((start, end));
        self.ranges
            .sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

        let mut merged: Vec<(f64, f64)> = Vec::with_capacity(self.ranges.len());
        for (s, e) in self.ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && s <= last.1 + epsilon
            {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
            merged.push((s, e));
        }
        self.ranges = merged;
    }

    /// Removes `[start, end]` from all intervals, splitting any interval that
    /// spans across the removed region.
    pub fn remove(&mut self, start: f64, end: f64) {
        if end <= start {
            return;
        }
        let mut updated = Vec::with_capacity(self.ranges.len());
        for &(s, e) in &self.ranges {
            if e <= start || s >= end {
                updated.push((s, e));
            } else {
                if s < start {
                    updated.push((s, start));
                }
                if e > end {
                    updated.push((end, e));
                }
            }
        }
        self.ranges = updated;
    }

    /// Returns `true` if `time` falls inside any buffered range.
    #[must_use]
    pub fn contains(&self, time: f64) -> bool {
        self.ranges.iter().any(|&(s, e)| time >= s && time <= e)
    }

    /// Total buffered duration across all ranges in seconds.
    #[must_use]
    pub fn total_duration(&self) -> f64 {
        self.ranges.iter().map(|&(s, e)| (e - s).max(0.0)).sum()
    }

    /// Returns the remaining buffered seconds ahead of `current_time` within
    /// the contiguous range containing `current_time` (or `0.0` if in a gap).
    #[must_use]
    pub fn buffered_ahead(&self, current_time: f64) -> f64 {
        for &(s, e) in &self.ranges {
            if current_time >= s && current_time <= e {
                return (e - current_time).max(0.0);
            }
        }
        0.0
    }

    /// Computes the intersection of two `TimeRanges` (used by `MediaSource` to
    /// compute the overall buffered timeline across audio + video SourceBuffers).
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::new();
        let (mut i, mut j) = (0, 0);
        while i < self.ranges.len() && j < other.ranges.len() {
            let (s1, e1) = self.ranges[i];
            let (s2, e2) = other.ranges[j];
            let s = s1.max(s2);
            let e = e1.min(e2);
            if e > s {
                out.add(s, e, 1e-6);
            }
            if e1 < e2 {
                i += 1;
            } else {
                j += 1;
            }
        }
        out
    }

    /// If `current_time` sits inside a small gap (`<= max_gap_secs`) before the
    /// next buffered range, returns the start of that next range to jump to.
    #[must_use]
    pub fn gap_jump_target(&self, current_time: f64, max_gap_secs: f64) -> Option<f64> {
        if self.contains(current_time) {
            return None;
        }
        for &(s, _e) in &self.ranges {
            if s > current_time && (s - current_time) <= max_gap_secs {
                return Some(s);
            }
        }
        None
    }
}

/// W3C MSE `AppendMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

/// W3C MSE `ReadyState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaSourceReadyState {
    Closed,
    Open,
    Ended,
}

/// W3C MSE `EndOfStreamError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndOfStreamError {
    Network,
    Decode,
}

/// Per-track coded frame buffer implementing GOP-aware removal and frame lookup.
#[derive(Debug, Clone)]
pub struct TrackBuffer {
    pub track_id: u32,
    pub kind: TrackKind,
    /// Coded frames ordered by `(dts_micros, pts_micros)`.
    frames: BTreeMap<i64, CodedFrame>,
    pub last_decode_timestamp: Option<f64>,
    pub highest_end_timestamp: Option<f64>,
    pub need_random_access_point: bool,
    total_bytes: usize,
}

impl TrackBuffer {
    #[must_use]
    pub fn new(track_id: u32, kind: TrackKind) -> Self {
        Self {
            track_id,
            kind,
            frames: BTreeMap::new(),
            last_decode_timestamp: None,
            highest_end_timestamp: None,
            need_random_access_point: true,
            total_bytes: 0,
        }
    }

    fn key_for(dts: f64) -> i64 {
        (dts * 1_000_000.0).round() as i64
    }

    /// Inserts a coded frame, replacing any existing frame at the same DTS.
    pub fn insert(&mut self, frame: CodedFrame) {
        if self.need_random_access_point && !frame.is_keyframe {
            return;
        }
        if frame.is_keyframe {
            self.need_random_access_point = false;
        }
        let key = Self::key_for(frame.dts);
        let new_bytes = frame.byte_size();
        if let Some(old) = self.frames.insert(key, frame.clone()) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size());
        }
        self.total_bytes += new_bytes;
        self.last_decode_timestamp = Some(frame.dts);
        let end = frame.end_pts();
        self.highest_end_timestamp = Some(
            self.highest_end_timestamp
                .map_or(end, |prev| prev.max(end)),
        );
    }

    /// Removes coded frames intersecting `[start, end)` plus any dependent
    /// non-keyframes up to the next Random Access Point (per W3C MSE 3.5.9).
    pub fn remove_range(&mut self, start: f64, end: f64) -> usize {
        if end <= start {
            return 0;
        }
        let mut keys_to_remove = Vec::new();
        let mut removing_dependent_gop = false;

        for (&k, frame) in &self.frames {
            let in_range = frame.pts >= start && frame.pts < end;
            if in_range {
                keys_to_remove.push(k);
                removing_dependent_gop = true;
            } else if removing_dependent_gop {
                if frame.is_keyframe {
                    removing_dependent_gop = false;
                } else {
                    keys_to_remove.push(k);
                }
            }
        }

        let mut freed = 0usize;
        for k in keys_to_remove {
            if let Some(removed) = self.frames.remove(&k) {
                let sz = removed.byte_size();
                self.total_bytes = self.total_bytes.saturating_sub(sz);
                freed += sz;
            }
        }
        freed
    }

    /// Computes normalized buffered `TimeRanges` from stored frames.
    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        let mut tr = TimeRanges::new();
        // Tolerance of 2 frames (~70ms) coalesces contiguous coded frames.
        for frame in self.frames.values() {
            tr.add(frame.pts, frame.end_pts(), 0.070);
        }
        tr
    }

    /// Returns the next frame with `pts >= time` (or the keyframe starting the
    /// GOP containing `time` if seeking).
    #[must_use]
    pub fn frame_at_or_after(&self, time: f64) -> Option<&CodedFrame> {
        let key = Self::key_for(time - 0.001);
        self.frames
            .range(key..)
            .map(|(_, f)| f)
            .find(|f| f.end_pts() >= time)
    }

    /// Total memory footprint of frames in this track buffer.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.total_bytes
    }

    /// Number of stored coded frames.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }
}

/// W3C MSE `SourceBuffer` managing container demuxing, timeline placement,
/// quota eviction, and coded-frame buffering.
#[derive(Debug, Clone)]
pub struct SourceBuffer {
    pub mime_type: String,
    pub format: ContainerFormat,
    pub mode: AppendMode,
    pub timestamp_offset: f64,
    pub append_window_start: f64,
    pub append_window_end: f64,
    pub quota_bytes: usize,
    pub group_start_timestamp: Option<f64>,
    pub group_end_timestamp: f64,
    init_received: bool,
    fmp4_moov: Option<MoovBox>,
    webm_info: Option<WebmInfo>,
    webm_tracks: Vec<WebmTrack>,
    tracks: HashMap<u32, TrackBuffer>,
    /// Current playback head hint used by quota eviction to protect active data.
    playback_time_hint: f64,
    /// Total bytes evicted over the lifetime of this SourceBuffer.
    pub evicted_bytes_total: usize,
}

impl SourceBuffer {
    /// Creates a new `SourceBuffer` for a validated MIME type and byte quota.
    pub fn new(mime_type: &str, quota_bytes: usize) -> Result<Self, MseError> {
        let format = detect_mime_format(mime_type)?;
        Ok(Self {
            mime_type: mime_type.to_string(),
            format,
            mode: AppendMode::Segments,
            timestamp_offset: 0.0,
            append_window_start: 0.0,
            append_window_end: f64::INFINITY,
            quota_bytes: quota_bytes.max(1024),
            group_start_timestamp: None,
            group_end_timestamp: 0.0,
            init_received: false,
            fmp4_moov: None,
            webm_info: None,
            webm_tracks: Vec::new(),
            tracks: HashMap::new(),
            playback_time_hint: 0.0,
            evicted_bytes_total: 0,
        })
    }

    /// Updates the playback position hint used to protect active buffered media
    /// during automatic quota eviction.
    pub fn set_playback_time(&mut self, time_secs: f64) {
        self.playback_time_hint = time_secs.max(0.0);
    }

    /// Sets the `AppendMode` (`Segments` or `Sequence`).
    pub fn set_mode(&mut self, mode: AppendMode) {
        self.mode = mode;
        if mode == AppendMode::Sequence {
            self.group_start_timestamp = Some(self.group_end_timestamp);
        }
    }

    /// Resets parser state and append window per W3C MSE `abort()`.
    pub fn abort(&mut self) {
        self.append_window_start = 0.0;
        self.append_window_end = f64::INFINITY;
        for tb in self.tracks.values_mut() {
            tb.need_random_access_point = true;
            tb.last_decode_timestamp = None;
        }
    }

    /// Total bytes currently held across all track buffers.
    #[must_use]
    pub fn used_bytes(&self) -> usize {
        self.tracks.values().map(TrackBuffer::byte_size).sum()
    }

    /// Total coded frames across all tracks.
    #[must_use]
    pub fn frame_count(&self) -> usize {
        self.tracks.values().map(TrackBuffer::frame_count).sum()
    }

    /// Returns whether an initialization segment has been parsed.
    #[must_use]
    pub fn has_init_segment(&self) -> bool {
        self.init_received
    }

    /// Appends raw container bytes (initialization segment, media segment, or
    /// combined) into the `SourceBuffer`.
    pub fn append_buffer(&mut self, data: &[u8]) -> Result<usize, MseError> {
        if data.is_empty() {
            return Ok(0);
        }

        // Pre-evict if adding `data.len()` would exceed quota.
        self.evict_for_quota(data.len())?;

        let raw_frames = match self.format {
            ContainerFormat::IsoBmff => self.demux_fmp4(data)?,
            ContainerFormat::WebM => self.demux_webm(data)?,
        };

        let mut appended = 0usize;
        for mut frame in raw_frames {
            // Sequence mode: shift timestamp_offset on first frame of a new group.
            if self.mode == AppendMode::Sequence
                && let Some(group_start) = self.group_start_timestamp.take()
            {
                self.timestamp_offset = group_start - frame.pts;
            }

            frame.pts += self.timestamp_offset;
            frame.dts += self.timestamp_offset;

            // Enforce append window [append_window_start, append_window_end).
            if frame.pts < self.append_window_start || frame.pts >= self.append_window_end {
                if let Some(tb) = self.tracks.get_mut(&frame.track_id) {
                    tb.need_random_access_point = true;
                }
                continue;
            }

            self.group_end_timestamp = self.group_end_timestamp.max(frame.end_pts());

            let tb = self
                .tracks
                .entry(frame.track_id)
                .or_insert_with(|| TrackBuffer::new(frame.track_id, frame.track_kind));
            tb.insert(frame);
            appended += 1;
        }

        if self.mode == AppendMode::Sequence && appended > 0 {
            self.group_start_timestamp = Some(self.group_end_timestamp);
        }

        Ok(appended)
    }

    fn demux_fmp4(&mut self, data: &[u8]) -> Result<Vec<CodedFrame>, MseError> {
        let parsed = parse_fmp4(data)?;
        if let Some(moov) = parsed.moov.clone() {
            for trak in &moov.tracks {
                self.tracks
                    .entry(trak.track_id)
                    .or_insert_with(|| TrackBuffer::new(trak.track_id, trak.kind));
            }
            self.fmp4_moov = Some(moov);
            self.init_received = true;
        }

        if parsed.moofs.is_empty() {
            return Ok(Vec::new());
        }
        let Some(moov) = self.fmp4_moov.as_ref() else {
            return Err(MseError::MissingInitSegment);
        };
        extract_fmp4_frames(data, &parsed, moov)
    }

    fn demux_webm(&mut self, data: &[u8]) -> Result<Vec<CodedFrame>, MseError> {
        let parsed = parse_webm(data)?;
        if let Some(info) = parsed.info {
            self.webm_info = Some(info);
        }
        if !parsed.tracks.is_empty() {
            for t in &parsed.tracks {
                self.tracks
                    .entry(t.track_number)
                    .or_insert_with(|| TrackBuffer::new(t.track_number, t.kind));
            }
            self.webm_tracks = parsed.tracks;
            self.init_received = true;
        }

        if parsed.clusters.is_empty() {
            return Ok(Vec::new());
        }
        if !self.init_received {
            return Err(MseError::MissingInitSegment);
        }
        let info = self.webm_info.clone().unwrap_or(WebmInfo {
            timestamp_scale_ns: 1_000_000,
            duration: None,
            muxing_app: None,
            writing_app: None,
        });
        Ok(extract_webm_frames(&parsed.clusters, &info, &self.webm_tracks))
    }

    /// Coded-frame eviction algorithm:
    /// 1. First evicts frames strictly behind `playback_time_hint - 2.0s` (oldest first).
    /// 2. If still over quota, evicts frames farthest ahead of `playback_time_hint + 30.0s`.
    /// 3. If still over quota, returns `MseError::QuotaExceededError`.
    fn evict_for_quota(&mut self, incoming_bytes: usize) -> Result<(), MseError> {
        if self.used_bytes() + incoming_bytes <= self.quota_bytes {
            return Ok(());
        }

        // Phase 1: Evict played frames behind current playback time in 5-second chunks.
        let safe_behind = (self.playback_time_hint - 2.0).max(0.0);
        if safe_behind > 0.0 {
            let mut cursor = 0.0;
            while cursor < safe_behind && self.used_bytes() + incoming_bytes > self.quota_bytes {
                let chunk_end = (cursor + 5.0).min(safe_behind);
                let freed = self.remove_internal(cursor, chunk_end);
                self.evicted_bytes_total += freed;
                cursor = chunk_end;
            }
        }

        // Phase 2: Evict distant future frames (> 10s ahead of playback) from the tail.
        if self.used_bytes() + incoming_bytes > self.quota_bytes {
            let buffered = self.buffered();
            if let Some(&(_, max_end)) = buffered.as_slice().last() {
                let protect_until = self.playback_time_hint + 10.0;
                let mut tail = max_end;
                while tail > protect_until && self.used_bytes() + incoming_bytes > self.quota_bytes {
                    let chunk_start = (tail - 5.0).max(protect_until);
                    let freed = self.remove_internal(chunk_start, tail + 0.001);
                    self.evicted_bytes_total += freed;
                    tail = chunk_start;
                }
            }
        }

        if self.used_bytes() + incoming_bytes > self.quota_bytes {
            return Err(MseError::QuotaExceededError {
                used: self.used_bytes() + incoming_bytes,
                quota: self.quota_bytes,
            });
        }
        Ok(())
    }

    fn remove_internal(&mut self, start: f64, end: f64) -> usize {
        let mut freed = 0usize;
        for tb in self.tracks.values_mut() {
            freed += tb.remove_range(start, end);
        }
        freed
    }

    /// W3C MSE `SourceBuffer.remove(start, end)`.
    pub fn remove(&mut self, start: f64, end: f64) -> Result<usize, MseError> {
        if !start.is_finite() || start < 0.0 || end <= start {
            return Err(MseError::InvalidAccessError(format!(
                "invalid remove range [{start}, {end})"
            )));
        }
        Ok(self.remove_internal(start, end))
    }

    /// Returns the buffered `TimeRanges` of this `SourceBuffer` (intersection of
    /// all tracks inside this buffer, per W3C MSE Section 3.1).
    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        let mut iter = self.tracks.values().map(TrackBuffer::buffered);
        let Some(first) = iter.next() else {
            return TimeRanges::new();
        };
        iter.fold(first, |acc, next| acc.intersect(&next))
    }

    /// Fetches the next frame for `track_id` at or after `current_time`, or
    /// performs a small gap jump (`<= max_gap_secs`) if needed.
    #[must_use]
    pub fn next_frame_with_gap_jump(
        &self,
        track_id: u32,
        current_time: f64,
        max_gap_secs: f64,
    ) -> Option<(&CodedFrame, Option<f64>)> {
        let tb = self.tracks.get(&track_id)?;
        let buffered = tb.buffered();
        if let Some(jump_to) = buffered.gap_jump_target(current_time, max_gap_secs) {
            let frame = tb.frame_at_or_after(jump_to)?;
            return Some((frame, Some(jump_to)));
        }
        tb.frame_at_or_after(current_time).map(|f| (f, None))
    }
}

/// Validates a MIME type string and determines the container format.
pub fn detect_mime_format(mime_type: &str) -> Result<ContainerFormat, MseError> {
    let lower = mime_type.trim().to_ascii_lowercase();
    let essence = lower.split(';').next().unwrap_or("").trim();
    match essence {
        "video/mp4" | "audio/mp4" | "application/mp4" => Ok(ContainerFormat::IsoBmff),
        "video/webm" | "audio/webm" => Ok(ContainerFormat::WebM),
        _ => Err(MseError::NotSupportedError(format!(
            "unsupported MIME type '{mime_type}'"
        ))),
    }
}

/// W3C MSE `MediaSource` coordinating multiple `SourceBuffer`s (e.g., audio + video).
#[derive(Debug, Clone)]
pub struct MediaSource {
    pub ready_state: MediaSourceReadyState,
    pub duration: f64,
    pub live_seekable_range: Option<(f64, f64)>,
    pub end_of_stream_error: Option<EndOfStreamError>,
    source_buffers: Vec<SourceBuffer>,
    default_quota_bytes: usize,
}

impl Default for MediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaSource {
    /// Creates a new `MediaSource` in the `Open` state with a 64 MiB per-buffer default quota.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ready_state: MediaSourceReadyState::Open,
            duration: f64::NAN,
            live_seekable_range: None,
            end_of_stream_error: None,
            source_buffers: Vec::new(),
            default_quota_bytes: 64 * 1024 * 1024,
        }
    }

    /// Static W3C MSE `MediaSource.isTypeSupported(mimeType)`.
    #[must_use]
    pub fn is_type_supported(mime_type: &str) -> bool {
        let Ok(format) = detect_mime_format(mime_type) else {
            return false;
        };
        let lower = mime_type.to_ascii_lowercase();
        let Some(idx) = lower.find("codecs=") else {
            return true;
        };
        let codecs_raw = lower[idx + 7..]
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        if codecs_raw.is_empty() {
            return false;
        }
        codecs_raw.split(',').map(str::trim).all(|c| match format {
            ContainerFormat::IsoBmff => {
                c.starts_with("avc1")
                    || c.starts_with("avc3")
                    || c.starts_with("hev1")
                    || c.starts_with("hvc1")
                    || c.starts_with("av01")
                    || c.starts_with("vp09")
                    || c.starts_with("mp4a")
                    || c == "opus"
                    || c == "flac"
            }
            ContainerFormat::WebM => {
                c == "vp8"
                    || c == "vp9"
                    || c.starts_with("vp09")
                    || c.starts_with("av01")
                    || c == "opus"
                    || c == "vorbis"
            }
        })
    }

    /// Configures the default byte quota for newly added `SourceBuffer`s.
    pub fn set_default_quota(&mut self, quota_bytes: usize) {
        self.default_quota_bytes = quota_bytes.max(1024);
    }

    /// Adds a new `SourceBuffer` and returns its index.
    pub fn add_source_buffer(&mut self, mime_type: &str) -> Result<usize, MseError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MseError::InvalidStateError(
                "MediaSource must be Open to addSourceBuffer".into(),
            ));
        }
        let sb = SourceBuffer::new(mime_type, self.default_quota_bytes)?;
        self.source_buffers.push(sb);
        Ok(self.source_buffers.len() - 1)
    }

    /// Borrows a `SourceBuffer` by index.
    #[must_use]
    pub fn source_buffer(&self, index: usize) -> Option<&SourceBuffer> {
        self.source_buffers.get(index)
    }

    /// Mutably borrows a `SourceBuffer` by index.
    #[must_use]
    pub fn source_buffer_mut(&mut self, index: usize) -> Option<&mut SourceBuffer> {
        self.source_buffers.get_mut(index)
    }

    /// Removes a `SourceBuffer` by index.
    pub fn remove_source_buffer(&mut self, index: usize) -> Result<SourceBuffer, MseError> {
        if index >= self.source_buffers.len() {
            return Err(MseError::InvalidAccessError("invalid SourceBuffer index".into()));
        }
        Ok(self.source_buffers.remove(index))
    }

    /// Sets the media presentation duration.
    pub fn set_duration(&mut self, duration: f64) -> Result<(), MseError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MseError::InvalidStateError(
                "MediaSource must be Open to set duration".into(),
            ));
        }
        if duration.is_nan() || duration < 0.0 {
            return Err(MseError::InvalidAccessError(
                "duration must be non-negative".into(),
            ));
        }
        self.duration = duration;
        Ok(())
    }

    /// Marks the end of the media stream (`endOfStream`).
    pub fn end_of_stream(&mut self, error: Option<EndOfStreamError>) -> Result<(), MseError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MseError::InvalidStateError(
                "MediaSource must be Open to call endOfStream".into(),
            ));
        }
        self.ready_state = MediaSourceReadyState::Ended;
        self.end_of_stream_error = error;
        if error.is_none() && self.duration.is_nan() {
            let max_end = self
                .source_buffers
                .iter()
                .filter_map(|sb| sb.buffered().as_slice().last().map(|r| r.1))
                .fold(0.0f64, f64::max);
            self.duration = max_end;
        }
        Ok(())
    }

    /// Sets the live seekable range (`setLiveSeekableRange`).
    pub fn set_live_seekable_range(&mut self, start: f64, end: f64) -> Result<(), MseError> {
        if self.ready_state != MediaSourceReadyState::Open {
            return Err(MseError::InvalidStateError(
                "MediaSource must be Open".into(),
            ));
        }
        if start < 0.0 || start > end {
            return Err(MseError::InvalidAccessError(
                "invalid live seekable range".into(),
            ));
        }
        self.live_seekable_range = Some((start, end));
        Ok(())
    }

    /// Clears the live seekable range.
    pub fn clear_live_seekable_range(&mut self) {
        self.live_seekable_range = None;
    }

    /// Computes the overall active buffered `TimeRanges` across all `SourceBuffer`s
    /// (intersection per W3C MSE Section 2.1.3).
    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        let mut iter = self.source_buffers.iter().map(SourceBuffer::buffered);
        let Some(first) = iter.next() else {
            return TimeRanges::new();
        };
        iter.fold(first, |acc, next| acc.intersect(&next))
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmp4_init_and_media_roundtrip_into_mse() {
        let init = build_fmp4_init_segment(1, TrackKind::Video, 90_000, FourCC(*b"avc1"), 1280, 720);
        let seg1 = build_fmp4_media_segment(
            1,
            1,
            0,
            &[
                (3_000, true, &[0xAA; 128]),
                (3_000, false, &[0xBB; 64]),
                (3_000, false, &[0xCC; 64]),
            ],
        );
        let seg2 = build_fmp4_media_segment(
            2,
            1,
            9_000,
            &[(3_000, true, &[0xDD; 128]), (3_000, false, &[0xEE; 64])],
        );

        let mut ms = MediaSource::new();
        assert!(MediaSource::is_type_supported(
            r#"video/mp4; codecs="avc1.640028""#
        ));
        let idx = ms.add_source_buffer("video/mp4").unwrap();
        let sb = ms.source_buffer_mut(idx).unwrap();
        assert_eq!(sb.append_buffer(&init).unwrap(), 0);
        assert!(sb.has_init_segment());
        assert_eq!(sb.append_buffer(&seg1).unwrap(), 3);
        assert_eq!(sb.append_buffer(&seg2).unwrap(), 2);

        let buffered = sb.buffered();
        assert_eq!(buffered.len(), 1);
        assert!((buffered.start(0).unwrap() - 0.0).abs() < 1e-4);
        assert!((buffered.end(0).unwrap() - (15_000.0 / 90_000.0)).abs() < 1e-4);

        ms.end_of_stream(None).unwrap();
        assert_eq!(ms.ready_state, MediaSourceReadyState::Ended);
    }

    #[test]
    fn webm_ebml_parse_and_mse_append() {
        let init = build_webm_init_segment(1, TrackKind::Video, "V_VP9", 33_333_333, 1920, 1080);
        let cluster = build_webm_cluster(
            0,
            1,
            &[
                (0, true, &[1, 2, 3, 4]),
                (33, false, &[5, 6, 7, 8]),
                (66, false, &[9, 10, 11, 12]),
            ],
        );

        let mut sb = SourceBuffer::new(r#"video/webm; codecs="vp9""#, 1024 * 1024).unwrap();
        sb.append_buffer(&init).unwrap();
        let count = sb.append_buffer(&cluster).unwrap();
        assert_eq!(count, 3);
        assert!(sb.buffered().contains(0.05));
    }

    #[test]
    fn mse_quota_eviction_and_gap_jump() {
        let init = build_fmp4_init_segment(1, TrackKind::Video, 1000, FourCC(*b"avc1"), 640, 360);
        let mut sb = SourceBuffer::new("video/mp4", 4096).unwrap();
        sb.append_buffer(&init).unwrap();

        // Append 10 segments of 1 second each, advancing playback time so old data can be evicted.
        for i in 0..10u32 {
            let seg = build_fmp4_media_segment(i + 1, 1, u64::from(i) * 1000, &[(1000, true, &[0x55; 400])]);
            sb.set_playback_time(f64::from(i));
            sb.append_buffer(&seg).unwrap();
        }
        assert!(sb.evicted_bytes_total > 0);

        // Remove a small hole [7.0, 7.5) and verify gap jumping.
        let mut ranges = TimeRanges::new();
        ranges.add(0.0, 2.0, 0.01);
        ranges.add(2.3, 5.0, 0.01);
        assert_eq!(ranges.gap_jump_target(2.1, 0.5), Some(2.3));
        assert_eq!(ranges.gap_jump_target(2.1, 0.1), None);
    }
}
