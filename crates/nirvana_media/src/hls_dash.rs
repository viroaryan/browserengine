//! Adaptive Streaming Manifest Parsers & Bitrate Control.
//!
//! Implements:
//! - RFC 8216 HTTP Live Streaming (HLS) Master & Media M3U8 playlist parser,
//!   including Low-Latency HLS (LL-HLS) partial segments and server controls.
//! - ISO/IEC 23009-1 Dynamic Adaptive Streaming over HTTP (DASH) MPD XML
//!   manifest parser with `SegmentTemplate`, `SegmentTimeline`, `SegmentList`,
//!   `SegmentBase`, and hierarchical `BaseURL` resolution.
//! - Hybrid Adaptive Bitrate (ABR) selector combining dual-half-life EWMA
//!   throughput estimation and BOLA buffer-occupancy Lyapunov optimization
//!   with rebuffer panic downgrade and switching hysteresis.

use std::collections::HashMap;
use std::fmt;

use nirvana_url::Url;

// ============================================================================
// Common Error & URI Resolution
// ============================================================================

/// Errors produced by HLS/DASH manifest parsing or segment resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// Playlist is missing the required `#EXTM3U` header.
    MissingExtM3uHeader,
    /// Malformed HLS tag or attribute syntax.
    InvalidHlsTag { line: usize, detail: String },
    /// Malformed XML in a DASH MPD document.
    InvalidXml { offset: usize, detail: String },
    /// Missing required MPD element or attribute.
    MissingMpdField(String),
    /// Invalid ISO 8601 duration or timestamp.
    InvalidDuration(String),
    /// Invalid numeric value.
    InvalidNumber { context: String, raw: String },
    /// Invalid byte range specification.
    InvalidByteRange(String),
    /// Segment template expansion failure.
    TemplateError(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingExtM3uHeader => write!(f, "HLS playlist missing #EXTM3U header"),
            Self::InvalidHlsTag { line, detail } => {
                write!(f, "invalid HLS tag at line {line}: {detail}")
            }
            Self::InvalidXml { offset, detail } => {
                write!(f, "invalid MPD XML at byte {offset}: {detail}")
            }
            Self::MissingMpdField(field) => write!(f, "missing required MPD field: {field}"),
            Self::InvalidDuration(raw) => write!(f, "invalid ISO 8601 duration: {raw}"),
            Self::InvalidNumber { context, raw } => {
                write!(f, "invalid number for {context}: '{raw}'")
            }
            Self::InvalidByteRange(raw) => write!(f, "invalid byte range: '{raw}'"),
            Self::TemplateError(msg) => write!(f, "segment template error: {msg}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Resolves a potentially relative URI against an optional base URI.
///
/// Uses `nirvana_url::Url` for RFC 3986 / WHATWG URL resolution when a base URL
/// is available, and falls back to clean path joining for non-standard schemes.
pub fn resolve_uri(base: Option<&str>, reference: &str) -> String {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return base.unwrap_or_default().to_string();
    }
    if has_uri_scheme(trimmed) {
        return trimmed.to_string();
    }
    let Some(base_str) = base else {
        return trimmed.to_string();
    };
    if let Ok(base_url) = Url::parse(base_str)
        && let Ok(resolved) = base_url.join(trimmed)
    {
        return resolved.as_str().to_string();
    }
    resolve_uri_fallback(base_str, trimmed)
}

fn has_uri_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else {
        return false;
    };
    if colon == 0 {
        return false;
    }
    let scheme = &s[..colon];
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn resolve_uri_fallback(base: &str, reference: &str) -> String {
    if reference.starts_with("//") {
        if let Some(scheme_end) = base.find(':') {
            return format!("{}:{}", &base[..scheme_end], reference);
        }
        return reference.to_string();
    }
    let base_no_frag = base.split('#').next().unwrap_or(base);
    let base_no_query = base_no_frag.split('?').next().unwrap_or(base_no_frag);

    if reference.starts_with('/') {
        if let Some(scheme_sep) = base_no_query.find("://") {
            let after_scheme = scheme_sep + 3;
            if let Some(path_start) = base_no_query[after_scheme..].find('/') {
                let origin = &base_no_query[..after_scheme + path_start];
                return format!("{origin}{reference}");
            }
            return format!("{base_no_query}{reference}");
        }
        return reference.to_string();
    }

    let dir = match base_no_query.rfind('/') {
        Some(idx) => &base_no_query[..=idx],
        None => "",
    };
    normalize_dot_segments(&format!("{dir}{reference}"))
}

fn normalize_dot_segments(url: &str) -> String {
    let (prefix, rest) = if let Some(scheme_sep) = url.find("://") {
        let after = scheme_sep + 3;
        if let Some(slash) = url[after..].find('/') {
            (&url[..after + slash], &url[after + slash..])
        } else {
            return url.to_string();
        }
    } else {
        ("", url)
    };

    let (path, suffix) = match rest.find(['?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    let leading_slash = path.starts_with('/');
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    let mut out = String::from(prefix);
    if leading_slash {
        out.push('/');
    }
    out.push_str(&stack.join("/"));
    if trailing_slash && !stack.is_empty() {
        out.push('/');
    }
    out.push_str(suffix);
    out
}

// ============================================================================
// Part 1: RFC 8216 HLS M3U8 Parser
// ============================================================================

/// Byte range (`length@offset`) as defined by RFC 8216 Section 4.3.2.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// Length in bytes.
    pub length: u64,
    /// Optional starting byte offset. When `None`, starts immediately after the
    /// previous segment's byte range.
    pub offset: Option<u64>,
}

/// Video pixel resolution (`WIDTHxHEIGHT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Resolution {
    pub width: u32,
    pub height: u32,
}

impl Resolution {
    /// Total pixel count.
    #[must_use]
    pub fn pixels(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// HLS playlist type (`#EXT-X-PLAYLIST-TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HlsPlaylistType {
    Event,
    Vod,
}

/// HLS media rendition type (`#EXT-X-MEDIA TYPE=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HlsMediaType {
    Audio,
    Video,
    Subtitles,
    ClosedCaptions,
}

/// HLS encryption method (`#EXT-X-KEY METHOD=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HlsEncryptionMethod {
    None,
    Aes128,
    SampleAes,
    SampleAesCtr,
}

/// `#EXT-X-KEY` / `#EXT-X-SESSION-KEY` encryption metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsKey {
    pub method: HlsEncryptionMethod,
    pub uri: Option<String>,
    pub iv: Option<Vec<u8>>,
    pub key_format: Option<String>,
    pub key_format_versions: Option<String>,
}

/// `#EXT-X-MAP` media initialization section (e.g., fMP4 init segment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsMap {
    pub uri: String,
    pub byte_range: Option<ByteRange>,
}

/// `#EXT-X-START` preferred starting point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlsStartPoint {
    pub time_offset: f64,
    pub precise: bool,
}

/// `#EXT-X-MEDIA` alternative rendition entry in a master playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsMediaRendition {
    pub media_type: HlsMediaType,
    pub group_id: String,
    pub name: String,
    pub uri: Option<String>,
    pub language: Option<String>,
    pub assoc_language: Option<String>,
    pub default: bool,
    pub autoselect: bool,
    pub forced: bool,
    pub instream_id: Option<String>,
    pub characteristics: Vec<String>,
    pub channels: Option<String>,
}

/// `#EXT-X-STREAM-INF` variant stream in a master playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsVariantStream {
    pub uri: String,
    pub bandwidth: u64,
    pub average_bandwidth: Option<u64>,
    pub codecs: Vec<String>,
    pub resolution: Option<Resolution>,
    pub frame_rate: Option<f64>,
    pub hdcp_level: Option<String>,
    pub video_range: Option<String>,
    pub audio_group: Option<String>,
    pub video_group: Option<String>,
    pub subtitles_group: Option<String>,
    pub closed_captions_group: Option<String>,
    pub score: Option<f64>,
}

/// `#EXT-X-I-FRAME-STREAM-INF` I-frame only stream entry.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsIFrameStream {
    pub uri: String,
    pub bandwidth: u64,
    pub average_bandwidth: Option<u64>,
    pub codecs: Vec<String>,
    pub resolution: Option<Resolution>,
    pub hdcp_level: Option<String>,
    pub video_group: Option<String>,
}

/// `#EXT-X-SESSION-DATA` entry in a master playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsSessionData {
    pub data_id: String,
    pub value: Option<String>,
    pub uri: Option<String>,
    pub language: Option<String>,
}

/// Parsed RFC 8216 Master (Multivariant) Playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsMasterPlaylist {
    pub version: u32,
    pub independent_segments: bool,
    pub start: Option<HlsStartPoint>,
    pub variants: Vec<HlsVariantStream>,
    pub i_frame_streams: Vec<HlsIFrameStream>,
    pub media: Vec<HlsMediaRendition>,
    pub session_data: Vec<HlsSessionData>,
    pub session_keys: Vec<HlsKey>,
}

impl HlsMasterPlaylist {
    /// Returns variants sorted by ascending `bandwidth`.
    #[must_use]
    pub fn variants_by_bandwidth(&self) -> Vec<&HlsVariantStream> {
        let mut sorted: Vec<&HlsVariantStream> = self.variants.iter().collect();
        sorted.sort_by_key(|v| v.bandwidth);
        sorted
    }

    /// Finds matching alternative renditions for a variant's audio group.
    #[must_use]
    pub fn audio_renditions_for(&self, variant: &HlsVariantStream) -> Vec<&HlsMediaRendition> {
        let Some(group) = variant.audio_group.as_deref() else {
            return Vec::new();
        };
        self.media
            .iter()
            .filter(|m| m.media_type == HlsMediaType::Audio && m.group_id == group)
            .collect()
    }

    /// Finds matching subtitle renditions for a variant's subtitles group.
    #[must_use]
    pub fn subtitle_renditions_for(&self, variant: &HlsVariantStream) -> Vec<&HlsMediaRendition> {
        let Some(group) = variant.subtitles_group.as_deref() else {
            return Vec::new();
        };
        self.media
            .iter()
            .filter(|m| m.media_type == HlsMediaType::Subtitles && m.group_id == group)
            .collect()
    }

    /// Converts all variant streams into `AbrRepresentation` descriptors for ABR.
    #[must_use]
    pub fn to_abr_representations(&self) -> Vec<AbrRepresentation> {
        self.variants
            .iter()
            .enumerate()
            .map(|(idx, v)| AbrRepresentation {
                id: format!("hls-variant-{idx}"),
                bandwidth_bps: v.average_bandwidth.unwrap_or(v.bandwidth),
                peak_bandwidth_bps: v.bandwidth,
                width: v.resolution.map(|r| r.width).unwrap_or(0),
                height: v.resolution.map(|r| r.height).unwrap_or(0),
                frame_rate: v.frame_rate.unwrap_or(30.0),
                codecs: v.codecs.clone(),
            })
            .collect()
    }
}

/// LL-HLS `#EXT-X-SERVER-CONTROL` parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlsServerControl {
    pub can_skip_until: Option<f64>,
    pub can_skip_dateranges: bool,
    pub hold_back: Option<f64>,
    pub part_hold_back: Option<f64>,
    pub can_block_reload: bool,
}

/// LL-HLS `#EXT-X-PART` partial segment.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsPartialSegment {
    pub uri: String,
    pub duration: f64,
    pub independent: bool,
    pub byte_range: Option<ByteRange>,
    pub gap: bool,
}

/// LL-HLS `#EXT-X-PRELOAD-HINT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsPreloadHint {
    pub hint_type: String,
    pub uri: String,
    pub byte_range_start: Option<u64>,
    pub byte_range_length: Option<u64>,
}

/// LL-HLS `#EXT-X-RENDITION-REPORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsRenditionReport {
    pub uri: String,
    pub last_msn: Option<u64>,
    pub last_part: Option<u64>,
}

/// `#EXT-X-DATERANGE` timed metadata entry.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsDateRange {
    pub id: String,
    pub class: Option<String>,
    pub start_date: String,
    pub end_date: Option<String>,
    pub duration: Option<f64>,
    pub planned_duration: Option<f64>,
    pub end_on_next: bool,
    pub client_attributes: HashMap<String, String>,
}

/// A single media segment in an HLS Media Playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct HlsMediaSegment {
    pub media_sequence: u64,
    pub uri: String,
    pub duration: f64,
    pub title: Option<String>,
    pub byte_range: Option<ByteRange>,
    pub discontinuity: bool,
    pub discontinuity_sequence: u64,
    pub key: Option<HlsKey>,
    pub map: Option<HlsMap>,
    pub program_date_time: Option<String>,
    pub gap: bool,
    pub bitrate_kbps: Option<u64>,
    pub parts: Vec<HlsPartialSegment>,
}

/// Parsed RFC 8216 Media Playlist (including LL-HLS extensions).
#[derive(Debug, Clone, PartialEq)]
pub struct HlsMediaPlaylist {
    pub version: u32,
    pub target_duration: u64,
    pub media_sequence: u64,
    pub discontinuity_sequence: u64,
    pub playlist_type: Option<HlsPlaylistType>,
    pub end_list: bool,
    pub i_frames_only: bool,
    pub independent_segments: bool,
    pub start: Option<HlsStartPoint>,
    pub server_control: Option<HlsServerControl>,
    pub part_target: Option<f64>,
    pub skipped_segments: u64,
    pub segments: Vec<HlsMediaSegment>,
    /// Trailing LL-HLS partial segments belonging to the next unfinished segment.
    pub trailing_parts: Vec<HlsPartialSegment>,
    pub preload_hints: Vec<HlsPreloadHint>,
    pub rendition_reports: Vec<HlsRenditionReport>,
    pub date_ranges: Vec<HlsDateRange>,
}

impl HlsMediaPlaylist {
    /// Total duration of all media segments and trailing partial segments in seconds.
    #[must_use]
    pub fn total_duration(&self) -> f64 {
        let seg_sum: f64 = self.segments.iter().map(|s| s.duration).sum();
        let part_sum: f64 = self.trailing_parts.iter().map(|p| p.duration).sum();
        seg_sum + part_sum
    }

    /// Returns `true` if this is a live / sliding-window playlist (no `#EXT-X-ENDLIST`).
    #[must_use]
    pub fn is_live(&self) -> bool {
        !self.end_list && self.playlist_type != Some(HlsPlaylistType::Vod)
    }

    /// Computes the recommended live-edge playback start offset from the start
    /// of the playlist (RFC 8216 Section 6.3.3: 3 * targetDuration, or LL-HLS
    /// `PART-HOLD-BACK` / `HOLD-BACK`).
    #[must_use]
    pub fn live_edge_offset(&self) -> f64 {
        let total = self.total_duration();
        let hold_back = self
            .server_control
            .and_then(|sc| sc.part_hold_back.or(sc.hold_back))
            .unwrap_or((self.target_duration as f64) * 3.0);
        (total - hold_back).max(0.0)
    }

    /// Finds the segment index and local offset within that segment for a given
    /// presentation timestamp (relative to playlist start).
    #[must_use]
    pub fn segment_at_time(&self, time_secs: f64) -> Option<(usize, f64)> {
        if self.segments.is_empty() || time_secs < 0.0 {
            return None;
        }
        let mut cursor = 0.0;
        for (idx, seg) in self.segments.iter().enumerate() {
            if time_secs < cursor + seg.duration {
                return Some((idx, time_secs - cursor));
            }
            cursor += seg.duration;
        }
        None
    }
}

/// Top-level parsed HLS playlist (either Master or Media).
#[derive(Debug, Clone, PartialEq)]
pub enum HlsPlaylist {
    Master(HlsMasterPlaylist),
    Media(HlsMediaPlaylist),
}

/// Parses an RFC 8216 HLS M3U8 playlist (auto-detecting Master vs Media).
pub fn parse_hls_playlist(input: &str, base_uri: Option<&str>) -> Result<HlsPlaylist, ManifestError> {
    let cleaned = input.strip_prefix('\u{feff}').unwrap_or(input);
    let lines: Vec<&str> = cleaned.lines().map(str::trim).collect();

    let first_non_empty = lines.iter().find(|l| !l.is_empty()).copied();
    if first_non_empty != Some("#EXTM3U") {
        return Err(ManifestError::MissingExtM3uHeader);
    }

    let is_master = lines.iter().any(|l| {
        l.starts_with("#EXT-X-STREAM-INF:")
            || l.starts_with("#EXT-X-MEDIA:")
            || l.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
            || l.starts_with("#EXT-X-SESSION-DATA:")
            || l.starts_with("#EXT-X-SESSION-KEY:")
    });

    if is_master {
        parse_hls_master(&lines, base_uri).map(HlsPlaylist::Master)
    } else {
        parse_hls_media(&lines, base_uri).map(HlsPlaylist::Media)
    }
}

fn parse_hls_master(lines: &[&str], base_uri: Option<&str>) -> Result<HlsMasterPlaylist, ManifestError> {
    let mut playlist = HlsMasterPlaylist {
        version: 1,
        independent_segments: false,
        start: None,
        variants: Vec::new(),
        i_frame_streams: Vec::new(),
        media: Vec::new(),
        session_data: Vec::new(),
        session_keys: Vec::new(),
    };

    let mut pending_stream_inf: Option<(usize, HashMap<String, AttrValue>)> = None;

    for (idx, &raw_line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        if raw_line.is_empty() || raw_line == "#EXTM3U" {
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix("#EXT-X-VERSION:") {
            playlist.version = parse_u32(rest.trim(), "EXT-X-VERSION")?;
        } else if raw_line == "#EXT-X-INDEPENDENT-SEGMENTS" {
            playlist.independent_segments = true;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-START:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.start = Some(parse_start_point(&attrs, line_no)?);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-STREAM-INF:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            pending_stream_inf = Some((line_no, attrs));
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-I-FRAME-STREAM-INF:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let uri_raw = require_attr_str(&attrs, "URI", line_no)?;
            let bandwidth = require_attr_u64(&attrs, "BANDWIDTH", line_no)?;
            playlist.i_frame_streams.push(HlsIFrameStream {
                uri: resolve_uri(base_uri, uri_raw),
                bandwidth,
                average_bandwidth: opt_attr_u64(&attrs, "AVERAGE-BANDWIDTH", line_no)?,
                codecs: opt_attr_codecs(&attrs),
                resolution: opt_attr_resolution(&attrs, line_no)?,
                hdcp_level: opt_attr_string(&attrs, "HDCP-LEVEL"),
                video_group: opt_attr_string(&attrs, "VIDEO"),
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-MEDIA:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.media.push(parse_media_rendition(&attrs, base_uri, line_no)?);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-SESSION-DATA:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let data_id = require_attr_str(&attrs, "DATA-ID", line_no)?.to_string();
            let value = opt_attr_string(&attrs, "VALUE");
            let uri = opt_attr_string(&attrs, "URI").map(|u| resolve_uri(base_uri, &u));
            let language = opt_attr_string(&attrs, "LANGUAGE");
            playlist.session_data.push(HlsSessionData {
                data_id,
                value,
                uri,
                language,
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-SESSION-KEY:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.session_keys.push(parse_hls_key(&attrs, base_uri, line_no)?);
        } else if raw_line.starts_with('#') {
            // Ignore unknown tags / comments per RFC 8216 Section 6.3.1
        } else if let Some((inf_line, attrs)) = pending_stream_inf.take() {
            let bandwidth = require_attr_u64(&attrs, "BANDWIDTH", inf_line)?;
            let closed_captions_group = match attrs.get("CLOSED-CAPTIONS") {
                Some(AttrValue::Quoted(s)) => Some(s.clone()),
                Some(AttrValue::Bare(b)) if b == "NONE" => None,
                Some(AttrValue::Bare(b)) => Some(b.clone()),
                None => None,
            };
            playlist.variants.push(HlsVariantStream {
                uri: resolve_uri(base_uri, raw_line),
                bandwidth,
                average_bandwidth: opt_attr_u64(&attrs, "AVERAGE-BANDWIDTH", inf_line)?,
                codecs: opt_attr_codecs(&attrs),
                resolution: opt_attr_resolution(&attrs, inf_line)?,
                frame_rate: opt_attr_f64(&attrs, "FRAME-RATE", inf_line)?,
                hdcp_level: opt_attr_string(&attrs, "HDCP-LEVEL"),
                video_range: opt_attr_string(&attrs, "VIDEO-RANGE"),
                audio_group: opt_attr_string(&attrs, "AUDIO"),
                video_group: opt_attr_string(&attrs, "VIDEO"),
                subtitles_group: opt_attr_string(&attrs, "SUBTITLES"),
                closed_captions_group,
                score: opt_attr_f64(&attrs, "SCORE", inf_line)?,
            });
        }
    }

    Ok(playlist)
}

fn parse_hls_media(lines: &[&str], base_uri: Option<&str>) -> Result<HlsMediaPlaylist, ManifestError> {
    let mut playlist = HlsMediaPlaylist {
        version: 1,
        target_duration: 0,
        media_sequence: 0,
        discontinuity_sequence: 0,
        playlist_type: None,
        end_list: false,
        i_frames_only: false,
        independent_segments: false,
        start: None,
        server_control: None,
        part_target: None,
        skipped_segments: 0,
        segments: Vec::new(),
        trailing_parts: Vec::new(),
        preload_hints: Vec::new(),
        rendition_reports: Vec::new(),
        date_ranges: Vec::new(),
    };

    let mut current_key: Option<HlsKey> = None;
    let mut current_map: Option<HlsMap> = None;
    let mut current_bitrate: Option<u64> = None;
    let mut next_discontinuity = false;
    let mut current_disc_seq: u64 = 0;
    let mut next_gap = false;
    let mut next_program_date_time: Option<String> = None;
    let mut next_byte_range: Option<ByteRange> = None;
    let mut prev_byte_range_end: Option<u64> = None;
    let mut pending_extinf: Option<(f64, Option<String>)> = None;
    let mut pending_parts: Vec<HlsPartialSegment> = Vec::new();
    let mut seq_index: u64 = 0;

    for (idx, &raw_line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        if raw_line.is_empty() || raw_line == "#EXTM3U" {
            continue;
        }

        if let Some(rest) = raw_line.strip_prefix("#EXT-X-VERSION:") {
            playlist.version = parse_u32(rest.trim(), "EXT-X-VERSION")?;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-TARGETDURATION:") {
            playlist.target_duration = parse_u64(rest.trim(), "EXT-X-TARGETDURATION")?;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            playlist.media_sequence = parse_u64(rest.trim(), "EXT-X-MEDIA-SEQUENCE")?;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
            playlist.discontinuity_sequence =
                parse_u64(rest.trim(), "EXT-X-DISCONTINUITY-SEQUENCE")?;
            current_disc_seq = playlist.discontinuity_sequence;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-PLAYLIST-TYPE:") {
            playlist.playlist_type = match rest.trim() {
                "EVENT" => Some(HlsPlaylistType::Event),
                "VOD" => Some(HlsPlaylistType::Vod),
                other => {
                    return Err(ManifestError::InvalidHlsTag {
                        line: line_no,
                        detail: format!("unknown playlist type '{other}'"),
                    });
                }
            };
        } else if raw_line == "#EXT-X-ENDLIST" {
            playlist.end_list = true;
        } else if raw_line == "#EXT-X-I-FRAMES-ONLY" {
            playlist.i_frames_only = true;
        } else if raw_line == "#EXT-X-INDEPENDENT-SEGMENTS" {
            playlist.independent_segments = true;
        } else if raw_line == "#EXT-X-DISCONTINUITY" {
            next_discontinuity = true;
            current_disc_seq = current_disc_seq.saturating_add(1);
        } else if raw_line == "#EXT-X-GAP" {
            next_gap = true;
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-START:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.start = Some(parse_start_point(&attrs, line_no)?);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-SERVER-CONTROL:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.server_control = Some(HlsServerControl {
                can_skip_until: opt_attr_f64(&attrs, "CAN-SKIP-UNTIL", line_no)?,
                can_skip_dateranges: opt_attr_yes_no(&attrs, "CAN-SKIP-DATERANGES"),
                hold_back: opt_attr_f64(&attrs, "HOLD-BACK", line_no)?,
                part_hold_back: opt_attr_f64(&attrs, "PART-HOLD-BACK", line_no)?,
                can_block_reload: opt_attr_yes_no(&attrs, "CAN-BLOCK-RELOAD"),
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-PART-INF:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            playlist.part_target = Some(require_attr_f64(&attrs, "PART-TARGET", line_no)?);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-SKIP:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let skipped = require_attr_u64(&attrs, "SKIPPED-SEGMENTS", line_no)?;
            playlist.skipped_segments = playlist.skipped_segments.saturating_add(skipped);
            seq_index = seq_index.saturating_add(skipped);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-KEY:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let key = parse_hls_key(&attrs, base_uri, line_no)?;
            current_key = if key.method == HlsEncryptionMethod::None {
                None
            } else {
                Some(key)
            };
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-MAP:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let uri_raw = require_attr_str(&attrs, "URI", line_no)?;
            let byte_range = match opt_attr_string(&attrs, "BYTERANGE") {
                Some(br) => Some(parse_byte_range(&br)?),
                None => None,
            };
            current_map = Some(HlsMap {
                uri: resolve_uri(base_uri, uri_raw),
                byte_range,
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-BYTERANGE:") {
            let mut br = parse_byte_range(rest.trim())?;
            if br.offset.is_none() {
                br.offset = prev_byte_range_end;
            }
            if let Some(off) = br.offset {
                prev_byte_range_end = Some(off.saturating_add(br.length));
            }
            next_byte_range = Some(br);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            next_program_date_time = Some(rest.trim().to_string());
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-BITRATE:") {
            current_bitrate = Some(parse_u64(rest.trim(), "EXT-X-BITRATE")?);
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-PART:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let uri_raw = require_attr_str(&attrs, "URI", line_no)?;
            let duration = require_attr_f64(&attrs, "DURATION", line_no)?;
            let byte_range = match opt_attr_string(&attrs, "BYTERANGE") {
                Some(br) => Some(parse_byte_range(&br)?),
                None => None,
            };
            pending_parts.push(HlsPartialSegment {
                uri: resolve_uri(base_uri, uri_raw),
                duration,
                independent: opt_attr_yes_no(&attrs, "INDEPENDENT"),
                byte_range,
                gap: opt_attr_yes_no(&attrs, "GAP"),
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-PRELOAD-HINT:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let hint_type = require_attr_str(&attrs, "TYPE", line_no)?.to_string();
            let uri_raw = require_attr_str(&attrs, "URI", line_no)?;
            playlist.preload_hints.push(HlsPreloadHint {
                hint_type,
                uri: resolve_uri(base_uri, uri_raw),
                byte_range_start: opt_attr_u64(&attrs, "BYTERANGE-START", line_no)?,
                byte_range_length: opt_attr_u64(&attrs, "BYTERANGE-LENGTH", line_no)?,
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-RENDITION-REPORT:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let uri_raw = require_attr_str(&attrs, "URI", line_no)?;
            playlist.rendition_reports.push(HlsRenditionReport {
                uri: resolve_uri(base_uri, uri_raw),
                last_msn: opt_attr_u64(&attrs, "LAST-MSN", line_no)?,
                last_part: opt_attr_u64(&attrs, "LAST-PART", line_no)?,
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXT-X-DATERANGE:") {
            let attrs = parse_attribute_list(rest, line_no)?;
            let id = require_attr_str(&attrs, "ID", line_no)?.to_string();
            let start_date = require_attr_str(&attrs, "START-DATE", line_no)?.to_string();
            let mut client_attributes = HashMap::new();
            for (k, v) in &attrs {
                if k.starts_with("X-") {
                    client_attributes.insert(k.clone(), v.as_str().to_string());
                }
            }
            playlist.date_ranges.push(HlsDateRange {
                id,
                class: opt_attr_string(&attrs, "CLASS"),
                start_date,
                end_date: opt_attr_string(&attrs, "END-DATE"),
                duration: opt_attr_f64(&attrs, "DURATION", line_no)?,
                planned_duration: opt_attr_f64(&attrs, "PLANNED-DURATION", line_no)?,
                end_on_next: opt_attr_yes_no(&attrs, "END-ON-NEXT"),
                client_attributes,
            });
        } else if let Some(rest) = raw_line.strip_prefix("#EXTINF:") {
            let (dur_str, title) = match rest.split_once(',') {
                Some((d, t)) => {
                    let t = t.trim();
                    (d.trim(), if t.is_empty() { None } else { Some(t.to_string()) })
                }
                None => (rest.trim(), None),
            };
            let duration = parse_f64(dur_str, "EXTINF")?;
            pending_extinf = Some((duration, title));
        } else if raw_line.starts_with('#') {
            // Ignore unknown extension tags / comments.
        } else if let Some((duration, title)) = pending_extinf.take() {
            let media_sequence = playlist.media_sequence.saturating_add(seq_index);
            seq_index = seq_index.saturating_add(1);
            if next_byte_range.is_none() {
                prev_byte_range_end = None;
            }
            playlist.segments.push(HlsMediaSegment {
                media_sequence,
                uri: resolve_uri(base_uri, raw_line),
                duration,
                title,
                byte_range: next_byte_range.take(),
                discontinuity: next_discontinuity,
                discontinuity_sequence: current_disc_seq,
                key: current_key.clone(),
                map: current_map.clone(),
                program_date_time: next_program_date_time.take(),
                gap: next_gap,
                bitrate_kbps: current_bitrate,
                parts: std::mem::take(&mut pending_parts),
            });
            next_discontinuity = false;
            next_gap = false;
        }
    }

    playlist.trailing_parts = pending_parts;
    Ok(playlist)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrValue {
    Bare(String),
    Quoted(String),
}

impl AttrValue {
    fn as_str(&self) -> &str {
        match self {
            Self::Bare(s) | Self::Quoted(s) => s,
        }
    }
}

fn parse_attribute_list(
    input: &str,
    line: usize,
) -> Result<HashMap<String, AttrValue>, ManifestError> {
    let mut map = HashMap::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut pos = 0;

    while pos < len {
        while pos < len && (bytes[pos] == b' ' || bytes[pos] == b'\t' || bytes[pos] == b',') {
            pos += 1;
        }
        if pos >= len {
            break;
        }

        let key_start = pos;
        while pos < len && bytes[pos] != b'=' {
            pos += 1;
        }
        if pos >= len {
            return Err(ManifestError::InvalidHlsTag {
                line,
                detail: format!("expected '=' in attribute list near '{}'", &input[key_start..]),
            });
        }
        let key = input[key_start..pos].trim().to_string();
        pos += 1; // skip '='

        let val = if pos < len && bytes[pos] == b'"' {
            pos += 1;
            let val_start = pos;
            while pos < len && bytes[pos] != b'"' {
                pos += 1;
            }
            if pos >= len {
                return Err(ManifestError::InvalidHlsTag {
                    line,
                    detail: format!("unterminated quoted string for attribute '{key}'"),
                });
            }
            let s = input[val_start..pos].to_string();
            pos += 1; // skip closing '"'
            AttrValue::Quoted(s)
        } else {
            let val_start = pos;
            while pos < len && bytes[pos] != b',' {
                pos += 1;
            }
            AttrValue::Bare(input[val_start..pos].trim().to_string())
        };

        map.insert(key, val);
    }

    Ok(map)
}

fn require_attr_str<'a>(
    attrs: &'a HashMap<String, AttrValue>,
    key: &str,
    line: usize,
) -> Result<&'a str, ManifestError> {
    attrs
        .get(key)
        .map(AttrValue::as_str)
        .ok_or_else(|| ManifestError::InvalidHlsTag {
            line,
            detail: format!("missing required attribute '{key}'"),
        })
}

fn opt_attr_string(attrs: &HashMap<String, AttrValue>, key: &str) -> Option<String> {
    attrs.get(key).map(|v| v.as_str().to_string())
}

fn opt_attr_yes_no(attrs: &HashMap<String, AttrValue>, key: &str) -> bool {
    attrs.get(key).is_some_and(|v| v.as_str() == "YES")
}

fn require_attr_u64(
    attrs: &HashMap<String, AttrValue>,
    key: &str,
    line: usize,
) -> Result<u64, ManifestError> {
    let raw = require_attr_str(attrs, key, line)?;
    parse_u64(raw, key)
}

fn opt_attr_u64(
    attrs: &HashMap<String, AttrValue>,
    key: &str,
    _line: usize,
) -> Result<Option<u64>, ManifestError> {
    match attrs.get(key) {
        Some(v) => Ok(Some(parse_u64(v.as_str(), key)?)),
        None => Ok(None),
    }
}

fn require_attr_f64(
    attrs: &HashMap<String, AttrValue>,
    key: &str,
    line: usize,
) -> Result<f64, ManifestError> {
    let raw = require_attr_str(attrs, key, line)?;
    parse_f64(raw, key)
}

fn opt_attr_f64(
    attrs: &HashMap<String, AttrValue>,
    key: &str,
    _line: usize,
) -> Result<Option<f64>, ManifestError> {
    match attrs.get(key) {
        Some(v) => Ok(Some(parse_f64(v.as_str(), key)?)),
        None => Ok(None),
    }
}

fn opt_attr_codecs(attrs: &HashMap<String, AttrValue>) -> Vec<String> {
    match attrs.get("CODECS") {
        Some(v) => v
            .as_str()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect(),
        None => Vec::new(),
    }
}

fn opt_attr_resolution(
    attrs: &HashMap<String, AttrValue>,
    line: usize,
) -> Result<Option<Resolution>, ManifestError> {
    let Some(val) = attrs.get("RESOLUTION") else {
        return Ok(None);
    };
    let s = val.as_str();
    let Some((w, h)) = s.split_once('x').or_else(|| s.split_once('X')) else {
        return Err(ManifestError::InvalidHlsTag {
            line,
            detail: format!("invalid RESOLUTION '{s}'"),
        });
    };
    Ok(Some(Resolution {
        width: parse_u32(w, "RESOLUTION width")?,
        height: parse_u32(h, "RESOLUTION height")?,
    }))
}

fn parse_start_point(
    attrs: &HashMap<String, AttrValue>,
    line: usize,
) -> Result<HlsStartPoint, ManifestError> {
    let time_offset = require_attr_f64(attrs, "TIME-OFFSET", line)?;
    let precise = opt_attr_yes_no(attrs, "PRECISE");
    Ok(HlsStartPoint {
        time_offset,
        precise,
    })
}

fn parse_media_rendition(
    attrs: &HashMap<String, AttrValue>,
    base_uri: Option<&str>,
    line: usize,
) -> Result<HlsMediaRendition, ManifestError> {
    let media_type = match require_attr_str(attrs, "TYPE", line)? {
        "AUDIO" => HlsMediaType::Audio,
        "VIDEO" => HlsMediaType::Video,
        "SUBTITLES" => HlsMediaType::Subtitles,
        "CLOSED-CAPTIONS" => HlsMediaType::ClosedCaptions,
        other => {
            return Err(ManifestError::InvalidHlsTag {
                line,
                detail: format!("unknown EXT-X-MEDIA TYPE '{other}'"),
            });
        }
    };
    let group_id = require_attr_str(attrs, "GROUP-ID", line)?.to_string();
    let name = require_attr_str(attrs, "NAME", line)?.to_string();
    let uri = opt_attr_string(attrs, "URI").map(|u| resolve_uri(base_uri, &u));
    let characteristics = opt_attr_string(attrs, "CHARACTERISTICS")
        .map(|c| {
            c.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    Ok(HlsMediaRendition {
        media_type,
        group_id,
        name,
        uri,
        language: opt_attr_string(attrs, "LANGUAGE"),
        assoc_language: opt_attr_string(attrs, "ASSOC-LANGUAGE"),
        default: opt_attr_yes_no(attrs, "DEFAULT"),
        autoselect: opt_attr_yes_no(attrs, "AUTOSELECT"),
        forced: opt_attr_yes_no(attrs, "FORCED"),
        instream_id: opt_attr_string(attrs, "INSTREAM-ID"),
        characteristics,
        channels: opt_attr_string(attrs, "CHANNELS"),
    })
}

fn parse_hls_key(
    attrs: &HashMap<String, AttrValue>,
    base_uri: Option<&str>,
    line: usize,
) -> Result<HlsKey, ManifestError> {
    let method = match require_attr_str(attrs, "METHOD", line)? {
        "NONE" => HlsEncryptionMethod::None,
        "AES-128" => HlsEncryptionMethod::Aes128,
        "SAMPLE-AES" => HlsEncryptionMethod::SampleAes,
        "SAMPLE-AES-CTR" => HlsEncryptionMethod::SampleAesCtr,
        other => {
            return Err(ManifestError::InvalidHlsTag {
                line,
                detail: format!("unknown EXT-X-KEY METHOD '{other}'"),
            });
        }
    };
    let uri = opt_attr_string(attrs, "URI").map(|u| resolve_uri(base_uri, &u));
    let iv = match opt_attr_string(attrs, "IV") {
        Some(hex) => Some(parse_hex_sequence(&hex, line)?),
        None => None,
    };
    Ok(HlsKey {
        method,
        uri,
        iv,
        key_format: opt_attr_string(attrs, "KEYFORMAT"),
        key_format_versions: opt_attr_string(attrs, "KEYFORMATVERSIONS"),
    })
}

fn parse_hex_sequence(raw: &str, line: usize) -> Result<Vec<u8>, ManifestError> {
    let digits = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .unwrap_or(raw);
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(ManifestError::InvalidHlsTag {
            line,
            detail: format!("invalid hex sequence '{raw}'"),
        });
    }
    let mut out = Vec::with_capacity(digits.len() / 2);
    for chunk in digits.as_bytes().as_chunks::<2>().0 {
        let s = std::str::from_utf8(chunk).map_err(|_| ManifestError::InvalidHlsTag {
            line,
            detail: format!("non-UTF8 hex sequence '{raw}'"),
        })?;
        let byte = u8::from_str_radix(s, 16).map_err(|_| ManifestError::InvalidHlsTag {
            line,
            detail: format!("invalid hex byte '{s}' in '{raw}'"),
        })?;
        out.push(byte);
    }
    Ok(out)
}

fn parse_byte_range(raw: &str) -> Result<ByteRange, ManifestError> {
    if let Some((len_s, off_s)) = raw.split_once('@') {
        let length = len_s
            .trim()
            .parse::<u64>()
            .map_err(|_| ManifestError::InvalidByteRange(raw.to_string()))?;
        let offset = off_s
            .trim()
            .parse::<u64>()
            .map_err(|_| ManifestError::InvalidByteRange(raw.to_string()))?;
        Ok(ByteRange {
            length,
            offset: Some(offset),
        })
    } else {
        let length = raw
            .trim()
            .parse::<u64>()
            .map_err(|_| ManifestError::InvalidByteRange(raw.to_string()))?;
        Ok(ByteRange {
            length,
            offset: None,
        })
    }
}

fn parse_u32(raw: &str, context: &str) -> Result<u32, ManifestError> {
    raw.parse::<u32>().map_err(|_| ManifestError::InvalidNumber {
        context: context.to_string(),
        raw: raw.to_string(),
    })
}

fn parse_u64(raw: &str, context: &str) -> Result<u64, ManifestError> {
    raw.parse::<u64>().map_err(|_| ManifestError::InvalidNumber {
        context: context.to_string(),
        raw: raw.to_string(),
    })
}

fn parse_i64(raw: &str, context: &str) -> Result<i64, ManifestError> {
    raw.parse::<i64>().map_err(|_| ManifestError::InvalidNumber {
        context: context.to_string(),
        raw: raw.to_string(),
    })
}

fn parse_f64(raw: &str, context: &str) -> Result<f64, ManifestError> {
    let v = raw.parse::<f64>().map_err(|_| ManifestError::InvalidNumber {
        context: context.to_string(),
        raw: raw.to_string(),
    })?;
    if !v.is_finite() {
        return Err(ManifestError::InvalidNumber {
            context: context.to_string(),
            raw: raw.to_string(),
        });
    }
    Ok(v)
}

// ============================================================================
// Part 2: ISO/IEC 23009-1 DASH MPD XML Parser & Segment Resolver
// ============================================================================

/// Lightweight pure-Rust XML element tree for DASH MPD documents.
#[derive(Debug, Clone, PartialEq, Eq)]
struct XmlNode {
    name: String,
    attrs: HashMap<String, String>,
    children: Vec<XmlNode>,
    text: String,
}

impl XmlNode {
    fn local_name(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or(&self.name)
    }

    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str).or_else(|| {
            self.attrs
                .iter()
                .find(|(k, _)| k.rsplit(':').next() == Some(key))
                .map(|(_, v)| v.as_str())
        })
    }

    fn child(&self, local: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.local_name() == local)
    }

    fn children_named<'a>(&'a self, local: &'a str) -> impl Iterator<Item = &'a XmlNode> {
        self.children.iter().filter(move |c| c.local_name() == local)
    }
}

struct XmlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> XmlParser<'a> {
    fn new(src: &'a str) -> Self {
        let cleaned = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src: cleaned,
            bytes: cleaned.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_misc(&mut self) -> Result<(), ManifestError> {
        loop {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            if self.starts_with("<!--") {
                let Some(end) = self.src[self.pos + 4..].find("-->") else {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: "unterminated XML comment".into(),
                    });
                };
                self.pos += 4 + end + 3;
            } else if self.starts_with("<?") {
                let Some(end) = self.src[self.pos + 2..].find("?>") else {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: "unterminated processing instruction".into(),
                    });
                };
                self.pos += 2 + end + 2;
            } else if self.starts_with("<!DOCTYPE") {
                let Some(end) = self.src[self.pos..].find('>') else {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: "unterminated DOCTYPE".into(),
                    });
                };
                self.pos += end + 1;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn starts_with(&self, needle: &str) -> bool {
        self.src[self.pos..].starts_with(needle)
    }

    fn parse_document(&mut self) -> Result<XmlNode, ManifestError> {
        self.skip_ws_and_misc()?;
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'<' {
            return Err(ManifestError::InvalidXml {
                offset: self.pos,
                detail: "expected root XML element".into(),
            });
        }
        self.parse_element()
    }

    fn parse_element(&mut self) -> Result<XmlNode, ManifestError> {
        let start_offset = self.pos;
        if self.bytes.get(self.pos) != Some(&b'<') {
            return Err(ManifestError::InvalidXml {
                offset: self.pos,
                detail: "expected '<'".into(),
            });
        }
        self.pos += 1;

        let name = self.parse_name()?;
        let mut attrs = HashMap::new();

        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(ManifestError::InvalidXml {
                    offset: start_offset,
                    detail: format!("unclosed start tag <{name}>"),
                });
            }
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(XmlNode {
                    name,
                    attrs,
                    children: Vec::new(),
                    text: String::new(),
                });
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                break;
            }
            let attr_name = self.parse_name()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'=') {
                return Err(ManifestError::InvalidXml {
                    offset: self.pos,
                    detail: format!("expected '=' after attribute '{attr_name}'"),
                });
            }
            self.pos += 1;
            self.skip_ws();
            let attr_val = self.parse_attr_value()?;
            attrs.insert(attr_name, attr_val);
        }

        let mut children = Vec::new();
        let mut text = String::new();

        loop {
            if self.pos >= self.bytes.len() {
                return Err(ManifestError::InvalidXml {
                    offset: start_offset,
                    detail: format!("unclosed element <{name}>"),
                });
            }
            if self.starts_with("</") {
                self.pos += 2;
                let close_name = self.parse_name()?;
                self.skip_ws();
                if self.bytes.get(self.pos) != Some(&b'>') {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: format!("expected '>' closing </{close_name}>"),
                    });
                }
                self.pos += 1;
                if close_name != name {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: format!("mismatched closing tag </{close_name}> for <{name}>"),
                    });
                }
                break;
            } else if self.starts_with("<!--") {
                let Some(end) = self.src[self.pos + 4..].find("-->") else {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: "unterminated XML comment".into(),
                    });
                };
                self.pos += 4 + end + 3;
            } else if self.starts_with("<![CDATA[") {
                let cdata_start = self.pos + 9;
                let Some(end) = self.src[cdata_start..].find("]]>") else {
                    return Err(ManifestError::InvalidXml {
                        offset: self.pos,
                        detail: "unterminated CDATA section".into(),
                    });
                };
                text.push_str(&self.src[cdata_start..cdata_start + end]);
                self.pos = cdata_start + end + 3;
            } else if self.bytes[self.pos] == b'<' {
                children.push(self.parse_element()?);
            } else {
                let txt_start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
                    self.pos += 1;
                }
                let raw = &self.src[txt_start..self.pos];
                text.push_str(&unescape_xml(raw));
            }
        }

        Ok(XmlNode {
            name,
            attrs,
            children,
            text,
        })
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_name(&mut self) -> Result<String, ManifestError> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(ManifestError::InvalidXml {
                offset: self.pos,
                detail: "expected XML identifier".into(),
            });
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_attr_value(&mut self) -> Result<String, ManifestError> {
        let Some(&quote) = self.bytes.get(self.pos) else {
            return Err(ManifestError::InvalidXml {
                offset: self.pos,
                detail: "expected quoted attribute value".into(),
            });
        };
        if quote != b'"' && quote != b'\'' {
            return Err(ManifestError::InvalidXml {
                offset: self.pos,
                detail: "attribute value must be quoted".into(),
            });
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != quote {
            self.pos += 1;
        }
        if self.pos >= self.bytes.len() {
            return Err(ManifestError::InvalidXml {
                offset: start,
                detail: "unterminated attribute string".into(),
            });
        }
        let raw = &self.src[start..self.pos];
        self.pos += 1;
        Ok(unescape_xml(raw))
    }
}

fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            match entity {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                num if num.starts_with('#') => {
                    let parsed = if let Some(hex) =
                        num.strip_prefix("#x").or_else(|| num.strip_prefix("#X"))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num[1..].parse::<u32>().ok()
                    };
                    if let Some(ch) = parsed.and_then(char::from_u32) {
                        out.push(ch);
                    } else {
                        out.push('&');
                        out.push_str(entity);
                        out.push(';');
                    }
                }
                _ => {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            rest = &after[semi + 1..];
        } else {
            out.push('&');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Parses an ISO 8601 duration string (e.g. `PT1H2M3.5S`, `P0DT0H0M10S`) into seconds.
pub fn parse_iso8601_duration(raw: &str) -> Result<f64, ManifestError> {
    let s = raw.trim();
    let Some(mut rest) = s.strip_prefix('P') else {
        return Err(ManifestError::InvalidDuration(raw.to_string()));
    };
    if rest.is_empty() {
        return Err(ManifestError::InvalidDuration(raw.to_string()));
    }

    let mut total_secs = 0.0;
    let mut in_time = false;
    let mut parsed_any = false;

    while !rest.is_empty() {
        if let Some(after_t) = rest.strip_prefix('T') {
            in_time = true;
            rest = after_t;
            continue;
        }
        let num_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_end == 0 || num_end >= rest.len() {
            return Err(ManifestError::InvalidDuration(raw.to_string()));
        }
        let val: f64 = rest[..num_end]
            .parse()
            .map_err(|_| ManifestError::InvalidDuration(raw.to_string()))?;
        let unit = rest.as_bytes()[num_end] as char;
        rest = &rest[num_end + 1..];
        parsed_any = true;

        match (in_time, unit) {
            (false, 'Y') => total_secs += val * 365.0 * 86_400.0,
            (false, 'M') => total_secs += val * 30.0 * 86_400.0,
            (false, 'W') => total_secs += val * 7.0 * 86_400.0,
            (false, 'D') => total_secs += val * 86_400.0,
            (true, 'H') => total_secs += val * 3_600.0,
            (true, 'M') => total_secs += val * 60.0,
            (true, 'S') => total_secs += val,
            _ => return Err(ManifestError::InvalidDuration(raw.to_string())),
        }
    }

    if !parsed_any {
        return Err(ManifestError::InvalidDuration(raw.to_string()));
    }
    Ok(total_secs)
}

/// MPD presentation type (`static` = VOD, `dynamic` = Live).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashMpdType {
    Static,
    Dynamic,
}

/// DASH `<ContentProtection>` descriptor (Widevine, PlayReady, CENC, ClearKey).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashContentProtection {
    pub scheme_id_uri: String,
    pub value: Option<String>,
    pub default_kid: Option<String>,
    pub pssh_base64: Option<String>,
}

/// DASH `<SegmentTimeline>` `<S>` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DashTimelineEntry {
    /// Start time in `timescale` units (`@t`).
    pub start_time: Option<u64>,
    /// Segment duration in `timescale` units (`@d`).
    pub duration: u64,
    /// Repeat count (`@r`). `0` = single segment, `N > 0` = N additional repeats,
    /// `-1` = repeat until end of period.
    pub repeat: i64,
}

/// DASH `<SegmentTemplate>` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashSegmentTemplate {
    pub timescale: u64,
    pub duration: Option<u64>,
    pub start_number: u64,
    pub presentation_time_offset: u64,
    pub media: Option<String>,
    pub initialization: Option<String>,
    pub timeline: Vec<DashTimelineEntry>,
}

/// DASH `<SegmentBase>` definition (e.g., single-file on-demand profile).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashSegmentBase {
    pub timescale: u64,
    pub presentation_time_offset: u64,
    pub index_range: Option<String>,
    pub index_range_exact: bool,
    pub initialization_range: Option<String>,
    pub initialization_source_url: Option<String>,
}

/// A single `<SegmentURL>` inside `<SegmentList>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashSegmentUrl {
    pub media: Option<String>,
    pub media_range: Option<String>,
    pub index: Option<String>,
    pub index_range: Option<String>,
}

/// DASH `<SegmentList>` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DashSegmentList {
    pub timescale: u64,
    pub duration: Option<u64>,
    pub start_number: u64,
    pub presentation_time_offset: u64,
    pub initialization_source_url: Option<String>,
    pub initialization_range: Option<String>,
    pub segment_urls: Vec<DashSegmentUrl>,
}

/// DASH `<Representation>` inside an `<AdaptationSet>`.
#[derive(Debug, Clone, PartialEq)]
pub struct DashRepresentation {
    pub id: String,
    pub bandwidth: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub sar: Option<String>,
    pub audio_sampling_rate: Option<u32>,
    pub codecs: Option<String>,
    pub mime_type: Option<String>,
    pub base_urls: Vec<String>,
    pub segment_template: Option<DashSegmentTemplate>,
    pub segment_base: Option<DashSegmentBase>,
    pub segment_list: Option<DashSegmentList>,
    pub content_protections: Vec<DashContentProtection>,
}

/// DASH `<AdaptationSet>` inside a `<Period>`.
#[derive(Debug, Clone, PartialEq)]
pub struct DashAdaptationSet {
    pub id: Option<String>,
    pub content_type: Option<String>,
    pub mime_type: Option<String>,
    pub codecs: Option<String>,
    pub lang: Option<String>,
    pub segment_alignment: bool,
    pub subsegment_alignment: bool,
    pub bitstream_switching: bool,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub base_urls: Vec<String>,
    pub roles: Vec<String>,
    pub content_protections: Vec<DashContentProtection>,
    pub segment_template: Option<DashSegmentTemplate>,
    pub segment_base: Option<DashSegmentBase>,
    pub segment_list: Option<DashSegmentList>,
    pub representations: Vec<DashRepresentation>,
}

/// DASH `<Period>` inside `<MPD>`.
#[derive(Debug, Clone, PartialEq)]
pub struct DashPeriod {
    pub id: Option<String>,
    pub start: Option<f64>,
    pub duration: Option<f64>,
    pub base_urls: Vec<String>,
    pub adaptation_sets: Vec<DashAdaptationSet>,
}

/// Concrete resolved media segment generated from DASH `SegmentTemplate`,
/// `SegmentList`, or `SegmentBase`.
#[derive(Debug, Clone, PartialEq)]
pub struct DashResolvedSegment {
    pub number: u64,
    pub start_time_secs: f64,
    pub duration_secs: f64,
    pub media_url: String,
    pub init_url: Option<String>,
    pub media_range: Option<String>,
}

/// Parsed ISO/IEC 23009-1 DASH MPD manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct DashMpd {
    pub id: Option<String>,
    pub mpd_type: DashMpdType,
    pub profiles: Vec<String>,
    pub media_presentation_duration: Option<f64>,
    pub min_buffer_time: Option<f64>,
    pub minimum_update_period: Option<f64>,
    pub availability_start_time: Option<String>,
    pub time_shift_buffer_depth: Option<f64>,
    pub suggested_presentation_delay: Option<f64>,
    pub base_urls: Vec<String>,
    pub periods: Vec<DashPeriod>,
}

impl DashMpd {
    /// Resolves the effective BaseURL chain for a given period, adaptation set,
    /// and representation.
    #[must_use]
    pub fn effective_base_url(
        &self,
        manifest_url: Option<&str>,
        period: &DashPeriod,
        adaptation: &DashAdaptationSet,
        rep: &DashRepresentation,
    ) -> Option<String> {
        let mut current = manifest_url.map(String::from);
        for candidate in [
            self.base_urls.first(),
            period.base_urls.first(),
            adaptation.base_urls.first(),
            rep.base_urls.first(),
        ]
        .into_iter()
        .flatten()
        {
            current = Some(resolve_uri(current.as_deref(), candidate));
        }
        current
    }

    /// Resolves all concrete media segments for a `(period, adaptation, rep)` triple.
    pub fn resolve_segments(
        &self,
        manifest_url: Option<&str>,
        period_idx: usize,
        adaptation_idx: usize,
        rep_idx: usize,
    ) -> Result<Vec<DashResolvedSegment>, ManifestError> {
        let period = self
            .periods
            .get(period_idx)
            .ok_or_else(|| ManifestError::MissingMpdField("period index".into()))?;
        let adaptation = period
            .adaptation_sets
            .get(adaptation_idx)
            .ok_or_else(|| ManifestError::MissingMpdField("adaptation set index".into()))?;
        let rep = adaptation
            .representations
            .get(rep_idx)
            .ok_or_else(|| ManifestError::MissingMpdField("representation index".into()))?;

        let base = self.effective_base_url(manifest_url, period, adaptation, rep);
        let period_duration = period
            .duration
            .or(self.media_presentation_duration)
            .unwrap_or(0.0);

        // Merge SegmentTemplate (Representation overrides AdaptationSet).
        if let Some(tpl) = merge_segment_template(
            adaptation.segment_template.as_ref(),
            rep.segment_template.as_ref(),
        ) {
            return expand_segment_template(&tpl, rep, base.as_deref(), period_duration);
        }

        // SegmentList
        if let Some(list) = rep
            .segment_list
            .as_ref()
            .or(adaptation.segment_list.as_ref())
        {
            return expand_segment_list(list, base.as_deref());
        }

        // SegmentBase (single-file on-demand)
        if let Some(sb) = rep
            .segment_base
            .as_ref()
            .or(adaptation.segment_base.as_ref())
        {
            let media_url = base.clone().unwrap_or_default();
            let init_url = sb
                .initialization_source_url
                .as_deref()
                .map(|u| resolve_uri(base.as_deref(), u))
                .or_else(|| Some(media_url.clone()));
            return Ok(vec![DashResolvedSegment {
                number: 1,
                start_time_secs: 0.0,
                duration_secs: period_duration,
                media_url,
                init_url,
                media_range: sb.index_range.clone(),
            }]);
        }

        Ok(Vec::new())
    }

    /// Converts all representations in an `AdaptationSet` into `AbrRepresentation`s.
    #[must_use]
    pub fn adaptation_to_abr(&self, period_idx: usize, adaptation_idx: usize) -> Vec<AbrRepresentation> {
        let Some(period) = self.periods.get(period_idx) else {
            return Vec::new();
        };
        let Some(adp) = period.adaptation_sets.get(adaptation_idx) else {
            return Vec::new();
        };
        adp.representations
            .iter()
            .map(|r| {
                let codecs = r
                    .codecs
                    .as_deref()
                    .or(adp.codecs.as_deref())
                    .map(|c| {
                        c.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                AbrRepresentation {
                    id: r.id.clone(),
                    bandwidth_bps: r.bandwidth,
                    peak_bandwidth_bps: r.bandwidth,
                    width: r.width.or(adp.max_width).unwrap_or(0),
                    height: r.height.or(adp.max_height).unwrap_or(0),
                    frame_rate: r.frame_rate.unwrap_or(30.0),
                    codecs,
                }
            })
            .collect()
    }
}

/// Parses a DASH MPD XML string into a structured `DashMpd`.
pub fn parse_dash_mpd(xml: &str) -> Result<DashMpd, ManifestError> {
    let mut parser = XmlParser::new(xml);
    let root = parser.parse_document()?;
    if root.local_name() != "MPD" {
        return Err(ManifestError::MissingMpdField("root <MPD> element".into()));
    }

    let mpd_type = match root.attr("type").unwrap_or("static") {
        "static" => DashMpdType::Static,
        "dynamic" => DashMpdType::Dynamic,
        other => {
            return Err(ManifestError::InvalidXml {
                offset: 0,
                detail: format!("unknown MPD type '{other}'"),
            });
        }
    };

    let profiles = root
        .attr("profiles")
        .map(|p| {
            p.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();

    let media_presentation_duration = root
        .attr("mediaPresentationDuration")
        .map(parse_iso8601_duration)
        .transpose()?;
    let min_buffer_time = root
        .attr("minBufferTime")
        .map(parse_iso8601_duration)
        .transpose()?;
    let minimum_update_period = root
        .attr("minimumUpdatePeriod")
        .map(parse_iso8601_duration)
        .transpose()?;
    let time_shift_buffer_depth = root
        .attr("timeShiftBufferDepth")
        .map(parse_iso8601_duration)
        .transpose()?;
    let suggested_presentation_delay = root
        .attr("suggestedPresentationDelay")
        .map(parse_iso8601_duration)
        .transpose()?;

    let base_urls = extract_base_urls(&root);
    let mut periods = Vec::new();
    for p_node in root.children_named("Period") {
        periods.push(parse_dash_period(p_node)?);
    }

    Ok(DashMpd {
        id: root.attr("id").map(String::from),
        mpd_type,
        profiles,
        media_presentation_duration,
        min_buffer_time,
        minimum_update_period,
        availability_start_time: root.attr("availabilityStartTime").map(String::from),
        time_shift_buffer_depth,
        suggested_presentation_delay,
        base_urls,
        periods,
    })
}

fn extract_base_urls(node: &XmlNode) -> Vec<String> {
    node.children_named("BaseURL")
        .map(|b| b.text.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_dash_period(node: &XmlNode) -> Result<DashPeriod, ManifestError> {
    let start = node.attr("start").map(parse_iso8601_duration).transpose()?;
    let duration = node
        .attr("duration")
        .map(parse_iso8601_duration)
        .transpose()?;
    let base_urls = extract_base_urls(node);
    let mut adaptation_sets = Vec::new();
    for adp in node.children_named("AdaptationSet") {
        adaptation_sets.push(parse_dash_adaptation_set(adp)?);
    }
    Ok(DashPeriod {
        id: node.attr("id").map(String::from),
        start,
        duration,
        base_urls,
        adaptation_sets,
    })
}

fn parse_dash_adaptation_set(node: &XmlNode) -> Result<DashAdaptationSet, ManifestError> {
    let roles = node
        .children_named("Role")
        .filter_map(|r| r.attr("value").map(String::from))
        .collect();
    let content_protections = parse_content_protections(node);
    let segment_template = node
        .child("SegmentTemplate")
        .map(parse_segment_template)
        .transpose()?;
    let segment_base = node
        .child("SegmentBase")
        .map(parse_segment_base)
        .transpose()?;
    let segment_list = node
        .child("SegmentList")
        .map(parse_segment_list)
        .transpose()?;

    let mut representations = Vec::new();
    for rep in node.children_named("Representation") {
        representations.push(parse_dash_representation(rep)?);
    }

    Ok(DashAdaptationSet {
        id: node.attr("id").map(String::from),
        content_type: node.attr("contentType").map(String::from),
        mime_type: node.attr("mimeType").map(String::from),
        codecs: node.attr("codecs").map(String::from),
        lang: node.attr("lang").map(String::from),
        segment_alignment: node.attr("segmentAlignment") == Some("true"),
        subsegment_alignment: node.attr("subsegmentAlignment") == Some("true"),
        bitstream_switching: node.attr("bitstreamSwitching") == Some("true"),
        max_width: node
            .attr("maxWidth")
            .map(|v| parse_u32(v, "maxWidth"))
            .transpose()?,
        max_height: node
            .attr("maxHeight")
            .map(|v| parse_u32(v, "maxHeight"))
            .transpose()?,
        base_urls: extract_base_urls(node),
        roles,
        content_protections,
        segment_template,
        segment_base,
        segment_list,
        representations,
    })
}

fn parse_dash_representation(node: &XmlNode) -> Result<DashRepresentation, ManifestError> {
    let id = node
        .attr("id")
        .ok_or_else(|| ManifestError::MissingMpdField("Representation@id".into()))?
        .to_string();
    let bandwidth_raw = node
        .attr("bandwidth")
        .ok_or_else(|| ManifestError::MissingMpdField("Representation@bandwidth".into()))?;
    let bandwidth = parse_u64(bandwidth_raw, "Representation@bandwidth")?;

    let frame_rate = match node.attr("frameRate") {
        Some(fr) => Some(parse_dash_frame_rate(fr)?),
        None => None,
    };

    Ok(DashRepresentation {
        id,
        bandwidth,
        width: node
            .attr("width")
            .map(|v| parse_u32(v, "Representation@width"))
            .transpose()?,
        height: node
            .attr("height")
            .map(|v| parse_u32(v, "Representation@height"))
            .transpose()?,
        frame_rate,
        sar: node.attr("sar").map(String::from),
        audio_sampling_rate: node
            .attr("audioSamplingRate")
            .map(|v| parse_u32(v, "audioSamplingRate"))
            .transpose()?,
        codecs: node.attr("codecs").map(String::from),
        mime_type: node.attr("mimeType").map(String::from),
        base_urls: extract_base_urls(node),
        segment_template: node
            .child("SegmentTemplate")
            .map(parse_segment_template)
            .transpose()?,
        segment_base: node
            .child("SegmentBase")
            .map(parse_segment_base)
            .transpose()?,
        segment_list: node
            .child("SegmentList")
            .map(parse_segment_list)
            .transpose()?,
        content_protections: parse_content_protections(node),
    })
}

fn parse_dash_frame_rate(raw: &str) -> Result<f64, ManifestError> {
    if let Some((num, den)) = raw.split_once('/') {
        let n = parse_f64(num.trim(), "frameRate numerator")?;
        let d = parse_f64(den.trim(), "frameRate denominator")?;
        if d <= 0.0 {
            return Err(ManifestError::InvalidNumber {
                context: "frameRate denominator".into(),
                raw: raw.to_string(),
            });
        }
        Ok(n / d)
    } else {
        parse_f64(raw.trim(), "frameRate")
    }
}

fn parse_content_protections(node: &XmlNode) -> Vec<DashContentProtection> {
    node.children_named("ContentProtection")
        .map(|cp| {
            let pssh_base64 = cp
                .child("pssh")
                .map(|p| p.text.trim().to_string())
                .filter(|s| !s.is_empty());
            DashContentProtection {
                scheme_id_uri: cp.attr("schemeIdUri").unwrap_or_default().to_string(),
                value: cp.attr("value").map(String::from),
                default_kid: cp.attr("default_KID").map(String::from),
                pssh_base64,
            }
        })
        .collect()
}

fn parse_segment_template(node: &XmlNode) -> Result<DashSegmentTemplate, ManifestError> {
    let timescale = node
        .attr("timescale")
        .map(|v| parse_u64(v, "SegmentTemplate@timescale"))
        .transpose()?
        .unwrap_or(1);
    let duration = node
        .attr("duration")
        .map(|v| parse_u64(v, "SegmentTemplate@duration"))
        .transpose()?;
    let start_number = node
        .attr("startNumber")
        .map(|v| parse_u64(v, "SegmentTemplate@startNumber"))
        .transpose()?
        .unwrap_or(1);
    let presentation_time_offset = node
        .attr("presentationTimeOffset")
        .map(|v| parse_u64(v, "SegmentTemplate@presentationTimeOffset"))
        .transpose()?
        .unwrap_or(0);

    let mut timeline = Vec::new();
    if let Some(tl_node) = node.child("SegmentTimeline") {
        for s_node in tl_node.children_named("S") {
            let start_time = s_node
                .attr("t")
                .map(|v| parse_u64(v, "S@t"))
                .transpose()?;
            let d_raw = s_node
                .attr("d")
                .ok_or_else(|| ManifestError::MissingMpdField("SegmentTimeline S@d".into()))?;
            let duration_s = parse_u64(d_raw, "S@d")?;
            let repeat = s_node
                .attr("r")
                .map(|v| parse_i64(v, "S@r"))
                .transpose()?
                .unwrap_or(0);
            timeline.push(DashTimelineEntry {
                start_time,
                duration: duration_s,
                repeat,
            });
        }
    }

    Ok(DashSegmentTemplate {
        timescale: timescale.max(1),
        duration,
        start_number,
        presentation_time_offset,
        media: node.attr("media").map(String::from),
        initialization: node.attr("initialization").map(String::from),
        timeline,
    })
}

fn parse_segment_base(node: &XmlNode) -> Result<DashSegmentBase, ManifestError> {
    let timescale = node
        .attr("timescale")
        .map(|v| parse_u64(v, "SegmentBase@timescale"))
        .transpose()?
        .unwrap_or(1);
    let presentation_time_offset = node
        .attr("presentationTimeOffset")
        .map(|v| parse_u64(v, "SegmentBase@presentationTimeOffset"))
        .transpose()?
        .unwrap_or(0);
    let init = node.child("Initialization");
    Ok(DashSegmentBase {
        timescale: timescale.max(1),
        presentation_time_offset,
        index_range: node.attr("indexRange").map(String::from),
        index_range_exact: node.attr("indexRangeExact") == Some("true"),
        initialization_range: init.and_then(|i| i.attr("range")).map(String::from),
        initialization_source_url: init.and_then(|i| i.attr("sourceURL")).map(String::from),
    })
}

fn parse_segment_list(node: &XmlNode) -> Result<DashSegmentList, ManifestError> {
    let timescale = node
        .attr("timescale")
        .map(|v| parse_u64(v, "SegmentList@timescale"))
        .transpose()?
        .unwrap_or(1);
    let duration = node
        .attr("duration")
        .map(|v| parse_u64(v, "SegmentList@duration"))
        .transpose()?;
    let start_number = node
        .attr("startNumber")
        .map(|v| parse_u64(v, "SegmentList@startNumber"))
        .transpose()?
        .unwrap_or(1);
    let presentation_time_offset = node
        .attr("presentationTimeOffset")
        .map(|v| parse_u64(v, "SegmentList@presentationTimeOffset"))
        .transpose()?
        .unwrap_or(0);
    let init = node.child("Initialization");

    let segment_urls = node
        .children_named("SegmentURL")
        .map(|su| DashSegmentUrl {
            media: su.attr("media").map(String::from),
            media_range: su.attr("mediaRange").map(String::from),
            index: su.attr("index").map(String::from),
            index_range: su.attr("indexRange").map(String::from),
        })
        .collect();

    Ok(DashSegmentList {
        timescale: timescale.max(1),
        duration,
        start_number,
        presentation_time_offset,
        initialization_source_url: init.and_then(|i| i.attr("sourceURL")).map(String::from),
        initialization_range: init.and_then(|i| i.attr("range")).map(String::from),
        segment_urls,
    })
}

fn merge_segment_template(
    parent: Option<&DashSegmentTemplate>,
    child: Option<&DashSegmentTemplate>,
) -> Option<DashSegmentTemplate> {
    match (parent, child) {
        (None, None) => None,
        (Some(p), None) => Some(p.clone()),
        (None, Some(c)) => Some(c.clone()),
        (Some(p), Some(c)) => Some(DashSegmentTemplate {
            timescale: if c.timescale != 1 { c.timescale } else { p.timescale },
            duration: c.duration.or(p.duration),
            start_number: c.start_number,
            presentation_time_offset: if c.presentation_time_offset != 0 {
                c.presentation_time_offset
            } else {
                p.presentation_time_offset
            },
            media: c.media.clone().or_else(|| p.media.clone()),
            initialization: c.initialization.clone().or_else(|| p.initialization.clone()),
            timeline: if c.timeline.is_empty() {
                p.timeline.clone()
            } else {
                c.timeline.clone()
            },
        }),
    }
}

/// Expands a DASH `SegmentTemplate` URL pattern supporting:
/// `$RepresentationID$`, `$Number$`, `$Number%0Nd$`, `$Time$`, `$Time%0Nd$`,
/// `$Bandwidth$`, `$SubNumber$`, and `$$`.
pub fn expand_dash_url_template(
    template: &str,
    rep_id: &str,
    bandwidth: u64,
    number: u64,
    time: u64,
) -> Result<String, ManifestError> {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;

    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        let Some(end) = after.find('$') else {
            return Err(ManifestError::TemplateError(format!(
                "unterminated '$' token in '{template}'"
            )));
        };
        let token = &after[..end];
        rest = &after[end + 1..];

        if token.is_empty() {
            out.push('$');
            continue;
        }

        let (ident, format_width) = parse_template_token(token)?;
        match ident {
            "RepresentationID" => out.push_str(rep_id),
            "Bandwidth" => format_u64_into(&mut out, bandwidth, format_width),
            "Number" => format_u64_into(&mut out, number, format_width),
            "Time" => format_u64_into(&mut out, time, format_width),
            "SubNumber" => format_u64_into(&mut out, 0, format_width),
            other => {
                return Err(ManifestError::TemplateError(format!(
                    "unknown template identifier '${other}$'"
                )));
            }
        }
    }

    out.push_str(rest);
    Ok(out)
}

fn parse_template_token(token: &str) -> Result<(&str, Option<usize>), ManifestError> {
    let Some((ident, fmt_spec)) = token.split_once('%') else {
        return Ok((token, None));
    };
    let digits = fmt_spec
        .strip_prefix('0')
        .unwrap_or(fmt_spec)
        .strip_suffix('d')
        .or_else(|| fmt_spec.strip_suffix('u'))
        .ok_or_else(|| {
            ManifestError::TemplateError(format!("unsupported format specifier '%{fmt_spec}'"))
        })?;
    let width = if digits.is_empty() {
        1
    } else {
        digits.parse::<usize>().map_err(|_| {
            ManifestError::TemplateError(format!("invalid format width in '%{fmt_spec}'"))
        })?
    };
    Ok((ident, Some(width)))
}

fn format_u64_into(out: &mut String, val: u64, width: Option<usize>) {
    use std::fmt::Write as _;
    match width {
        Some(w) => {
            let _ = write!(out, "{val:0w$}");
        }
        None => {
            let _ = write!(out, "{val}");
        }
    }
}

fn expand_segment_template(
    tpl: &DashSegmentTemplate,
    rep: &DashRepresentation,
    base_url: Option<&str>,
    period_duration_secs: f64,
) -> Result<Vec<DashResolvedSegment>, ManifestError> {
    let media_tpl = tpl
        .media
        .as_deref()
        .ok_or_else(|| ManifestError::MissingMpdField("SegmentTemplate@media".into()))?;
    let init_url = match tpl.initialization.as_deref() {
        Some(init_tpl) => {
            let expanded =
                expand_dash_url_template(init_tpl, &rep.id, rep.bandwidth, tpl.start_number, 0)?;
            Some(resolve_uri(base_url, &expanded))
        }
        None => None,
    };

    let ts = tpl.timescale as f64;
    let mut segments = Vec::new();

    if !tpl.timeline.is_empty() {
        let mut current_time: u64 = 0;
        let mut seg_num: u64 = tpl.start_number;
        let period_end_ticks = if period_duration_secs > 0.0 {
            (period_duration_secs * ts).round() as u64
        } else {
            0
        };

        for (entry_idx, entry) in tpl.timeline.iter().enumerate() {
            if let Some(t) = entry.start_time {
                current_time = t;
            }
            if entry.duration == 0 {
                continue;
            }
            let count: u64 = if entry.repeat < 0 {
                let target_end = tpl
                    .timeline
                    .get(entry_idx + 1)
                    .and_then(|next| next.start_time)
                    .unwrap_or(period_end_ticks);
                if target_end > current_time {
                    (target_end - current_time).div_ceil(entry.duration)
                } else {
                    1
                }
            } else {
                (entry.repeat as u64).saturating_add(1)
            };

            // Cap unbounded repeats defensively.
            let capped = count.min(100_000);
            for _ in 0..capped {
                let expanded = expand_dash_url_template(
                    media_tpl,
                    &rep.id,
                    rep.bandwidth,
                    seg_num,
                    current_time,
                )?;
                let rel_time = current_time.saturating_sub(tpl.presentation_time_offset);
                segments.push(DashResolvedSegment {
                    number: seg_num,
                    start_time_secs: rel_time as f64 / ts,
                    duration_secs: entry.duration as f64 / ts,
                    media_url: resolve_uri(base_url, &expanded),
                    init_url: init_url.clone(),
                    media_range: None,
                });
                current_time = current_time.saturating_add(entry.duration);
                seg_num = seg_num.saturating_add(1);
            }
        }
    } else if let Some(dur) = tpl.duration
        && dur > 0
        && period_duration_secs > 0.0
    {
            let seg_dur_secs = dur as f64 / ts;
            let count = (period_duration_secs / seg_dur_secs).ceil() as u64;
            let capped = count.min(100_000);
            for i in 0..capped {
                let num = tpl.start_number.saturating_add(i);
                let time_ticks = i.saturating_mul(dur);
                let expanded = expand_dash_url_template(
                    media_tpl,
                    &rep.id,
                    rep.bandwidth,
                    num,
                    time_ticks,
                )?;
                segments.push(DashResolvedSegment {
                    number: num,
                    start_time_secs: i as f64 * seg_dur_secs,
                    duration_secs: seg_dur_secs,
                    media_url: resolve_uri(base_url, &expanded),
                    init_url: init_url.clone(),
                    media_range: None,
                });
            }
    }

    Ok(segments)
}

fn expand_segment_list(
    list: &DashSegmentList,
    base_url: Option<&str>,
) -> Result<Vec<DashResolvedSegment>, ManifestError> {
    let init_url = list
        .initialization_source_url
        .as_deref()
        .map(|u| resolve_uri(base_url, u));
    let seg_dur = list
        .duration
        .map(|d| d as f64 / list.timescale as f64)
        .unwrap_or(0.0);

    let mut out = Vec::with_capacity(list.segment_urls.len());
    for (idx, su) in list.segment_urls.iter().enumerate() {
        let num = list.start_number.saturating_add(idx as u64);
        let media_url = match su.media.as_deref() {
            Some(m) => resolve_uri(base_url, m),
            None => base_url.unwrap_or_default().to_string(),
        };
        out.push(DashResolvedSegment {
            number: num,
            start_time_secs: idx as f64 * seg_dur,
            duration_secs: seg_dur,
            media_url,
            init_url: init_url.clone(),
            media_range: su.media_range.clone(),
        });
    }
    Ok(out)
}

// ============================================================================
// Part 3: Hybrid Adaptive Bitrate (ABR) Selector (EWMA + BOLA + Hysteresis)
// ============================================================================

/// Representation metadata consumed by the ABR selector (format-agnostic for HLS & DASH).
#[derive(Debug, Clone, PartialEq)]
pub struct AbrRepresentation {
    pub id: String,
    /// Average or nominal bitrate in bits per second.
    pub bandwidth_bps: u64,
    /// Peak bitrate in bits per second.
    pub peak_bandwidth_bps: u64,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    pub codecs: Vec<String>,
}

/// Dual-half-life Exponentially Weighted Moving Average (EWMA) throughput estimator.
///
/// Tracks both a fast-reacting and a slow-smoothing EWMA (weighted by download
/// duration in seconds) with zero-bias correction, and reports `min(fast, slow)`
/// so bandwidth drops are detected rapidly while transient spikes do not cause
/// premature upswitches.
#[derive(Debug, Clone)]
pub struct EwmaThroughputEstimator {
    fast_half_life: f64,
    slow_half_life: f64,
    fast_estimate: f64,
    slow_estimate: f64,
    total_weight: f64,
    min_bytes_sample: u64,
    min_duration_secs: f64,
    default_estimate_bps: f64,
    sample_count: u64,
}

impl EwmaThroughputEstimator {
    /// Creates a new dual-EWMA estimator with standard streaming defaults
    /// (`fast_half_life = 2.0s`, `slow_half_life = 5.0s`).
    #[must_use]
    pub fn new(default_estimate_bps: f64) -> Self {
        Self {
            fast_half_life: 2.0,
            slow_half_life: 5.0,
            fast_estimate: 0.0,
            slow_estimate: 0.0,
            total_weight: 0.0,
            min_bytes_sample: 16 * 1024,
            min_duration_secs: 0.005,
            default_estimate_bps: default_estimate_bps.max(100_000.0),
            sample_count: 0,
        }
    }

    /// Creates an estimator with custom fast and slow half-lives (in seconds).
    #[must_use]
    pub fn with_half_lives(
        fast_half_life: f64,
        slow_half_life: f64,
        default_estimate_bps: f64,
    ) -> Self {
        let mut est = Self::new(default_estimate_bps);
        est.fast_half_life = fast_half_life.max(0.1);
        est.slow_half_life = slow_half_life.max(est.fast_half_life);
        est
    }

    /// Records a completed segment download sample.
    pub fn record_sample(&mut self, bytes: u64, duration_secs: f64) {
        if bytes < self.min_bytes_sample || duration_secs < self.min_duration_secs {
            return;
        }
        let bits_per_sec = (bytes as f64 * 8.0) / duration_secs;
        let weight = duration_secs.clamp(0.05, 10.0);

        let fast_alpha = (-weight * std::f64::consts::LN_2 / self.fast_half_life).exp();
        let slow_alpha = (-weight * std::f64::consts::LN_2 / self.slow_half_life).exp();

        self.fast_estimate = fast_alpha * self.fast_estimate + (1.0 - fast_alpha) * bits_per_sec;
        self.slow_estimate = slow_alpha * self.slow_estimate + (1.0 - slow_alpha) * bits_per_sec;
        self.total_weight += weight;
        self.sample_count += 1;
    }

    /// Returns the bias-corrected fast EWMA estimate in bps.
    #[must_use]
    pub fn fast_bps(&self) -> f64 {
        if self.sample_count == 0 {
            return self.default_estimate_bps;
        }
        let zero_factor = 1.0 - (-self.total_weight * std::f64::consts::LN_2 / self.fast_half_life).exp();
        if zero_factor <= f64::EPSILON {
            self.default_estimate_bps
        } else {
            self.fast_estimate / zero_factor
        }
    }

    /// Returns the bias-corrected slow EWMA estimate in bps.
    #[must_use]
    pub fn slow_bps(&self) -> f64 {
        if self.sample_count == 0 {
            return self.default_estimate_bps;
        }
        let zero_factor = 1.0 - (-self.total_weight * std::f64::consts::LN_2 / self.slow_half_life).exp();
        if zero_factor <= f64::EPSILON {
            self.default_estimate_bps
        } else {
            self.slow_estimate / zero_factor
        }
    }

    /// Returns the conservative throughput estimate `min(fast, slow)` in bps.
    #[must_use]
    pub fn estimate_bps(&self) -> f64 {
        if self.sample_count == 0 {
            return self.default_estimate_bps;
        }
        self.fast_bps().min(self.slow_bps())
    }

    /// Number of accepted download samples.
    #[must_use]
    pub fn sample_count(&self) -> u64 {
        self.sample_count
    }

    /// Resets accumulated state (e.g., after a network interface change).
    pub fn reset(&mut self) {
        self.fast_estimate = 0.0;
        self.slow_estimate = 0.0;
        self.total_weight = 0.0;
        self.sample_count = 0;
    }
}

/// Configuration for the Hybrid EWMA + BOLA ABR selector.
#[derive(Debug, Clone)]
pub struct AbrConfig {
    /// Minimum buffer level (seconds) before BOLA starts preferring higher rungs.
    pub min_buffer_secs: f64,
    /// Target maximum buffer level (seconds) for BOLA Lyapunov scaling.
    pub max_buffer_secs: f64,
    /// Panic threshold (seconds): below this, immediately drop to lowest rung.
    pub panic_buffer_secs: f64,
    /// Safety factor applied to EWMA throughput estimate (e.g., `0.85`).
    pub bandwidth_safety_factor: f64,
    /// Minimum dwell time (seconds) before allowing an upswitch.
    pub min_upswitch_interval_secs: f64,
    /// Consecutive decisions favoring an upswitch before committing (hysteresis).
    pub upswitch_hysteresis_count: u32,
    /// Cooldown duration (seconds) after a rebuffer panic before upswitching.
    pub panic_cooldown_secs: f64,
    /// Optional maximum viewport width cap (0 = uncapped).
    pub max_viewport_width: u32,
    /// Optional maximum viewport height cap (0 = uncapped).
    pub max_viewport_height: u32,
    /// Default startup bandwidth estimate in bps.
    pub initial_bandwidth_bps: f64,
}

impl Default for AbrConfig {
    fn default() -> Self {
        Self {
            min_buffer_secs: 4.0,
            max_buffer_secs: 20.0,
            panic_buffer_secs: 1.5,
            bandwidth_safety_factor: 0.85,
            min_upswitch_interval_secs: 4.0,
            upswitch_hysteresis_count: 2,
            panic_cooldown_secs: 8.0,
            max_viewport_width: 0,
            max_viewport_height: 0,
            initial_bandwidth_bps: 1_500_000.0,
        }
    }
}

/// Reason explaining why the ABR selector chose a particular representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbrReason {
    /// Initial selection before sufficient samples exist.
    Startup,
    /// Buffer dropped below panic threshold or a rebuffer stall occurred.
    RebufferPanic,
    /// Selected by BOLA Lyapunov buffer-occupancy utility maximization.
    BolaUtility,
    /// Capped by conservative EWMA throughput ceiling.
    ThroughputCap,
    /// Held at current rung due to upswitch hysteresis or dwell timer.
    HysteresisHold,
    /// Held at current rung during post-panic cooldown.
    PanicCooldownHold,
    /// Single representation available.
    SingleRepresentation,
}

/// Output of an ABR selection step.
#[derive(Debug, Clone, PartialEq)]
pub struct AbrDecision {
    /// Index into the sorted representation ladder (0 = lowest bitrate).
    pub rung_index: usize,
    /// Representation ID.
    pub representation_id: String,
    /// Selected bitrate in bps.
    pub bandwidth_bps: u64,
    /// Conservative EWMA throughput estimate at decision time.
    pub estimated_throughput_bps: f64,
    /// Buffer occupancy in seconds at decision time.
    pub buffer_level_secs: f64,
    /// Primary reason for this decision.
    pub reason: AbrReason,
}

/// Runtime telemetry for the ABR controller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AbrStats {
    pub total_decisions: u64,
    pub upswitches: u64,
    pub downswitches: u64,
    pub panic_downgrades: u64,
    pub hysteresis_holds: u64,
    pub rebuffer_events: u64,
}

/// Hybrid EWMA + BOLA Adaptive Bitrate Controller with panic downgrade & hysteresis.
#[derive(Debug, Clone)]
pub struct AbrController {
    config: AbrConfig,
    /// Representations sorted ascending by `bandwidth_bps`.
    ladder: Vec<AbrRepresentation>,
    /// Precomputed BOLA utilities `v_m = ln(S_m / S_min)`.
    utilities: Vec<f64>,
    /// BOLA Lyapunov control parameter `V`.
    bola_v: f64,
    /// BOLA `gamma * p` offset parameter.
    bola_gp: f64,
    estimator: EwmaThroughputEstimator,
    current_rung: usize,
    last_switch_time: f64,
    panic_until_time: f64,
    pending_upswitch_target: Option<usize>,
    pending_upswitch_streak: u32,
    stats: AbrStats,
}

impl AbrController {
    /// Builds a new ABR controller for the provided representations and config.
    #[must_use]
    pub fn new(mut representations: Vec<AbrRepresentation>, config: AbrConfig) -> Self {
        representations.sort_by_key(|r| r.bandwidth_bps);
        let estimator = EwmaThroughputEstimator::new(config.initial_bandwidth_bps);

        let mut controller = Self {
            config,
            ladder: representations,
            utilities: Vec::new(),
            bola_v: 1.0,
            bola_gp: 1.0,
            estimator,
            current_rung: 0,
            last_switch_time: -1000.0,
            panic_until_time: -1000.0,
            pending_upswitch_target: None,
            pending_upswitch_streak: 0,
            stats: AbrStats::default(),
        };
        controller.recompute_bola_params();
        controller
    }

    fn recompute_bola_params(&mut self) {
        self.utilities.clear();
        if self.ladder.is_empty() {
            return;
        }
        let s_min = self.ladder[0].bandwidth_bps.max(1) as f64;
        for rep in &self.ladder {
            let s_m = rep.bandwidth_bps.max(1) as f64;
            self.utilities.push((s_m / s_min).ln());
        }

        // Standard BOLA parameter derivation (Spiteri et al., INFOCOM 2016):
        // Given target buffer range [B_min, B_max], choose gp and V such that
        // at Q = B_min the lowest rung is chosen, and at Q = B_max the highest
        // rung is preferred.
        let n = self.ladder.len();
        if n <= 1 {
            self.bola_v = 1.0;
            self.bola_gp = 1.0;
            return;
        }

        let v_max = *self.utilities.last().unwrap_or(&1.0);
        let s_0 = self.ladder[0].bandwidth_bps.max(1) as f64;
        let s_1 = self.ladder[1].bandwidth_bps.max(1) as f64;
        let v_1 = self.utilities[1];

        let alpha = (s_0 * v_1) / (s_1 - s_0).max(1.0);
        let b_min = self.config.min_buffer_secs.max(0.5);
        let b_max = self.config.max_buffer_secs.max(b_min + 2.0);

        let gp = (v_max * b_min - alpha * b_max) / (b_max - b_min);
        let gp_clamped = gp.max(0.5);
        let v = (b_max - b_min) / (v_max + gp_clamped).max(0.001);

        self.bola_gp = gp_clamped;
        self.bola_v = v.max(0.1);
    }

    /// Returns the sorted representation ladder.
    #[must_use]
    pub fn ladder(&self) -> &[AbrRepresentation] {
        &self.ladder
    }

    /// Returns the current throughput estimator.
    #[must_use]
    pub fn estimator(&self) -> &EwmaThroughputEstimator {
        &self.estimator
    }

    /// Returns accumulated ABR telemetry statistics.
    #[must_use]
    pub fn stats(&self) -> &AbrStats {
        &self.stats
    }

    /// Records a completed segment download to update the EWMA throughput model.
    pub fn report_download(&mut self, bytes: u64, duration_secs: f64) {
        self.estimator.record_sample(bytes, duration_secs);
    }

    /// Signals a playback rebuffer/stall event, triggering immediate panic
    /// downgrade and engaging the cooldown window.
    pub fn report_rebuffer(&mut self, now_secs: f64) {
        self.stats.rebuffer_events += 1;
        if self.current_rung > 0 {
            self.stats.downswitches += 1;
            self.stats.panic_downgrades += 1;
        }
        self.current_rung = 0;
        self.last_switch_time = now_secs;
        self.panic_until_time = now_secs + self.config.panic_cooldown_secs;
        self.pending_upswitch_target = None;
        self.pending_upswitch_streak = 0;
    }

    /// Selects the optimal representation index for the next segment given the
    /// current buffer occupancy (seconds) and monotonic playback/wall clock `now_secs`.
    pub fn select(&mut self, buffer_level_secs: f64, now_secs: f64) -> Option<AbrDecision> {
        if self.ladder.is_empty() {
            return None;
        }
        self.stats.total_decisions += 1;

        let est_bps = self.estimator.estimate_bps();
        if self.ladder.len() == 1 {
            return Some(self.build_decision(0, est_bps, buffer_level_secs, AbrReason::SingleRepresentation));
        }

        // 1. Rebuffer panic check.
        if buffer_level_secs < self.config.panic_buffer_secs {
            if self.current_rung > 0 {
                self.stats.downswitches += 1;
                self.stats.panic_downgrades += 1;
                self.current_rung = 0;
                self.last_switch_time = now_secs;
            }
            self.panic_until_time = now_secs + self.config.panic_cooldown_secs;
            self.pending_upswitch_target = None;
            self.pending_upswitch_streak = 0;
            return Some(self.build_decision(0, est_bps, buffer_level_secs, AbrReason::RebufferPanic));
        }

        // 2. Viewport cap: determine highest eligible rung.
        let max_eligible = self.max_viewport_rung();

        // 3. Conservative EWMA throughput ceiling.
        let safe_bps = est_bps * self.config.bandwidth_safety_factor;
        let throughput_rung = self.highest_rung_under_bps(safe_bps, max_eligible);

        // 4. BOLA Lyapunov objective: argmax_m (V * (v_m + gp) - Q) / S_m.
        let bola_rung = self.bola_select_rung(buffer_level_secs, max_eligible);

        // 5. Combine: during startup (first 2 samples) rely on throughput;
        //    otherwise take min(bola_rung, throughput_rung) so we neither
        //    over-commit beyond measured bandwidth nor drain the buffer.
        let (raw_target, base_reason) = if self.estimator.sample_count() < 2 {
            (throughput_rung, AbrReason::Startup)
        } else if bola_rung <= throughput_rung {
            (bola_rung, AbrReason::BolaUtility)
        } else {
            (throughput_rung, AbrReason::ThroughputCap)
        };

        // 6. Apply asymmetric switching rules:
        //    - Downswitches happen immediately (fast reaction to congestion).
        //    - Upswitches require post-panic cooldown expiry, dwell time, and
        //      hysteresis confirmation streak.
        let (chosen, final_reason) = if raw_target < self.current_rung {
            self.pending_upswitch_target = None;
            self.pending_upswitch_streak = 0;
            self.stats.downswitches += 1;
            self.current_rung = raw_target;
            self.last_switch_time = now_secs;
            (raw_target, base_reason)
        } else if raw_target > self.current_rung {
            if now_secs < self.panic_until_time {
                self.stats.hysteresis_holds += 1;
                (self.current_rung, AbrReason::PanicCooldownHold)
            } else if now_secs - self.last_switch_time < self.config.min_upswitch_interval_secs {
                self.stats.hysteresis_holds += 1;
                (self.current_rung, AbrReason::HysteresisHold)
            } else {
                // Step up conservatively when hysteresis streak is satisfied.
                if self.pending_upswitch_target.is_some() {
                    self.pending_upswitch_streak += 1;
                } else {
                    self.pending_upswitch_streak = 1;
                }
                self.pending_upswitch_target = Some(raw_target);

                if self.pending_upswitch_streak >= self.config.upswitch_hysteresis_count {
                    // BOLA-O oscillation avoidance: limit single-step jump unless buffer is very high.
                    let step_target = if buffer_level_secs >= self.config.max_buffer_secs * 0.85 {
                        raw_target
                    } else {
                        (self.current_rung + 1).min(raw_target)
                    };
                    self.stats.upswitches += 1;
                    self.current_rung = step_target;
                    self.last_switch_time = now_secs;
                    self.pending_upswitch_target = None;
                    self.pending_upswitch_streak = 0;
                    (step_target, base_reason)
                } else {
                    self.stats.hysteresis_holds += 1;
                    (self.current_rung, AbrReason::HysteresisHold)
                }
            }
        } else {
            self.pending_upswitch_target = None;
            self.pending_upswitch_streak = 0;
            (self.current_rung, base_reason)
        };

        Some(self.build_decision(chosen, est_bps, buffer_level_secs, final_reason))
    }

    fn max_viewport_rung(&self) -> usize {
        let max_w = self.config.max_viewport_width;
        let max_h = self.config.max_viewport_height;
        if max_w == 0 && max_h == 0 {
            return self.ladder.len() - 1;
        }
        let mut best = 0;
        for (i, rep) in self.ladder.iter().enumerate() {
            let w_ok = max_w == 0 || rep.width == 0 || rep.width <= max_w;
            let h_ok = max_h == 0 || rep.height == 0 || rep.height <= max_h;
            if w_ok && h_ok {
                best = i;
            }
        }
        best
    }

    fn highest_rung_under_bps(&self, budget_bps: f64, max_rung: usize) -> usize {
        let mut best = 0;
        for (i, rung) in self.ladder.iter().enumerate().take(max_rung + 1) {
            if (rung.bandwidth_bps as f64) <= budget_bps {
                best = i;
            }
        }
        best
    }

    fn bola_select_rung(&self, buffer_level_secs: f64, max_rung: usize) -> usize {
        let mut best_rung = 0;
        let mut best_score = f64::NEG_INFINITY;
        for m in 0..=max_rung {
            let s_m = self.ladder[m].bandwidth_bps.max(1) as f64;
            let v_m = self.utilities[m];
            let score = (self.bola_v * (v_m + self.bola_gp) - buffer_level_secs) / s_m;
            if score > best_score {
                best_score = score;
                best_rung = m;
            }
        }
        best_rung
    }

    fn build_decision(
        &self,
        rung: usize,
        est_bps: f64,
        buffer_level_secs: f64,
        reason: AbrReason,
    ) -> AbrDecision {
        let rep = &self.ladder[rung];
        AbrDecision {
            rung_index: rung,
            representation_id: rep.id.clone(),
            bandwidth_bps: rep.bandwidth_bps,
            estimated_throughput_bps: est_bps,
            buffer_level_secs,
            reason,
        }
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hls_master_playlist_parsing() {
        let m3u8 = r#"#EXTM3U
#EXT-X-VERSION:7
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-START:TIME-OFFSET=1.5,PRECISE=YES
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aac",NAME="English",LANGUAGE="en",DEFAULT=YES,AUTOSELECT=YES,CHANNELS="2",URI="audio/en.m3u8"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID="subs",NAME="English",LANGUAGE="en",DEFAULT=YES,URI="subs/en.m3u8"
#EXT-X-STREAM-INF:BANDWIDTH=800000,AVERAGE-BANDWIDTH=750000,RESOLUTION=640x360,FRAME-RATE=30.000,CODECS="avc1.4d401e,mp4a.40.2",AUDIO="aac",SUBTITLES="subs"
video/360p.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,FRAME-RATE=60.0,CODECS="avc1.640020,mp4a.40.2",AUDIO="aac",SUBTITLES="subs"
video/720p.m3u8
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=250000,RESOLUTION=1280x720,CODECS="avc1.640020",URI="video/720p_iframe.m3u8"
"#;
        let parsed = parse_hls_playlist(m3u8, Some("https://cdn.example.com/live/master.m3u8"))
            .expect("master parse");
        let HlsPlaylist::Master(master) = parsed else {
            panic!("expected master playlist");
        };
        assert_eq!(master.version, 7);
        assert!(master.independent_segments);
        assert_eq!(master.variants.len(), 2);
        assert_eq!(
            master.variants[0].uri,
            "https://cdn.example.com/live/video/360p.m3u8"
        );
        assert_eq!(
            master.variants[1].resolution,
            Some(Resolution {
                width: 1280,
                height: 720
            })
        );
        assert_eq!(master.audio_renditions_for(&master.variants[0]).len(), 1);
        assert_eq!(master.subtitle_renditions_for(&master.variants[0]).len(), 1);
        assert_eq!(master.i_frame_streams.len(), 1);
    }

    #[test]
    fn hls_media_playlist_and_llhls_parts() {
        let m3u8 = r#"#EXTM3U
#EXT-X-VERSION:9
#EXT-X-TARGETDURATION:4
#EXT-X-MEDIA-SEQUENCE:100
#EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.0,CAN-SKIP-UNTIL=12.0
#EXT-X-PART-INF:PART-TARGET=0.333
#EXT-X-MAP:URI="init.mp4",BYTERANGE="720@0"
#EXT-X-KEY:METHOD=AES-128,URI="https://keys.example.com/k1",IV=0x000102030405060708090a0b0c0d0e0f
#EXT-X-PART:DURATION=0.333,URI="seg100.0.m4s",INDEPENDENT=YES
#EXT-X-PART:DURATION=0.333,URI="seg100.1.m4s"
#EXTINF:4.000,Segment 100
#EXT-X-BYTERANGE:1000@720
seg100.m4s
#EXTINF:4.000,
#EXT-X-BYTERANGE:1200
seg100.m4s
#EXT-X-PART:DURATION=0.333,URI="seg102.0.m4s",INDEPENDENT=YES
#EXT-X-PRELOAD-HINT:TYPE=PART,URI="seg102.1.m4s"
"#;
        let parsed = parse_hls_playlist(m3u8, Some("https://cdn.example.com/stream/prog.m3u8"))
            .expect("media parse");
        let HlsPlaylist::Media(media) = parsed else {
            panic!("expected media playlist");
        };
        assert!(media.is_live());
        assert_eq!(media.segments.len(), 2);
        assert_eq!(media.segments[0].media_sequence, 100);
        assert_eq!(media.segments[0].parts.len(), 2);
        assert_eq!(
            media.segments[1].byte_range,
            Some(ByteRange {
                length: 1200,
                offset: Some(1720)
            })
        );
        assert_eq!(media.trailing_parts.len(), 1);
        assert_eq!(media.preload_hints.len(), 1);
        assert_eq!(media.segment_at_time(5.0), Some((1, 1.0)));
    }

    #[test]
    fn dash_mpd_segment_timeline_and_template_expansion() {
        let mpd_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT12S" minBufferTime="PT2S">
  <BaseURL>https://media.example.com/dash/</BaseURL>
  <Period id="p0" start="PT0S">
    <AdaptationSet mimeType="video/mp4" codecs="avc1.640028" segmentAlignment="true">
      <SegmentTemplate timescale="1000" initialization="init_$RepresentationID$.mp4" media="chunk_$RepresentationID$_$Number%04d$_$Time$.m4s" startNumber="1">
        <SegmentTimeline>
          <S t="0" d="4000" r="2"/>
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="v720" bandwidth="2500000" width="1280" height="720" frameRate="30000/1001"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let mpd = parse_dash_mpd(mpd_xml).expect("mpd parse");
        assert_eq!(mpd.mpd_type, DashMpdType::Static);
        assert!((mpd.media_presentation_duration.unwrap() - 12.0).abs() < 1e-6);
        let segs = mpd.resolve_segments(None, 0, 0, 0).expect("resolve");
        assert_eq!(segs.len(), 3);
        assert_eq!(
            segs[0].media_url,
            "https://media.example.com/dash/chunk_v720_0001_0.m4s"
        );
        assert_eq!(
            segs[2].media_url,
            "https://media.example.com/dash/chunk_v720_0003_8000.m4s"
        );
        assert_eq!(
            segs[0].init_url.as_deref(),
            Some("https://media.example.com/dash/init_v720.mp4")
        );
    }

    #[test]
    fn abr_ewma_bola_panic_and_hysteresis() {
        let ladder = vec![
            AbrRepresentation {
                id: "360p".into(),
                bandwidth_bps: 600_000,
                peak_bandwidth_bps: 700_000,
                width: 640,
                height: 360,
                frame_rate: 30.0,
                codecs: vec!["avc1.4d401e".into()],
            },
            AbrRepresentation {
                id: "720p".into(),
                bandwidth_bps: 2_000_000,
                peak_bandwidth_bps: 2_400_000,
                width: 1280,
                height: 720,
                frame_rate: 30.0,
                codecs: vec!["avc1.64001f".into()],
            },
            AbrRepresentation {
                id: "1080p".into(),
                bandwidth_bps: 5_000_000,
                peak_bandwidth_bps: 6_000_000,
                width: 1920,
                height: 1080,
                frame_rate: 60.0,
                codecs: vec!["avc1.640028".into()],
            },
        ];
        let mut abr = AbrController::new(ladder, AbrConfig::default());
        // Feed high throughput (~12 Mbps)
        for _ in 0..4 {
            abr.report_download(1_500_000, 1.0);
        }
        // First decision with healthy buffer triggers hysteresis hold on upswitch
        let d1 = abr.select(15.0, 10.0).unwrap();
        assert_eq!(d1.reason, AbrReason::HysteresisHold);
        // Second consecutive decision commits upswitch
        let d2 = abr.select(16.0, 11.0).unwrap();
        assert!(d2.rung_index >= 1);
        // Panic buffer drops immediately to rung 0
        let d3 = abr.select(0.8, 12.0).unwrap();
        assert_eq!(d3.rung_index, 0);
        assert_eq!(d3.reason, AbrReason::RebufferPanic);
    }
}
