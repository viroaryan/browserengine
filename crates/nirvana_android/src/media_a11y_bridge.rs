//! Phase 5/10 Media, Accessibility (TalkBack) & Print-to-PDF Bridge (`I-09`, `I-10`, `K-02`).
//!
//! Coordinates three sovereign Nirvana subsystems for the Android embedding layer:
//! - **`I-09` [`MediaPlaybackBridge`]**: Wires `nirvana_media` HLS M3U8 & DASH MPD parsing,
//!   hybrid EWMA+BOLA ABR quality switching, W3C MSE `MediaSource`/`SourceBuffer` segment
//!   appending & buffer-range tracking, WebVTT/SRT/TTML subtitle cue scheduling, Web Audio
//!   128-frame DSP graph ticking with PCM metering & TalkBack ducking, Android `MediaSession`
//!   metadata/position/action dispatch, and Picture-in-Picture (`PiP`) state machine.
//! - **`I-10` / `K-02` [`AccessibilityBridge`]**: Builds & diffs `nirvana_a11y::AxTree`
//!   from DOM + layout bounding boxes, exports Android TalkBack `AccessibilityNodeInfo` JSON
//!   snapshots, performs Tab / reading-order / granular focus traversal and Explore-by-Touch
//!   hit-testing, manages a priority ARIA live-region announcement queue, validates HTML5
//!   forms via `nirvana_a11y::forms`, and runs structural accessibility audits.
//! - **[`PrintPdfBridge`]**: Wires `nirvana_pdf` to export `nirvana_gfx::DisplayList`s or
//!   structured page content blocks into validated multi-page PDF 1.7 byte buffers with
//!   configurable paper sizes, margins, scaling, headers/footers, page ranges, and Android
//!   `PrintDocumentAdapter` job lifecycle tracking.
//! - **[`MediaA11yPdfBridge`]**: Unified coordinator embedded directly by `NirvanaEngine`
//!   with `new()`, `on_navigation_reset()`, `tick()`, cross-subsystem coordination (caption
//!   announcements & TalkBack audio ducking), and `snapshot_stats()`.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::{self, Write as _};

use nirvana_a11y::{
    AndroidAccessibilityNodeInfo, AndroidAction, AriaInvalid, AriaRole, AxNode, AxNodeId, AxRect,
    AxTree, AxTreeEvent, AxTreeOptions, FormValidationReport, LivePoliteness, diff_trees,
    validate_form,
};
use nirvana_core::color::Rgba;
use nirvana_core::geometry::Rect;
use nirvana_dom::{DomTree, NodeId as DomNodeId};
use nirvana_gfx::{DisplayCommand, DisplayList};
use nirvana_layout::dimensions::EdgeSizes;
use nirvana_media::hls_dash::{
    AbrConfig, AbrController, AbrDecision, AbrReason, AbrRepresentation, AbrStats, DashMpd,
    DashMpdType, DashResolvedSegment, HlsMasterPlaylist, HlsMediaPlaylist, HlsMediaRendition,
    HlsPlaylist, HlsVariantStream, ManifestError, parse_dash_mpd, parse_hls_playlist,
};
use nirvana_media::mse::{
    AppendMode, CodedFrame, ContainerFormat, EndOfStreamError, MediaSource, MediaSourceReadyState,
    MseError, TimeRanges, detect_mime_format, parse_fmp4, parse_webm,
};
use nirvana_media::subtitles::{
    CueEvent, SubtitleError, TextTrack, TextTrackKind, TextTrackMode, TextTrackList, VttCue,
    serialize_webvtt,
};
use nirvana_media::web_audio::{
    AudioBuffer, AudioContext, AudioContextState, AudioNodeKind, BiquadFilterType,
    DEFAULT_SAMPLE_RATE, MediaImage, MediaMetadata, MediaPlaybackState, MediaPositionState,
    MediaSession, MediaSessionAction, MediaSessionActionDetails, NodeId as AudioNodeId,
    OfflineAudioContext, OscillatorType, PictureInPictureController, PictureInPictureState,
    PictureInPictureWindow, RENDER_QUANTUM_FRAMES, WebAudioError,
};
use nirvana_pdf::{
    CSS_PX_TO_PDF_PT, HeaderFooterConfig, PageMargins, PageSize, PdfColor, PdfError, PdfExportOptions,
    PdfExportStats, PdfFont, PdfMetadata, PdfValidationReport, StreamEncoding,
    compute_display_list_height_px, export_display_list_to_document, validate_pdf_structure,
};

// ============================================================================
// Section 1: Shared Error, Configuration & Deterministic JSON Builder
// ============================================================================

/// Unified error type returned by [`MediaPlaybackBridge`], [`AccessibilityBridge`],
/// [`PrintPdfBridge`], and [`MediaA11yPdfBridge`].
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeError {
    /// HLS M3U8 or DASH MPD manifest parsing / resolution error.
    Manifest(ManifestError),
    /// W3C Media Source Extensions buffer/container error.
    Mse(MseError),
    /// WebVTT / SRT / TTML subtitle parsing error.
    Subtitle(SubtitleError),
    /// Web Audio DSP graph, MediaSession, or PiP error.
    WebAudio(WebAudioError),
    /// PDF 1.7 rendering or validation error.
    Pdf(PdfError),
    /// Requested media player handle does not exist.
    PlayerNotFound(MediaPlayerId),
    /// Requested MSE source buffer handle does not exist.
    SourceBufferNotFound(usize),
    /// Requested subtitle track index does not exist.
    TrackNotFound(usize),
    /// Requested accessibility node does not exist in the current tree.
    AxNodeNotFound(AxNodeId),
    /// Requested print job does not exist.
    PrintJobNotFound(PrintJobId),
    /// Invalid state transition or configuration parameter.
    InvalidState(String),
    /// Invalid caller-supplied argument.
    InvalidArgument(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(e) => write!(f, "manifest error: {e}"),
            Self::Mse(e) => write!(f, "MSE error: {e}"),
            Self::Subtitle(e) => write!(f, "subtitle error: {e}"),
            Self::WebAudio(e) => write!(f, "web audio error: {e}"),
            Self::Pdf(e) => write!(f, "PDF error: {e}"),
            Self::PlayerNotFound(id) => write!(f, "media player {} not found", id.0),
            Self::SourceBufferNotFound(idx) => write!(f, "source buffer {idx} not found"),
            Self::TrackNotFound(idx) => write!(f, "text track {idx} not found"),
            Self::AxNodeNotFound(id) => write!(f, "accessibility node {id} not found"),
            Self::PrintJobNotFound(id) => write!(f, "print job {} not found", id.0),
            Self::InvalidState(msg) => write!(f, "invalid bridge state: {msg}"),
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<ManifestError> for BridgeError {
    fn from(err: ManifestError) -> Self {
        Self::Manifest(err)
    }
}

impl From<MseError> for BridgeError {
    fn from(err: MseError) -> Self {
        Self::Mse(err)
    }
}

impl From<SubtitleError> for BridgeError {
    fn from(err: SubtitleError) -> Self {
        Self::Subtitle(err)
    }
}

impl From<WebAudioError> for BridgeError {
    fn from(err: WebAudioError) -> Self {
        Self::WebAudio(err)
    }
}

impl From<PdfError> for BridgeError {
    fn from(err: PdfError) -> Self {
        Self::Pdf(err)
    }
}

/// Zero-dependency RFC 8259 JSON builder for deterministic JNI / TalkBack / telemetry export.
#[derive(Debug, Clone, Default)]
pub struct JsonBuilder {
    buf: String,
    scope_counts: Vec<usize>,
}

impl JsonBuilder {
    /// Creates an empty JSON builder with preallocated capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: String::with_capacity(capacity),
            scope_counts: Vec::with_capacity(8),
        }
    }

    /// Consumes the builder and returns the finished JSON string.
    #[must_use]
    pub fn finish(self) -> String {
        self.buf
    }

    /// Begins a JSON object `{`.
    pub fn begin_object(&mut self) {
        self.prepare_value();
        self.buf.push('{');
        self.scope_counts.push(0);
    }

    /// Ends the current JSON object `}`.
    pub fn end_object(&mut self) {
        self.scope_counts.pop();
        self.buf.push('}');
    }

    /// Begins a JSON array `[`.
    pub fn begin_array(&mut self) {
        self.prepare_value();
        self.buf.push('[');
        self.scope_counts.push(0);
    }

    /// Ends the current JSON array `]`.
    pub fn end_array(&mut self) {
        self.scope_counts.pop();
        self.buf.push(']');
    }

    /// Writes an object field key followed by `:`.
    pub fn key(&mut self, name: &str) {
        if let Some(count) = self.scope_counts.last_mut() {
            if *count > 0 {
                self.buf.push(',');
            }
            *count += 1;
        }
        Self::write_escaped_str(&mut self.buf, name);
        self.buf.push(':');
    }

    /// Writes a string field `"key":"value"`.
    pub fn field_str(&mut self, key: &str, value: &str) {
        self.key(key);
        Self::write_escaped_str(&mut self.buf, value);
    }

    /// Writes an optional string field (`null` when `None`).
    pub fn field_opt_str(&mut self, key: &str, value: Option<&str>) {
        self.key(key);
        match value {
            Some(s) => Self::write_escaped_str(&mut self.buf, s),
            None => self.buf.push_str("null"),
        }
    }

    /// Writes a boolean field.
    pub fn field_bool(&mut self, key: &str, value: bool) {
        self.key(key);
        self.buf.push_str(if value { "true" } else { "false" });
    }

    /// Writes an unsigned 64-bit integer field.
    pub fn field_u64(&mut self, key: &str, value: u64) {
        self.key(key);
        let _ = write!(self.buf, "{value}");
    }

    /// Writes a `usize` integer field.
    pub fn field_usize(&mut self, key: &str, value: usize) {
        self.key(key);
        let _ = write!(self.buf, "{value}");
    }

    /// Writes an `i32` integer field.
    pub fn field_i32(&mut self, key: &str, value: i32) {
        self.key(key);
        let _ = write!(self.buf, "{value}");
    }

    /// Writes a finite `f64` field (emits `null` for NaN/infinity).
    pub fn field_f64(&mut self, key: &str, value: f64) {
        self.key(key);
        if value.is_finite() {
            let _ = write!(self.buf, "{value:.4}");
        } else {
            self.buf.push_str("null");
        }
    }

    /// Writes an optional `f64` field.
    pub fn field_opt_f64(&mut self, key: &str, value: Option<f64>) {
        self.key(key);
        match value {
            Some(v) if v.is_finite() => {
                let _ = write!(self.buf, "{v:.4}");
            }
            _ => self.buf.push_str("null"),
        }
    }

    /// Writes an optional `u64` field.
    pub fn field_opt_u64(&mut self, key: &str, value: Option<u64>) {
        self.key(key);
        match value {
            Some(v) => {
                let _ = write!(self.buf, "{v}");
            }
            None => self.buf.push_str("null"),
        }
    }

    /// Writes a raw pre-formatted JSON value for `key`.
    pub fn field_raw_json(&mut self, key: &str, raw_json: &str) {
        self.key(key);
        self.buf.push_str(raw_json);
    }

    /// Begins a nested object under `key`.
    pub fn begin_field_object(&mut self, key: &str) {
        self.key(key);
        self.buf.push('{');
        self.scope_counts.push(0);
    }

    /// Begins a nested array under `key`.
    pub fn begin_field_array(&mut self, key: &str) {
        self.key(key);
        self.buf.push('[');
        self.scope_counts.push(0);
    }

    /// Appends a string element to the current array.
    pub fn push_str(&mut self, value: &str) {
        self.prepare_value();
        Self::write_escaped_str(&mut self.buf, value);
    }

    /// Appends a raw JSON element to the current array.
    pub fn push_raw_json(&mut self, raw_json: &str) {
        self.prepare_value();
        self.buf.push_str(raw_json);
    }

    fn prepare_value(&mut self) {
        if let Some(count) = self.scope_counts.last_mut() {
            if *count > 0 {
                self.buf.push(',');
            }
            *count += 1;
        }
    }

    fn write_escaped_str(out: &mut String, s: &str) {
        out.push('"');
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0C}' => out.push_str("\\f"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
}

/// Configuration for [`MediaPlaybackBridge`].
#[derive(Debug, Clone)]
pub struct MediaBridgeConfig {
    /// Sample rate in Hz for the Web Audio DSP `AudioContext` (default `48000.0`).
    pub audio_sample_rate: f32,
    /// Default MSE per-SourceBuffer memory quota in bytes (default 32 MiB for Android mobile).
    pub default_mse_quota_bytes: usize,
    /// ABR controller tuning parameters.
    pub abr_config: AbrConfig,
    /// Maximum gap (seconds) that MSE gap-jump will bridge automatically.
    pub max_gap_jump_secs: f64,
    /// Minimum buffer ahead (seconds) before playback is considered stalled.
    pub stall_buffer_threshold_secs: f64,
    /// Maximum number of ABR switch history records retained per player.
    pub max_abr_history: usize,
    /// Maximum number of subtitle cue transition events retained per player.
    pub max_cue_history: usize,
    /// Audio ducking gain multiplier applied during TalkBack speech or transient focus loss.
    pub ducking_gain: f32,
}

impl Default for MediaBridgeConfig {
    fn default() -> Self {
        Self {
            audio_sample_rate: DEFAULT_SAMPLE_RATE,
            default_mse_quota_bytes: 32 * 1024 * 1024,
            abr_config: AbrConfig::default(),
            max_gap_jump_secs: 0.5,
            stall_buffer_threshold_secs: 0.15,
            max_abr_history: 64,
            max_cue_history: 128,
            ducking_gain: 0.25,
        }
    }
}

/// Configuration for [`AccessibilityBridge`].
#[derive(Debug, Clone)]
pub struct A11yBridgeConfig {
    /// Android package name populated into TalkBack `AccessibilityNodeInfo` exports.
    pub package_name: String,
    /// Whether nameless/stateless generic wrappers (`<div>`, `<span>`) are pruned from `AxTree`.
    pub prune_generic_wrappers: bool,
    /// Maximum number of pending live-region announcements kept in the queue.
    pub max_live_queue_len: usize,
    /// Maximum number of recent `AxTreeEvent` batches retained for diagnostics.
    pub max_event_history: usize,
    /// Minimum touch target dimension in CSS pixels (Android Material/WCAG 2.2 AA: 48px).
    pub min_touch_target_px: f32,
    /// Deduplication window (seconds) for identical polite live-region announcements.
    pub live_dedup_window_secs: f64,
}

impl Default for A11yBridgeConfig {
    fn default() -> Self {
        Self {
            package_name: "com.nirvana.browser".to_string(),
            prune_generic_wrappers: true,
            max_live_queue_len: 32,
            max_event_history: 64,
            min_touch_target_px: 48.0,
            live_dedup_window_secs: 1.5,
        }
    }
}

/// Configuration for [`PrintPdfBridge`].
#[derive(Debug, Clone)]
pub struct PrintBridgeConfig {
    /// Default paper preset when callers do not specify one.
    pub default_paper: PaperPreset,
    /// Default margins in PDF points.
    pub default_margins: MarginSpec,
    /// Maximum pages allowed per PDF export job.
    pub max_pages_limit: usize,
    /// Maximum output PDF size in bytes (safety guard for Android binder / memory).
    pub max_output_bytes: usize,
    /// Maximum number of completed print job records kept in history.
    pub max_job_history: usize,
    /// Whether exported PDFs are structurally validated via `validate_pdf_structure`.
    pub validate_output: bool,
}

impl Default for PrintBridgeConfig {
    fn default() -> Self {
        Self {
            default_paper: PaperPreset::A4,
            default_margins: MarginSpec::default(),
            max_pages_limit: 500,
            max_output_bytes: 64 * 1024 * 1024,
            max_job_history: 32,
            validate_output: true,
        }
    }
}

/// Combined configuration for [`MediaA11yPdfBridge`].
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub media: MediaBridgeConfig,
    pub a11y: A11yBridgeConfig,
    pub pdf: PrintBridgeConfig,
    /// When true, active subtitle cue changes are forwarded as polite TalkBack announcements
    /// while TalkBack is enabled.
    pub forward_captions_to_a11y: bool,
    /// When true, assertive TalkBack announcements temporarily duck Web Audio output.
    pub duck_audio_for_a11y: bool,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            media: MediaBridgeConfig::default(),
            a11y: A11yBridgeConfig::default(),
            pdf: PrintBridgeConfig::default(),
            forward_captions_to_a11y: true,
            duck_audio_for_a11y: true,
        }
    }
}

// ============================================================================
// Section 2: I-09 MediaPlaybackBridge (HLS/DASH, ABR, MSE, Subtitles, WebAudio, MediaSession/PiP)
// ============================================================================

/// Opaque handle identifying a media player instance managed by [`MediaPlaybackBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MediaPlayerId(pub u64);

/// High-level playback lifecycle state of a media player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaybackLifecycleState {
    /// Player created with no manifest or media source loaded yet.
    #[default]
    Idle,
    /// Manifest or initialization segment is loading.
    Loading,
    /// Ready to play (metadata & initial buffer available), currently paused.
    Ready,
    /// Actively advancing playback clock and audio DSP.
    Playing,
    /// Paused by user or MediaSession action.
    Paused,
    /// Playback stalled waiting for additional buffered media data.
    Buffering,
    /// Playback reached the end of stream.
    Ended,
    /// Unrecoverable playback error occurred.
    Error,
}

impl PlaybackLifecycleState {
    /// Stable lowercase string representation for JNI / JSON telemetry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Buffering => "buffering",
            Self::Ended => "ended",
            Self::Error => "error",
        }
    }

    /// Maps the lifecycle state to the corresponding W3C `MediaPlaybackState`.
    #[must_use]
    pub const fn to_media_session_state(self) -> MediaPlaybackState {
        match self {
            Self::Playing | Self::Buffering => MediaPlaybackState::Playing,
            Self::Ready | Self::Paused | Self::Ended => MediaPlaybackState::Paused,
            Self::Idle | Self::Loading | Self::Error => MediaPlaybackState::None,
        }
    }
}

/// Streaming protocol / manifest kind currently attached to a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaSourceKind {
    None,
    HlsMaster,
    HlsMedia,
    DashMpd,
    DirectMse,
}

impl MediaSourceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::HlsMaster => "hls_master",
            Self::HlsMedia => "hls_media",
            Self::DashMpd => "dash_mpd",
            Self::DirectMse => "direct_mse",
        }
    }
}

/// Active parsed manifest stored inside a [`MediaPlayerInstance`].
#[derive(Debug, Clone)]
pub enum ActiveManifest {
    HlsMaster {
        base_uri: Option<String>,
        playlist: HlsMasterPlaylist,
        selected_variant_uri: Option<String>,
        active_media_playlist: Option<HlsMediaPlaylist>,
    },
    HlsMedia {
        base_uri: Option<String>,
        playlist: HlsMediaPlaylist,
    },
    Dash {
        mpd: DashMpd,
        active_period_index: usize,
        active_adaptation_index: usize,
    },
}

/// Normalized variant / representation descriptor exposed to UI quality pickers.
#[derive(Debug, Clone, PartialEq)]
pub struct VariantInfo {
    pub id: String,
    pub bandwidth_bps: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub codecs: Option<String>,
    pub uri: Option<String>,
}

/// Summary returned after parsing and attaching an HLS M3U8 or DASH MPD manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestSummary {
    pub kind: MediaSourceKind,
    pub is_live: bool,
    pub duration_secs: Option<f64>,
    pub variant_count: usize,
    pub segment_count: usize,
    pub audio_rendition_count: usize,
    pub subtitle_rendition_count: usize,
    pub variants: Vec<VariantInfo>,
}

/// Scheduled media segment resolved from either an HLS media playlist or a DASH MPD.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentScheduleEntry {
    pub sequence_index: usize,
    pub uri: String,
    pub start_time_secs: f64,
    pub duration_secs: f64,
    pub init_uri: Option<String>,
    pub is_discontinuity: bool,
}

/// Recorded ABR quality switch decision with timestamp for telemetry and UI overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct AbrSwitchRecord {
    pub timestamp_secs: f64,
    pub from_rung: Option<usize>,
    pub to_rung: usize,
    pub representation_id: String,
    pub bandwidth_bps: u64,
    pub estimated_throughput_bps: f64,
    pub buffer_level_secs: f64,
    pub reason: AbrReason,
}

/// Serializable representation of a buffered `[start, end)` time range in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BufferedRangeInfo {
    pub start_secs: f64,
    pub end_secs: f64,
}

/// Summary of an inspected fMP4 or WebM container segment.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerInspectionSummary {
    pub format: ContainerFormat,
    pub has_init_segment: bool,
    pub track_count: usize,
    pub sample_or_block_count: usize,
    pub duration_secs: Option<f64>,
    pub drm_system_count: usize,
}

/// Manages a W3C MSE [`MediaSource`] and its [`SourceBuffer`] handles for a player.
#[derive(Debug, Clone)]
pub struct MseSessionManager {
    media_source: MediaSource,
    buffer_labels: HashMap<usize, String>,
    total_bytes_appended: u64,
    total_frames_appended: u64,
    total_segments_appended: u64,
    total_evictions_or_removals: u64,
    last_container_summary: Option<ContainerInspectionSummary>,
}

impl MseSessionManager {
    /// Creates a new MSE session manager with the given per-buffer byte quota.
    #[must_use]
    pub fn new(default_quota_bytes: usize) -> Self {
        let mut media_source = MediaSource::new();
        media_source.set_default_quota(default_quota_bytes);
        Self {
            media_source,
            buffer_labels: HashMap::new(),
            total_bytes_appended: 0,
            total_frames_appended: 0,
            total_segments_appended: 0,
            total_evictions_or_removals: 0,
            last_container_summary: None,
        }
    }

    /// Checks whether a MIME type + codecs string is supported by `nirvana_media::mse`.
    #[must_use]
    pub fn is_type_supported(mime_type: &str) -> bool {
        MediaSource::is_type_supported(mime_type)
    }

    /// Adds a new `SourceBuffer` for `mime_type` and associates an optional label (e.g. `"video"`).
    pub fn add_source_buffer(
        &mut self,
        mime_type: &str,
        label: Option<&str>,
    ) -> Result<usize, BridgeError> {
        let idx = self.media_source.add_source_buffer(mime_type)?;
        let effective_label = label
            .map(str::to_string)
            .unwrap_or_else(|| format!("sb-{idx}"));
        self.buffer_labels.insert(idx, effective_label);
        Ok(idx)
    }

    /// Removes a `SourceBuffer` by index.
    pub fn remove_source_buffer(&mut self, buffer_index: usize) -> Result<(), BridgeError> {
        let _ = self.media_source.remove_source_buffer(buffer_index)?;
        self.buffer_labels.remove(&buffer_index);
        Ok(())
    }

    /// Sets the `AppendMode` (`Segments` or `Sequence`) on a specific `SourceBuffer`.
    pub fn set_append_mode(
        &mut self,
        buffer_index: usize,
        mode: AppendMode,
    ) -> Result<(), BridgeError> {
        let sb = self
            .media_source
            .source_buffer_mut(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        sb.set_mode(mode);
        Ok(())
    }

    /// Aborts any pending parser state on a specific `SourceBuffer`.
    pub fn abort_buffer(&mut self, buffer_index: usize) -> Result<(), BridgeError> {
        let sb = self
            .media_source
            .source_buffer_mut(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        sb.abort();
        Ok(())
    }

    /// Appends raw fMP4 or WebM init/media segment bytes into `buffer_index`.
    ///
    /// Returns the number of coded frames decoded into the buffer (0 for init-only segments).
    pub fn append_segment(
        &mut self,
        buffer_index: usize,
        mime_hint: Option<&str>,
        data: &[u8],
    ) -> Result<usize, BridgeError> {
        if let Some(mime) = mime_hint {
            if let Ok(summary) = Self::inspect_container_segment(mime, data) {
                self.last_container_summary = Some(summary);
            }
        }
        let sb = self
            .media_source
            .source_buffer_mut(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        let frames_added = sb.append_buffer(data)?;
        self.total_bytes_appended = self.total_bytes_appended.saturating_add(data.len() as u64);
        self.total_frames_appended = self
            .total_frames_appended
            .saturating_add(frames_added as u64);
        self.total_segments_appended = self.total_segments_appended.saturating_add(1);
        Ok(frames_added)
    }

    /// Removes buffered frames in `[start_secs, end_secs)` from `buffer_index`.
    pub fn remove_range(
        &mut self,
        buffer_index: usize,
        start_secs: f64,
        end_secs: f64,
    ) -> Result<usize, BridgeError> {
        let sb = self
            .media_source
            .source_buffer_mut(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        let removed = sb.remove(start_secs, end_secs)?;
        self.total_evictions_or_removals = self
            .total_evictions_or_removals
            .saturating_add(removed as u64);
        Ok(removed)
    }

    /// Updates playback time on all active `SourceBuffer`s so MSE eviction protects the playhead.
    pub fn update_playback_time(&mut self, time_secs: f64) {
        let indices: Vec<usize> = self.buffer_labels.keys().copied().collect();
        for idx in indices {
            if let Some(sb) = self.media_source.source_buffer_mut(idx) {
                sb.set_playback_time(time_secs);
            }
        }
    }

    /// Sets the `MediaSource` duration in seconds.
    pub fn set_duration(&mut self, duration_secs: f64) -> Result<(), BridgeError> {
        self.media_source.set_duration(duration_secs)?;
        Ok(())
    }

    /// Sets the live seekable range `[start_secs, end_secs]`.
    pub fn set_live_seekable_range(
        &mut self,
        start_secs: f64,
        end_secs: f64,
    ) -> Result<(), BridgeError> {
        self.media_source
            .set_live_seekable_range(start_secs, end_secs)?;
        Ok(())
    }

    /// Clears the live seekable range.
    pub fn clear_live_seekable_range(&mut self) {
        self.media_source.clear_live_seekable_range();
    }

    /// Signals `endOfStream` on the underlying `MediaSource`.
    pub fn end_of_stream(&mut self, error: Option<EndOfStreamError>) -> Result<(), BridgeError> {
        self.media_source.end_of_stream(error)?;
        Ok(())
    }

    /// Returns the current `MediaSourceReadyState`.
    #[must_use]
    pub fn ready_state(&self) -> MediaSourceReadyState {
        self.media_source.ready_state
    }

    /// Returns the `MediaSource` duration (may be `NaN` if unset).
    #[must_use]
    pub fn duration(&self) -> f64 {
        self.media_source.duration
    }

    /// Returns the intersected buffered [`TimeRanges`] across all `SourceBuffer`s.
    #[must_use]
    pub fn buffered(&self) -> TimeRanges {
        self.media_source.buffered()
    }

    /// Returns buffered ranges for a specific `SourceBuffer`.
    pub fn buffer_ranges(&self, buffer_index: usize) -> Result<Vec<BufferedRangeInfo>, BridgeError> {
        let sb = self
            .media_source
            .source_buffer(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        let ranges = sb.buffered();
        Ok(ranges
            .as_slice()
            .iter()
            .map(|&(start_secs, end_secs)| BufferedRangeInfo {
                start_secs,
                end_secs,
            })
            .collect())
    }

    /// Returns the intersected buffered ranges across all active buffers.
    #[must_use]
    pub fn intersected_ranges(&self) -> Vec<BufferedRangeInfo> {
        self.media_source
            .buffered()
            .as_slice()
            .iter()
            .map(|&(start_secs, end_secs)| BufferedRangeInfo {
                start_secs,
                end_secs,
            })
            .collect()
    }

    /// Returns continuous buffered seconds ahead of `current_time_secs`.
    #[must_use]
    pub fn buffered_ahead(&self, current_time_secs: f64) -> f64 {
        self.media_source.buffered().buffered_ahead(current_time_secs)
    }

    /// Checks whether a small gap at `current_time_secs` can be bridged within `max_gap_secs`.
    #[must_use]
    pub fn gap_jump_target(&self, current_time_secs: f64, max_gap_secs: f64) -> Option<f64> {
        self.media_source
            .buffered()
            .gap_jump_target(current_time_secs, max_gap_secs)
    }

    /// Queries the next coded frame from `buffer_index` with optional gap-jump recovery.
    pub fn next_frame_with_gap_jump(
        &self,
        buffer_index: usize,
        track_id: u32,
        current_time_secs: f64,
        max_gap_secs: f64,
    ) -> Result<Option<(&CodedFrame, Option<f64>)>, BridgeError> {
        let sb = self
            .media_source
            .source_buffer(buffer_index)
            .ok_or(BridgeError::SourceBufferNotFound(buffer_index))?;
        Ok(sb.next_frame_with_gap_jump(track_id, current_time_secs, max_gap_secs))
    }

    /// Returns total buffered byte usage across all active `SourceBuffer`s.
    #[must_use]
    pub fn total_used_bytes(&self) -> usize {
        self.buffer_labels
            .keys()
            .filter_map(|&idx| self.media_source.source_buffer(idx))
            .map(|sb| sb.used_bytes())
            .sum()
    }

    /// Returns total currently buffered frame count across all `SourceBuffer`s.
    #[must_use]
    pub fn total_buffered_frames(&self) -> usize {
        self.buffer_labels
            .keys()
            .filter_map(|&idx| self.media_source.source_buffer(idx))
            .map(|sb| sb.frame_count())
            .sum()
    }

    /// Returns true if all registered `SourceBuffer`s have received an init segment.
    #[must_use]
    pub fn all_initialized(&self) -> bool {
        if self.buffer_labels.is_empty() {
            return false;
        }
        self.buffer_labels
            .keys()
            .filter_map(|&idx| self.media_source.source_buffer(idx))
            .all(|sb| sb.has_init_segment())
    }

    /// Returns the number of active `SourceBuffer`s.
    #[must_use]
    pub fn source_buffer_count(&self) -> usize {
        self.buffer_labels.len()
    }

    /// Returns cumulative bytes appended into this MSE session.
    #[must_use]
    pub fn total_bytes_appended(&self) -> u64 {
        self.total_bytes_appended
    }

    /// Returns cumulative frames appended into this MSE session.
    #[must_use]
    pub fn total_frames_appended(&self) -> u64 {
        self.total_frames_appended
    }

    /// Returns cumulative segments appended into this MSE session.
    #[must_use]
    pub fn total_segments_appended(&self) -> u64 {
        self.total_segments_appended
    }

    /// Returns cumulative frames removed or evicted from this MSE session.
    #[must_use]
    pub fn total_evictions_or_removals(&self) -> u64 {
        self.total_evictions_or_removals
    }

    /// Returns the last inspected container summary, if any.
    #[must_use]
    pub fn last_container_summary(&self) -> Option<&ContainerInspectionSummary> {
        self.last_container_summary.as_ref()
    }

    /// Inspects an fMP4 or WebM container segment using `nirvana_media::mse` parsers.
    pub fn inspect_container_segment(
        mime_type: &str,
        data: &[u8],
    ) -> Result<ContainerInspectionSummary, BridgeError> {
        let format = detect_mime_format(mime_type)?;
        match format {
            ContainerFormat::IsoBmff => {
                let parsed = parse_fmp4(data)?;
                let has_init = parsed.moov.is_some();
                let (track_count, duration_secs, drm_count) = match &parsed.moov {
                    Some(moov) => (
                        moov.tracks.len(),
                        Some(moov.mvhd.duration_secs()),
                        moov.pssh.len(),
                    ),
                    None => (0, None, 0),
                };
                let sample_count: usize = parsed
                    .moofs
                    .iter()
                    .flat_map(|m| m.trafs.iter())
                    .flat_map(|t| t.truns.iter())
                    .map(|trun| trun.samples.len())
                    .sum();
                Ok(ContainerInspectionSummary {
                    format,
                    has_init_segment: has_init,
                    track_count,
                    sample_or_block_count: sample_count,
                    duration_secs,
                    drm_system_count: drm_count,
                })
            }
            ContainerFormat::WebM => {
                let parsed = parse_webm(data)?;
                let has_init = !parsed.tracks.is_empty();
                let block_count: usize = parsed.clusters.iter().map(|c| c.blocks.len()).sum();
                let duration_secs = parsed.info.as_ref().and_then(|info| {
                    info.duration
                        .map(|d| d * (info.timestamp_scale_ns as f64) / 1_000_000_000.0)
                });
                Ok(ContainerInspectionSummary {
                    format,
                    has_init_segment: has_init,
                    track_count: parsed.tracks.len(),
                    sample_or_block_count: block_count,
                    duration_secs,
                    drm_system_count: 0,
                })
            }
        }
    }
}

/// Supported subtitle container/markup formats wired through `nirvana_media::subtitles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    WebVtt,
    Srt,
    Ttml,
}

impl SubtitleFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WebVtt => "webvtt",
            Self::Srt => "srt",
            Self::Ttml => "ttml",
        }
    }
}

/// Flattened active subtitle cue snapshot ready for Android overlay / Braille rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveSubtitleCue {
    pub track_id: String,
    pub track_label: String,
    pub language: String,
    pub cue_id: String,
    pub start_time_secs: f64,
    pub end_time_secs: f64,
    pub plain_text: String,
    pub speakers: Vec<String>,
}

/// Recorded cue enter/exit transition event emitted as playback advances.
#[derive(Debug, Clone, PartialEq)]
pub struct CueTransitionRecord {
    pub timestamp_secs: f64,
    pub track_index: usize,
    pub track_id: String,
    pub entered: bool,
    pub cue_id: String,
    pub plain_text: String,
}

/// Manages WebVTT, SRT, and TTML subtitle tracks and active cue scheduling for a media player.
#[derive(Debug, Clone)]
pub struct SubtitleManager {
    tracks: TextTrackList,
    track_count: usize,
    active_track_index: Option<usize>,
    time_offset_secs: f64,
    recent_transitions: VecDeque<CueTransitionRecord>,
    max_history: usize,
    total_cues_loaded: u64,
    total_cue_transitions: u64,
}

impl SubtitleManager {
    /// Creates an empty subtitle manager.
    #[must_use]
    pub fn new(max_history: usize) -> Self {
        Self {
            tracks: TextTrackList::new(),
            track_count: 0,
            active_track_index: None,
            time_offset_secs: 0.0,
            recent_transitions: VecDeque::new(),
            max_history: max_history.max(1),
            total_cues_loaded: 0,
            total_cue_transitions: 0,
        }
    }

    /// Loads a WebVTT, SRT, or TTML subtitle track and returns `(track_index, loaded_cue_count)`.
    pub fn load_track(
        &mut self,
        id: impl Into<String>,
        kind: TextTrackKind,
        label: impl Into<String>,
        language: impl Into<String>,
        format: SubtitleFormat,
        payload: &str,
        make_showing: bool,
    ) -> Result<(usize, usize), BridgeError> {
        let mut track = TextTrack::new(id, kind, label, language);
        track.mode = if make_showing {
            TextTrackMode::Showing
        } else {
            TextTrackMode::Hidden
        };
        let count = match format {
            SubtitleFormat::WebVtt => track.load_webvtt(payload)?,
            SubtitleFormat::Srt => track.load_srt(payload)?,
            SubtitleFormat::Ttml => track.load_ttml(payload)?,
        };
        let idx = self.tracks.add_track(track);
        self.track_count = self.track_count.saturating_add(1);
        self.total_cues_loaded = self.total_cues_loaded.saturating_add(count as u64);
        if make_showing {
            self.active_track_index = Some(idx);
        }
        Ok((idx, count))
    }

    /// Adds a single programmatic `VttCue` to an existing track.
    pub fn add_cue(&mut self, track_index: usize, cue: VttCue) -> Result<(), BridgeError> {
        let track = self
            .tracks
            .get_mut(track_index)
            .ok_or(BridgeError::TrackNotFound(track_index))?;
        track.add_cue(cue);
        self.total_cues_loaded = self.total_cues_loaded.saturating_add(1);
        Ok(())
    }

    /// Removes a cue by ID from an existing track.
    pub fn remove_cue_by_id(
        &mut self,
        track_index: usize,
        cue_id: &str,
    ) -> Result<Option<VttCue>, BridgeError> {
        let track = self
            .tracks
            .get_mut(track_index)
            .ok_or(BridgeError::TrackNotFound(track_index))?;
        Ok(track.remove_cue_by_id(cue_id))
    }

    /// Sets the `TextTrackMode` (`Disabled`, `Hidden`, `Showing`) on a track.
    pub fn set_track_mode(
        &mut self,
        track_index: usize,
        mode: TextTrackMode,
    ) -> Result<(), BridgeError> {
        let track = self
            .tracks
            .get_mut(track_index)
            .ok_or(BridgeError::TrackNotFound(track_index))?;
        track.mode = mode;
        if mode == TextTrackMode::Showing {
            self.active_track_index = Some(track_index);
        } else if self.active_track_index == Some(track_index) {
            self.active_track_index = None;
        }
        Ok(())
    }

    /// Selects the first track matching a BCP-47 language prefix (e.g. `"en"`, `"es"`) as `Showing`,
    /// hiding all other tracks. Returns the selected track index if found.
    pub fn select_language(&mut self, language: &str) -> Option<usize> {
        let needle = language.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return None;
        }
        let mut matched_idx = None;
        for idx in 0..self.track_count {
            if let Some(track) = self.tracks.get(idx) {
                let lang = track.language.to_ascii_lowercase();
                if lang == needle || lang.starts_with(&format!("{needle}-")) {
                    matched_idx = Some(idx);
                    break;
                }
            }
        }
        if let Some(selected) = matched_idx {
            for idx in 0..self.track_count {
                if let Some(track) = self.tracks.get_mut(idx) {
                    track.mode = if idx == selected {
                        TextTrackMode::Showing
                    } else {
                        TextTrackMode::Hidden
                    };
                }
            }
            self.active_track_index = Some(selected);
        }
        matched_idx
    }

    /// Sets a user subtitle sync offset in seconds (positive shifts cues later).
    pub fn set_time_offset_secs(&mut self, offset_secs: f64) {
        if offset_secs.is_finite() {
            self.time_offset_secs = offset_secs;
        }
    }

    /// Returns the configured subtitle sync offset in seconds.
    #[must_use]
    pub fn time_offset_secs(&self) -> f64 {
        self.time_offset_secs
    }

    /// Returns the number of registered subtitle tracks.
    #[must_use]
    pub fn track_count(&self) -> usize {
        self.track_count
    }

    /// Returns the active showing track index, if any.
    #[must_use]
    pub fn active_track_index(&self) -> Option<usize> {
        self.active_track_index
    }

    /// Returns cumulative cues loaded across all tracks.
    #[must_use]
    pub fn total_cues_loaded(&self) -> u64 {
        self.total_cues_loaded
    }

    /// Returns cumulative cue enter/exit transitions emitted.
    #[must_use]
    pub fn total_cue_transitions(&self) -> u64 {
        self.total_cue_transitions
    }

    /// Looks up all currently active cues from all `Showing` tracks at `playback_time_secs`.
    #[must_use]
    pub fn active_cues_at(&self, playback_time_secs: f64) -> Vec<ActiveSubtitleCue> {
        let adjusted = (playback_time_secs - self.time_offset_secs).max(0.0);
        let mut out = Vec::new();
        for (track, cues) in self.tracks.showing_cues_at(adjusted) {
            for cue in cues {
                out.push(ActiveSubtitleCue {
                    track_id: track.id.clone(),
                    track_label: track.label.clone(),
                    language: track.language.clone(),
                    cue_id: cue.id.clone(),
                    start_time_secs: cue.start_time + self.time_offset_secs,
                    end_time_secs: cue.end_time + self.time_offset_secs,
                    plain_text: cue.plain_text(),
                    speakers: cue.speakers(),
                });
            }
        }
        out
    }

    /// Advances all non-disabled tracks to `playback_time_secs` and returns newly emitted transitions.
    pub fn update_time(&mut self, playback_time_secs: f64) -> Vec<CueTransitionRecord> {
        let adjusted = (playback_time_secs - self.time_offset_secs).max(0.0);
        let mut emitted = Vec::new();
        for idx in 0..self.track_count {
            let Some(track) = self.tracks.get_mut(idx) else {
                continue;
            };
            if track.mode == TextTrackMode::Disabled {
                continue;
            }
            let track_id = track.id.clone();
            let events = track.update_time(adjusted);
            for ev in events {
                let (entered, cue_index, cue_id) = match ev {
                    CueEvent::Enter { cue_index, cue_id } => (true, cue_index, cue_id),
                    CueEvent::Exit { cue_index, cue_id } => (false, cue_index, cue_id),
                };
                let plain_text = track
                    .cues()
                    .get(cue_index)
                    .map(|c| c.plain_text())
                    .unwrap_or_default();
                let record = CueTransitionRecord {
                    timestamp_secs: playback_time_secs,
                    track_index: idx,
                    track_id: track_id.clone(),
                    entered,
                    cue_id,
                    plain_text,
                };
                self.total_cue_transitions = self.total_cue_transitions.saturating_add(1);
                if self.recent_transitions.len() >= self.max_history {
                    self.recent_transitions.pop_front();
                }
                self.recent_transitions.push_back(record.clone());
                emitted.push(record);
            }
        }
        emitted
    }

    /// Computes the earliest next cue boundary timestamp after `playback_time_secs` across showing tracks.
    #[must_use]
    pub fn next_cue_change_time(&self, playback_time_secs: f64) -> Option<f64> {
        let adjusted = (playback_time_secs - self.time_offset_secs).max(0.0);
        let mut earliest: Option<f64> = None;
        for idx in 0..self.track_count {
            if let Some(track) = self.tracks.get(idx) {
                if track.mode == TextTrackMode::Showing {
                    if let Some(t) = track.next_cue_change_time(adjusted) {
                        let shifted = t + self.time_offset_secs;
                        earliest = Some(match earliest {
                            Some(cur) => cur.min(shifted),
                            None => shifted,
                        });
                    }
                }
            }
        }
        earliest
    }

    /// Exports a track back to canonical WebVTT text.
    pub fn export_track_webvtt(&self, track_index: usize) -> Result<String, BridgeError> {
        let track = self
            .tracks
            .get(track_index)
            .ok_or(BridgeError::TrackNotFound(track_index))?;
        Ok(serialize_webvtt(track.cues()))
    }

    /// Returns recent cue transition records.
    #[must_use]
    pub fn recent_transitions(&self) -> &VecDeque<CueTransitionRecord> {
        &self.recent_transitions
    }

    /// Finds a track by language code.
    #[must_use]
    pub fn find_by_language(&self, lang: &str) -> Option<&TextTrack> {
        self.tracks.find_by_language(lang)
    }
}

/// PCM loudness and clipping telemetry from the Web Audio DSP graph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioMeterSnapshot {
    pub quantums_rendered: u64,
    pub frames_rendered: u64,
    pub context_time_secs: f64,
    pub rms_linear: f32,
    pub peak_linear: f32,
    pub rms_dbfs: f32,
    pub peak_dbfs: f32,
    pub clipped_samples: u64,
    pub is_silent: bool,
}

impl Default for AudioMeterSnapshot {
    fn default() -> Self {
        Self {
            quantums_rendered: 0,
            frames_rendered: 0,
            context_time_secs: 0.0,
            rms_linear: 0.0,
            peak_linear: 0.0,
            rms_dbfs: -120.0,
            peak_dbfs: -120.0,
            clipped_samples: 0,
            is_silent: true,
        }
    }
}

/// Pre-wired Web Audio DSP chain preset for common mobile playback scenarios.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DspChainPreset {
    /// Clean passthrough into master gain.
    Flat,
    /// Speech-clarity highpass + gentle presence boost (useful for podcasts/voice).
    VoiceClarity,
    /// Warm low-shelf boost + soft-knee dynamics compression.
    NightMode,
}

/// Manages a W3C Web Audio [`AudioContext`], master gain/mute/ducking bus, named DSP nodes,
/// and 128-frame quantum ticking for Android audio playback.
#[derive(Debug, Clone)]
pub struct WebAudioDspManager {
    context: AudioContext,
    master_gain_node: AudioNodeId,
    analyser_node: AudioNodeId,
    named_nodes: HashMap<String, AudioNodeId>,
    master_volume: f32,
    muted: bool,
    ducked: bool,
    ducking_gain: f32,
    fractional_frame_accumulator: f64,
    total_quantums_rendered: u64,
    total_clipped_samples: u64,
    last_meter: AudioMeterSnapshot,
}

impl WebAudioDspManager {
    /// Creates a new Web Audio DSP manager with a pre-connected `master_gain -> analyser -> destination` bus.
    #[must_use]
    pub fn new(sample_rate: f32, ducking_gain: f32) -> Self {
        let mut context = AudioContext::new(sample_rate);
        let master_gain_node = context.create_gain();
        let analyser_node = context.create_analyser();
        let destination = context.destination();
        let _ = context.connect(master_gain_node, analyser_node);
        let _ = context.connect(analyser_node, destination);

        let mut named_nodes = HashMap::new();
        named_nodes.insert("master_gain".to_string(), master_gain_node);
        named_nodes.insert("analyser".to_string(), analyser_node);

        Self {
            context,
            master_gain_node,
            analyser_node,
            named_nodes,
            master_volume: 1.0,
            muted: false,
            ducked: false,
            ducking_gain: ducking_gain.clamp(0.05, 1.0),
            fractional_frame_accumulator: 0.0,
            total_quantums_rendered: 0,
            total_clipped_samples: 0,
            last_meter: AudioMeterSnapshot::default(),
        }
    }

    /// Resumes the underlying `AudioContext` so `tick_quantums` renders live audio.
    pub fn resume(&mut self) -> Result<(), BridgeError> {
        self.context.resume()?;
        Ok(())
    }

    /// Suspends the underlying `AudioContext`.
    pub fn suspend(&mut self) -> Result<(), BridgeError> {
        self.context.suspend()?;
        Ok(())
    }

    /// Permanently closes the underlying `AudioContext`.
    pub fn close(&mut self) {
        self.context.close();
    }

    /// Returns the current `AudioContextState`.
    #[must_use]
    pub fn state(&self) -> AudioContextState {
        self.context.state()
    }

    /// Returns the sample rate in Hz.
    #[must_use]
    pub fn sample_rate(&self) -> f32 {
        self.context.sample_rate()
    }

    /// Returns the current `AudioContext` clock in seconds.
    #[must_use]
    pub fn current_time(&self) -> f64 {
        self.context.current_time()
    }

    /// Returns the master gain bus node ID (sources should connect here for volume/mute/ducking).
    #[must_use]
    pub fn master_gain_node(&self) -> AudioNodeId {
        self.master_gain_node
    }

    /// Returns the master analyser node ID.
    #[must_use]
    pub fn analyser_node(&self) -> AudioNodeId {
        self.analyser_node
    }

    /// Looks up a named DSP node by label.
    #[must_use]
    pub fn named_node(&self, name: &str) -> Option<AudioNodeId> {
        self.named_nodes.get(name).copied()
    }

    /// Sets the master volume in `[0.0, 2.0]` and updates the master `GainNode`.
    pub fn set_master_volume(&mut self, volume: f32) {
        if volume.is_finite() {
            self.master_volume = volume.clamp(0.0, 2.0);
            self.apply_effective_master_gain();
        }
    }

    /// Returns the configured master volume.
    #[must_use]
    pub fn master_volume(&self) -> f32 {
        self.master_volume
    }

    /// Sets mute state on the master bus.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.apply_effective_master_gain();
    }

    /// Returns whether the master bus is muted.
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Enables or disables audio ducking (for TalkBack speech or transient Android audio focus loss).
    pub fn set_ducked(&mut self, ducked: bool) {
        if self.ducked != ducked {
            self.ducked = ducked;
            self.apply_effective_master_gain();
        }
    }

    /// Returns whether audio ducking is currently active.
    #[must_use]
    pub fn is_ducked(&self) -> bool {
        self.ducked
    }

    /// Computes the effective linear gain applied to the master `GainNode`.
    #[must_use]
    pub fn effective_master_gain(&self) -> f32 {
        if self.muted {
            0.0
        } else if self.ducked {
            self.master_volume * self.ducking_gain
        } else {
            self.master_volume
        }
    }

    fn apply_effective_master_gain(&mut self) {
        let target = self.effective_master_gain();
        if let Ok(AudioNodeKind::Gain(gain)) = self.context.node_mut(self.master_gain_node) {
            gain.gain.set_value(target);
        }
    }

    /// Creates a sine/square/sawtooth/triangle oscillator, starts it at `start_time`, and connects it to the master bus.
    pub fn spawn_oscillator(
        &mut self,
        name: impl Into<String>,
        osc_type: OscillatorType,
        frequency_hz: f32,
        start_time: f64,
    ) -> Result<AudioNodeId, BridgeError> {
        let osc_id = self.context.create_oscillator();
        if let Ok(AudioNodeKind::Oscillator(osc)) = self.context.node_mut(osc_id) {
            osc.oscillator_type = osc_type;
            osc.frequency.set_value(frequency_hz);
            osc.start(start_time);
        }
        self.context.connect(osc_id, self.master_gain_node)?;
        self.named_nodes.insert(name.into(), osc_id);
        Ok(osc_id)
    }

    /// Inserts a named `BiquadFilterNode` connected into the master gain bus and returns its `NodeId`.
    pub fn add_biquad_filter(
        &mut self,
        name: impl Into<String>,
        filter_type: BiquadFilterType,
        frequency_hz: f32,
        q: f32,
        gain_db: f32,
    ) -> Result<AudioNodeId, BridgeError> {
        let flt_id = self.context.create_biquad_filter();
        if let Ok(AudioNodeKind::BiquadFilter(flt)) = self.context.node_mut(flt_id) {
            flt.filter_type = filter_type;
            flt.frequency.set_value(frequency_hz);
            flt.q.set_value(q);
            flt.gain.set_value(gain_db);
        }
        self.context.connect(flt_id, self.master_gain_node)?;
        self.named_nodes.insert(name.into(), flt_id);
        Ok(flt_id)
    }

    /// Adds a named `StereoPannerNode` connected to the master gain bus.
    pub fn add_stereo_panner(
        &mut self,
        name: impl Into<String>,
        pan: f32,
    ) -> Result<AudioNodeId, BridgeError> {
        let pan_id = self.context.create_stereo_panner();
        if let Ok(AudioNodeKind::StereoPanner(panner)) = self.context.node_mut(pan_id) {
            panner.pan.set_value(pan.clamp(-1.0, 1.0));
        }
        self.context.connect(pan_id, self.master_gain_node)?;
        self.named_nodes.insert(name.into(), pan_id);
        Ok(pan_id)
    }

    /// Adds a named `DelayNode` connected to the master gain bus.
    pub fn add_delay(
        &mut self,
        name: impl Into<String>,
        max_delay_secs: f64,
    ) -> Result<AudioNodeId, BridgeError> {
        let delay_id = self.context.create_delay(max_delay_secs)?;
        self.context.connect(delay_id, self.master_gain_node)?;
        self.named_nodes.insert(name.into(), delay_id);
        Ok(delay_id)
    }

    /// Applies a pre-wired [`DspChainPreset`] and returns the input node ID where sources can attach.
    pub fn build_preset_chain(
        &mut self,
        preset: DspChainPreset,
    ) -> Result<AudioNodeId, BridgeError> {
        match preset {
            DspChainPreset::Flat => Ok(self.master_gain_node),
            DspChainPreset::VoiceClarity => {
                let hp = self.add_biquad_filter(
                    "preset_voice_hp",
                    BiquadFilterType::Highpass,
                    110.0,
                    0.707,
                    0.0,
                )?;
                let peak = self.context.create_biquad_filter();
                if let Ok(AudioNodeKind::BiquadFilter(flt)) = self.context.node_mut(peak) {
                    flt.filter_type = BiquadFilterType::Peaking;
                    flt.frequency.set_value(3_000.0);
                    flt.q.set_value(1.2);
                    flt.gain.set_value(3.5);
                }
                self.context.connect(peak, hp)?;
                self.named_nodes.insert("preset_voice_presence".to_string(), peak);
                Ok(peak)
            }
            DspChainPreset::NightMode => {
                let comp = self.context.create_dynamics_compressor();
                let shelf = self.context.create_biquad_filter();
                if let Ok(AudioNodeKind::BiquadFilter(flt)) = self.context.node_mut(shelf) {
                    flt.filter_type = BiquadFilterType::Lowshelf;
                    flt.frequency.set_value(180.0);
                    flt.gain.set_value(2.5);
                }
                self.context.connect(shelf, comp)?;
                self.context.connect(comp, self.master_gain_node)?;
                self.named_nodes.insert("preset_night_shelf".to_string(), shelf);
                self.named_nodes.insert("preset_night_comp".to_string(), comp);
                Ok(shelf)
            }
        }
    }

    /// Connects two arbitrary nodes inside the `AudioContext`.
    pub fn connect(&mut self, src: AudioNodeId, dst: AudioNodeId) -> Result<(), BridgeError> {
        self.context.connect(src, dst)?;
        Ok(())
    }

    /// Disconnects two arbitrary nodes inside the `AudioContext`.
    pub fn disconnect(&mut self, src: AudioNodeId, dst: AudioNodeId) -> Result<(), BridgeError> {
        self.context.disconnect(src, dst)?;
        Ok(())
    }

    /// Renders `quantum_count` 128-frame DSP quantums and updates PCM loudness metering.
    pub fn tick_quantums(&mut self, quantum_count: usize) -> Result<AudioMeterSnapshot, BridgeError> {
        if quantum_count == 0 {
            return Ok(self.last_meter);
        }
        let mut sum_sq: f64 = 0.0;
        let mut sample_count: u64 = 0;
        let mut peak: f32 = 0.0;
        let mut clipped: u64 = 0;

        for _ in 0..quantum_count {
            let channels = self.context.render_quantum()?;
            self.total_quantums_rendered = self.total_quantums_rendered.saturating_add(1);
            for ch in &channels {
                for &s in ch {
                    let abs = s.abs();
                    if abs > peak {
                        peak = abs;
                    }
                    if abs > 1.0 {
                        clipped = clipped.saturating_add(1);
                    }
                    sum_sq += (s as f64) * (s as f64);
                    sample_count = sample_count.saturating_add(1);
                }
            }
        }

        self.total_clipped_samples = self.total_clipped_samples.saturating_add(clipped);
        let rms = if sample_count > 0 {
            (sum_sq / (sample_count as f64)).sqrt() as f32
        } else {
            0.0
        };
        let to_dbfs = |lin: f32| -> f32 {
            if lin <= 1.0e-6 {
                -120.0
            } else {
                20.0 * lin.log10()
            }
        };

        let snapshot = AudioMeterSnapshot {
            quantums_rendered: quantum_count as u64,
            frames_rendered: (quantum_count * RENDER_QUANTUM_FRAMES) as u64,
            context_time_secs: self.context.current_time(),
            rms_linear: rms,
            peak_linear: peak,
            rms_dbfs: to_dbfs(rms),
            peak_dbfs: to_dbfs(peak),
            clipped_samples: clipped,
            is_silent: peak < 1.0e-5,
        };
        self.last_meter = snapshot;
        Ok(snapshot)
    }

    /// Advances the Web Audio DSP graph by `dt_secs` wall-clock seconds, rendering exact
    /// 128-frame quantums and carrying fractional frames into the next tick.
    pub fn tick_duration(&mut self, dt_secs: f64) -> Result<AudioMeterSnapshot, BridgeError> {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return Ok(self.last_meter);
        }
        if self.context.state() != AudioContextState::Running {
            return Ok(self.last_meter);
        }
        let frames = dt_secs * (self.context.sample_rate() as f64);
        self.fractional_frame_accumulator += frames;
        let quantums = (self.fractional_frame_accumulator / (RENDER_QUANTUM_FRAMES as f64))
            .floor() as usize;
        if quantums == 0 {
            return Ok(self.last_meter);
        }
        self.fractional_frame_accumulator -= (quantums * RENDER_QUANTUM_FRAMES) as f64;
        self.tick_quantums(quantums)
    }

    /// Reads the most recent `len` time-domain waveform samples from the master `AnalyserNode`.
    #[must_use]
    pub fn capture_time_domain_waveform(&self, len: usize) -> Vec<f32> {
        if len == 0 {
            return Vec::new();
        }
        if let Ok(AudioNodeKind::Analyser(an)) = self.context.node(self.analyser_node) {
            let fft_size = an.fft_size();
            let mut full = vec![0.0f32; fft_size];
            an.get_float_time_domain_data(&mut full);
            if len >= fft_size {
                return full;
            }
            return full[fft_size - len..].to_vec();
        }
        vec![0.0f32; len]
    }

    /// Renders a short offline sine test tone using `OfflineAudioContext` for audio-pipeline self-checks.
    pub fn render_offline_test_tone(
        &self,
        frequency_hz: f32,
        duration_secs: f64,
        gain: f32,
    ) -> Result<AudioBuffer, BridgeError> {
        let sr = self.context.sample_rate();
        let total_frames = ((duration_secs.max(0.01)) * (sr as f64)).round() as usize;
        let mut offline = OfflineAudioContext::new(2, total_frames.max(RENDER_QUANTUM_FRAMES), sr)?;
        let osc_id = offline.create_oscillator();
        let gain_id = offline.create_gain();
        if let Ok(AudioNodeKind::Oscillator(osc)) = offline.node_mut(osc_id) {
            osc.oscillator_type = OscillatorType::Sine;
            osc.frequency.set_value(frequency_hz);
            osc.start(0.0);
        }
        if let Ok(AudioNodeKind::Gain(g)) = offline.node_mut(gain_id) {
            g.gain.set_value(gain.clamp(0.0, 1.0));
        }
        let dst = offline.destination();
        offline.connect(osc_id, gain_id)?;
        offline.connect(gain_id, dst)?;
        let buffer = offline.start_rendering()?;
        Ok(buffer)
    }

    /// Returns cumulative quantums rendered by this DSP manager.
    #[must_use]
    pub fn total_quantums_rendered(&self) -> u64 {
        self.total_quantums_rendered
    }

    /// Returns cumulative clipped samples observed across all ticks.
    #[must_use]
    pub fn total_clipped_samples(&self) -> u64 {
        self.total_clipped_samples
    }

    /// Returns the most recent PCM meter snapshot.
    #[must_use]
    pub fn last_meter(&self) -> AudioMeterSnapshot {
        self.last_meter
    }
}

/// Android `AudioManager` audio focus state mirrored into the media bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioFocusState {
    #[default]
    None,
    Gain,
    GainTransient,
    GainTransientMayDuck,
    Loss,
    LossTransient,
}

impl AudioFocusState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gain => "gain",
            Self::GainTransient => "gain_transient",
            Self::GainTransientMayDuck => "gain_transient_may_duck",
            Self::Loss => "loss",
            Self::LossTransient => "loss_transient",
        }
    }
}

/// Coordinates W3C/Android [`MediaSession`] metadata, position state, lock-screen actions,
/// Android AudioFocus, and [`PictureInPictureController`] transitions.
#[derive(Debug, Clone)]
pub struct AndroidMediaSessionBridge {
    session: MediaSession,
    pip: PictureInPictureController,
    audio_focus: AudioFocusState,
    total_actions_dispatched: u64,
    total_pip_transitions: u64,
}

impl Default for AndroidMediaSessionBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl AndroidMediaSessionBridge {
    /// Creates a new Android MediaSession + PiP bridge with standard playback actions registered.
    #[must_use]
    pub fn new() -> Self {
        let mut session = MediaSession::new();
        for action in [
            MediaSessionAction::Play,
            MediaSessionAction::Pause,
            MediaSessionAction::SeekBackward,
            MediaSessionAction::SeekForward,
            MediaSessionAction::SeekTo,
            MediaSessionAction::Stop,
        ] {
            session.set_action_handler(action, true);
        }
        Self {
            session,
            pip: PictureInPictureController::new(),
            audio_focus: AudioFocusState::None,
            total_actions_dispatched: 0,
            total_pip_transitions: 0,
        }
    }

    /// Updates lock-screen / notification `MediaMetadata`.
    pub fn set_metadata(
        &mut self,
        title: impl Into<String>,
        artist: impl Into<String>,
        album: impl Into<String>,
        artwork: Vec<MediaImage>,
    ) {
        self.session.set_metadata(Some(MediaMetadata {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            artwork,
        }));
    }

    /// Clears `MediaMetadata`.
    pub fn clear_metadata(&mut self) {
        self.session.set_metadata(None);
    }

    /// Returns the currently set `MediaMetadata`, if any.
    #[must_use]
    pub fn metadata(&self) -> Option<&MediaMetadata> {
        self.session.metadata.as_ref()
    }

    /// Updates the OS `MediaPlaybackState`.
    pub fn set_playback_state(&mut self, state: MediaPlaybackState) {
        self.session.set_playback_state(state);
    }

    /// Returns the current `MediaPlaybackState`.
    #[must_use]
    pub fn playback_state(&self) -> MediaPlaybackState {
        self.session.playback_state
    }

    /// Updates OS scrubber position state (`duration`, `playback_rate`, `position`).
    pub fn set_position_state(
        &mut self,
        duration_secs: f64,
        playback_rate: f64,
        position_secs: f64,
    ) -> Result<(), BridgeError> {
        let clamped_pos = if duration_secs.is_finite() && duration_secs >= 0.0 {
            position_secs.clamp(0.0, duration_secs)
        } else {
            return Err(BridgeError::InvalidArgument(
                "duration must be finite and non-negative".to_string(),
            ));
        };
        let state = MediaPositionState::new(duration_secs, playback_rate, clamped_pos)?;
        self.session.set_position_state(Some(state))?;
        Ok(())
    }

    /// Returns the current `MediaPositionState`, if set.
    #[must_use]
    pub fn position_state(&self) -> Option<MediaPositionState> {
        self.session.position_state()
    }

    /// Enables or disables a specific `MediaSessionAction` handler.
    pub fn set_action_handler(&mut self, action: MediaSessionAction, enabled: bool) {
        self.session.set_action_handler(action, enabled);
    }

    /// Dispatches an OS media button / lock-screen action into the pending queue.
    pub fn dispatch_action(&mut self, details: MediaSessionActionDetails) -> bool {
        let accepted = self.session.dispatch_action(details);
        if accepted {
            self.total_actions_dispatched = self.total_actions_dispatched.saturating_add(1);
        }
        accepted
    }

    /// Drains all queued `MediaSessionActionDetails`.
    pub fn drain_actions(&mut self) -> Vec<MediaSessionActionDetails> {
        self.session.drain_actions()
    }

    /// Updates Android AudioFocus state.
    pub fn set_audio_focus(&mut self, focus: AudioFocusState) {
        self.audio_focus = focus;
    }

    /// Returns the current Android AudioFocus state.
    #[must_use]
    pub fn audio_focus(&self) -> AudioFocusState {
        self.audio_focus
    }

    /// Sets microphone active indicator for Android privacy chips.
    pub fn set_microphone_active(&mut self, active: bool) {
        self.session.set_microphone_active(active);
    }

    /// Sets camera active indicator for Android privacy chips.
    pub fn set_camera_active(&mut self, active: bool) {
        self.session.set_camera_active(active);
    }

    /// Disables or enables Picture-in-Picture eligibility (mirrors HTML `disablePictureInPicture`).
    pub fn set_disable_pip(&mut self, disabled: bool) {
        self.pip.set_disable_picture_in_picture(disabled);
    }

    /// Requests entry into Android Picture-in-Picture mode.
    pub fn request_pip(&mut self) -> Result<(), BridgeError> {
        self.pip.request_picture_in_picture()?;
        self.total_pip_transitions = self.total_pip_transitions.saturating_add(1);
        Ok(())
    }

    /// Completes entry into Picture-in-Picture with the granted Android window dimensions.
    pub fn complete_pip_enter(&mut self, width: u32, height: u32) -> Result<(), BridgeError> {
        self.pip.complete_enter(width, height)?;
        self.total_pip_transitions = self.total_pip_transitions.saturating_add(1);
        Ok(())
    }

    /// Updates Picture-in-Picture window dimensions on Android resize callback.
    pub fn resize_pip(&mut self, width: u32, height: u32) -> Result<(), BridgeError> {
        self.pip.resize_window(width, height)?;
        Ok(())
    }

    /// Requests exit from Picture-in-Picture mode.
    pub fn request_pip_exit(&mut self) -> Result<(), BridgeError> {
        self.pip.exit_picture_in_picture()?;
        self.total_pip_transitions = self.total_pip_transitions.saturating_add(1);
        Ok(())
    }

    /// Completes exit from Picture-in-Picture mode.
    pub fn complete_pip_exit(&mut self) -> Result<(), BridgeError> {
        self.pip.complete_exit()?;
        self.total_pip_transitions = self.total_pip_transitions.saturating_add(1);
        Ok(())
    }

    /// Returns the current [`PictureInPictureState`].
    #[must_use]
    pub fn pip_state(&self) -> PictureInPictureState {
        self.pip.state()
    }

    /// Returns the active [`PictureInPictureWindow`], if in PiP mode.
    #[must_use]
    pub fn pip_window(&self) -> Option<PictureInPictureWindow> {
        self.pip.window()
    }

    /// Returns true if Picture-in-Picture is currently active.
    #[must_use]
    pub fn is_pip_active(&self) -> bool {
        self.pip.is_active()
    }

    /// Returns cumulative OS actions accepted by `MediaSession`.
    #[must_use]
    pub fn total_actions_dispatched(&self) -> u64 {
        self.total_actions_dispatched
    }

    /// Returns cumulative PiP state transitions.
    #[must_use]
    pub fn total_pip_transitions(&self) -> u64 {
        self.total_pip_transitions
    }

    /// Serializes the current `MediaSession`, `AudioFocus`, and `PiP` state to JSON for Android JNI.
    #[must_use]
    pub fn export_android_session_json(&self) -> String {
        let mut jb = JsonBuilder::with_capacity(512);
        jb.begin_object();
        jb.field_str(
            "playbackState",
            match self.session.playback_state {
                MediaPlaybackState::None => "none",
                MediaPlaybackState::Paused => "paused",
                MediaPlaybackState::Playing => "playing",
            },
        );
        jb.field_str("audioFocus", self.audio_focus.as_str());
        jb.field_bool("microphoneActive", self.session.microphone_active());
        jb.field_bool("cameraActive", self.session.camera_active());

        if let Some(meta) = &self.session.metadata {
            jb.begin_field_object("metadata");
            jb.field_str("title", &meta.title);
            jb.field_str("artist", &meta.artist);
            jb.field_str("album", &meta.album);
            jb.begin_field_array("artwork");
            for img in &meta.artwork {
                jb.begin_object();
                jb.field_str("src", &img.src);
                jb.field_str("sizes", &img.sizes);
                jb.field_str("mimeType", &img.mime_type);
                jb.end_object();
            }
            jb.end_array();
            jb.end_object();
        } else {
            jb.field_opt_str("metadata", None);
        }

        if let Some(pos) = self.session.position_state() {
            jb.begin_field_object("positionState");
            jb.field_f64("duration", pos.duration);
            jb.field_f64("playbackRate", pos.playback_rate);
            jb.field_f64("position", pos.position);
            jb.end_object();
        } else {
            jb.field_opt_str("positionState", None);
        }

        jb.begin_field_object("pip");
        jb.field_str(
            "state",
            match self.pip.state() {
                PictureInPictureState::Inactive => "inactive",
                PictureInPictureState::Entering => "entering",
                PictureInPictureState::Active => "active",
                PictureInPictureState::Exiting => "exiting",
            },
        );
        jb.field_bool("active", self.pip.is_active());
        if let Some(win) = self.pip.window() {
            jb.field_u64("width", u64::from(win.width));
            jb.field_u64("height", u64::from(win.height));
        }
        jb.end_object();

        jb.end_object();
        jb.finish()
    }
}

/// Complete per-element media playback session combining manifest, ABR, MSE, subtitles,
/// Web Audio DSP, and playback clock state.
#[derive(Debug, Clone)]
pub struct MediaPlayerInstance {
    pub id: MediaPlayerId,
    pub label: String,
    pub lifecycle: PlaybackLifecycleState,
    pub source_kind: MediaSourceKind,
    pub current_time_secs: f64,
    pub duration_secs: Option<f64>,
    pub playback_rate: f64,
    pub is_live: bool,
    pub looping: bool,
    manifest: Option<ActiveManifest>,
    abr: Option<AbrController>,
    last_abr_decision: Option<AbrDecision>,
    abr_history: VecDeque<AbrSwitchRecord>,
    mse: MseSessionManager,
    subtitles: SubtitleManager,
    max_abr_history: usize,
    total_rebuffer_events: u64,
    total_gap_jumps: u64,
    total_seek_count: u64,
}

impl MediaPlayerInstance {
    fn new(id: MediaPlayerId, label: String, config: &MediaBridgeConfig) -> Self {
        Self {
            id,
            label,
            lifecycle: PlaybackLifecycleState::Idle,
            source_kind: MediaSourceKind::None,
            current_time_secs: 0.0,
            duration_secs: None,
            playback_rate: 1.0,
            is_live: false,
            looping: false,
            manifest: None,
            abr: None,
            last_abr_decision: None,
            abr_history: VecDeque::new(),
            mse: MseSessionManager::new(config.default_mse_quota_bytes),
            subtitles: SubtitleManager::new(config.max_cue_history),
            max_abr_history: config.max_abr_history.max(1),
            total_rebuffer_events: 0,
            total_gap_jumps: 0,
            total_seek_count: 0,
        }
    }

    /// Parses and attaches an HLS M3U8 playlist (Master or Media), initializing the ABR ladder
    /// when a Master playlist is provided.
    pub fn load_hls_manifest(
        &mut self,
        m3u8_text: &str,
        base_uri: Option<&str>,
        abr_config: AbrConfig,
    ) -> Result<ManifestSummary, BridgeError> {
        let parsed = parse_hls_playlist(m3u8_text, base_uri)?;
        match parsed {
            HlsPlaylist::Master(master) => {
                let reps = master.to_abr_representations();
                let variants: Vec<VariantInfo> = master
                    .variants_by_bandwidth()
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| variant_info_from_hls(i, v))
                    .collect();
                let audio_count = master
                    .variants
                    .first()
                    .map(|v| master.audio_renditions_for(v).len())
                    .unwrap_or(0);
                let sub_count = master
                    .variants
                    .first()
                    .map(|v| master.subtitle_renditions_for(v).len())
                    .unwrap_or(0);
                let selected_uri = variants.first().and_then(|v| v.uri.clone());

                self.abr = if reps.is_empty() {
                    None
                } else {
                    Some(AbrController::new(reps, abr_config))
                };
                self.source_kind = MediaSourceKind::HlsMaster;
                self.is_live = false;
                self.duration_secs = None;
                self.lifecycle = PlaybackLifecycleState::Ready;
                self.manifest = Some(ActiveManifest::HlsMaster {
                    base_uri: base_uri.map(str::to_string),
                    playlist: master,
                    selected_variant_uri: selected_uri,
                    active_media_playlist: None,
                });

                Ok(ManifestSummary {
                    kind: MediaSourceKind::HlsMaster,
                    is_live: false,
                    duration_secs: None,
                    variant_count: variants.len(),
                    segment_count: 0,
                    audio_rendition_count: audio_count,
                    subtitle_rendition_count: sub_count,
                    variants,
                })
            }
            HlsPlaylist::Media(media) => {
                let is_live = media.is_live();
                let total_dur = media.total_duration();
                let seg_count = media.segments.len();

                self.is_live = is_live;
                self.duration_secs = if is_live { None } else { Some(total_dur) };
                self.lifecycle = PlaybackLifecycleState::Ready;

                if let Some(ActiveManifest::HlsMaster {
                    active_media_playlist,
                    ..
                }) = &mut self.manifest
                {
                    *active_media_playlist = Some(media);
                } else {
                    self.source_kind = MediaSourceKind::HlsMedia;
                    self.manifest = Some(ActiveManifest::HlsMedia {
                        base_uri: base_uri.map(str::to_string),
                        playlist: media,
                    });
                }

                Ok(ManifestSummary {
                    kind: MediaSourceKind::HlsMedia,
                    is_live,
                    duration_secs: self.duration_secs,
                    variant_count: 0,
                    segment_count: seg_count,
                    audio_rendition_count: 0,
                    subtitle_rendition_count: 0,
                    variants: Vec::new(),
                })
            }
        }
    }

    /// Parses and attaches a DASH MPD XML manifest, initializing the ABR ladder from the primary
    /// video (or first available) adaptation set.
    pub fn load_dash_manifest(
        &mut self,
        mpd_xml: &str,
        abr_config: AbrConfig,
    ) -> Result<ManifestSummary, BridgeError> {
        let mpd = parse_dash_mpd(mpd_xml)?;
        let is_live = mpd.mpd_type == DashMpdType::Dynamic;
        let duration_secs = mpd.media_presentation_duration;

        let mut selected_period = 0usize;
        let mut selected_adaptation = 0usize;
        let mut found_video = false;
        let mut audio_renditions = 0usize;
        let mut subtitle_renditions = 0usize;

        for (p_idx, period) in mpd.periods.iter().enumerate() {
            for (a_idx, adapt) in period.adaptation_sets.iter().enumerate() {
                let is_video = adapt
                    .mime_type
                    .as_deref()
                    .map(|m| m.starts_with("video/"))
                    .unwrap_or(false)
                    || adapt.content_type.as_deref() == Some("video");
                let is_audio = adapt
                    .mime_type
                    .as_deref()
                    .map(|m| m.starts_with("audio/"))
                    .unwrap_or(false)
                    || adapt.content_type.as_deref() == Some("audio");
                let is_text = adapt
                    .mime_type
                    .as_deref()
                    .map(|m| m.starts_with("text/") || m.contains("vtt") || m.contains("ttml"))
                    .unwrap_or(false)
                    || adapt.content_type.as_deref() == Some("text");

                if is_video && !found_video {
                    selected_period = p_idx;
                    selected_adaptation = a_idx;
                    found_video = true;
                }
                if is_audio {
                    audio_renditions += adapt.representations.len().max(1);
                }
                if is_text {
                    subtitle_renditions += adapt.representations.len().max(1);
                }
            }
        }

        let reps: Vec<AbrRepresentation> = if !mpd.periods.is_empty()
            && !mpd.periods[selected_period].adaptation_sets.is_empty()
        {
            mpd.adaptation_to_abr(selected_period, selected_adaptation)
        } else {
            Vec::new()
        };

        let variants: Vec<VariantInfo> = reps
            .iter()
            .map(|r| VariantInfo {
                id: r.id.clone(),
                bandwidth_bps: r.bandwidth_bps,
                width: (r.width > 0).then_some(r.width),
                height: (r.height > 0).then_some(r.height),
                frame_rate: (r.frame_rate > 0.0).then_some(r.frame_rate),
                codecs: if r.codecs.is_empty() {
                    None
                } else {
                    Some(r.codecs.join(","))
                },
                uri: None,
            })
            .collect();

        let seg_count = if !mpd.periods.is_empty()
            && !mpd.periods[selected_period].adaptation_sets.is_empty()
            && !mpd.periods[selected_period].adaptation_sets[selected_adaptation]
                .representations
                .is_empty()
        {
            mpd.resolve_segments(None, selected_period, selected_adaptation, 0)
                .map(|v| v.len())
                .unwrap_or(0)
        } else {
            0
        };

        self.abr = if reps.is_empty() {
            None
        } else {
            Some(AbrController::new(reps, abr_config))
        };
        self.source_kind = MediaSourceKind::DashMpd;
        self.is_live = is_live;
        self.duration_secs = duration_secs;
        self.lifecycle = PlaybackLifecycleState::Ready;
        self.manifest = Some(ActiveManifest::Dash {
            mpd,
            active_period_index: selected_period,
            active_adaptation_index: selected_adaptation,
        });

        Ok(ManifestSummary {
            kind: MediaSourceKind::DashMpd,
            is_live,
            duration_secs,
            variant_count: variants.len(),
            segment_count: seg_count,
            audio_rendition_count: audio_renditions,
            subtitle_rendition_count: subtitle_renditions,
            variants,
        })
    }

    /// Resolves the upcoming segment schedule from the active HLS media playlist or DASH MPD.
    #[must_use]
    pub fn resolve_segment_schedule(&self, max_segments: usize) -> Vec<SegmentScheduleEntry> {
        match &self.manifest {
            Some(ActiveManifest::HlsMedia { playlist, .. }) => {
                hls_media_to_schedule(playlist, max_segments)
            }
            Some(ActiveManifest::HlsMaster {
                active_media_playlist: Some(playlist),
                ..
            }) => hls_media_to_schedule(playlist, max_segments),
            Some(ActiveManifest::Dash {
                mpd,
                active_period_index,
                active_adaptation_index,
            }) => {
                let rep_idx = self
                    .last_abr_decision
                    .as_ref()
                    .map(|d| d.rung_index)
                    .unwrap_or(0);
                let resolved: Vec<DashResolvedSegment> = mpd
                    .resolve_segments(
                        None,
                        *active_period_index,
                        *active_adaptation_index,
                        rep_idx,
                    )
                    .unwrap_or_default();
                resolved
                    .into_iter()
                    .take(max_segments)
                    .enumerate()
                    .map(|(i, seg)| SegmentScheduleEntry {
                        sequence_index: i,
                        uri: seg.media_url,
                        start_time_secs: seg.start_time_secs,
                        duration_secs: seg.duration_secs,
                        init_uri: seg.init_url,
                        is_discontinuity: false,
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Reports a completed segment download to the ABR throughput estimator.
    pub fn report_segment_download(&mut self, bytes: u64, duration_secs: f64) {
        if let Some(abr) = &mut self.abr {
            abr.report_download(bytes, duration_secs);
        }
    }

    /// Reports a rebuffer stall event to the ABR controller (triggers panic downgrade).
    pub fn report_rebuffer(&mut self, now_secs: f64) {
        self.total_rebuffer_events = self.total_rebuffer_events.saturating_add(1);
        if self.lifecycle == PlaybackLifecycleState::Playing {
            self.lifecycle = PlaybackLifecycleState::Buffering;
        }
        if let Some(abr) = &mut self.abr {
            abr.report_rebuffer(now_secs);
        }
    }

    /// Evaluates the ABR controller at `(buffer_level_secs, now_secs)` and records any rung switch.
    pub fn evaluate_abr(&mut self, buffer_level_secs: f64, now_secs: f64) -> Option<AbrDecision> {
        let abr = self.abr.as_mut()?;
        let prev_rung = self.last_abr_decision.as_ref().map(|d| d.rung_index);
        let decision = abr.select(buffer_level_secs, now_secs)?;

        if prev_rung != Some(decision.rung_index) {
            if let Some(ActiveManifest::HlsMaster {
                playlist,
                selected_variant_uri,
                ..
            }) = &mut self.manifest
            {
                let sorted = playlist.variants_by_bandwidth();
                if let Some(variant) = sorted.get(decision.rung_index) {
                    *selected_variant_uri = Some(variant.uri.clone());
                }
            }
            let record = AbrSwitchRecord {
                timestamp_secs: now_secs,
                from_rung: prev_rung,
                to_rung: decision.rung_index,
                representation_id: decision.representation_id.clone(),
                bandwidth_bps: decision.bandwidth_bps,
                estimated_throughput_bps: decision.estimated_throughput_bps,
                buffer_level_secs: decision.buffer_level_secs,
                reason: decision.reason,
            };
            if self.abr_history.len() >= self.max_abr_history {
                self.abr_history.pop_front();
            }
            self.abr_history.push_back(record);
        }

        self.last_abr_decision = Some(decision.clone());
        Some(decision)
    }

    /// Returns the underlying `AbrController` stats, if an ABR ladder is active.
    #[must_use]
    pub fn abr_stats(&self) -> Option<&AbrStats> {
        self.abr.as_ref().map(AbrController::stats)
    }

    /// Returns the most recent `AbrDecision`, if any.
    #[must_use]
    pub fn last_abr_decision(&self) -> Option<&AbrDecision> {
        self.last_abr_decision.as_ref()
    }

    /// Returns the recorded ABR quality switch history.
    #[must_use]
    pub fn abr_history(&self) -> &VecDeque<AbrSwitchRecord> {
        &self.abr_history
    }

    /// Returns a reference to this player's [`MseSessionManager`].
    #[must_use]
    pub fn mse(&self) -> &MseSessionManager {
        &self.mse
    }

    /// Returns a mutable reference to this player's [`MseSessionManager`].
    pub fn mse_mut(&mut self) -> &mut MseSessionManager {
        &mut self.mse
    }

    /// Returns a reference to this player's [`SubtitleManager`].
    #[must_use]
    pub fn subtitles(&self) -> &SubtitleManager {
        &self.subtitles
    }

    /// Returns a mutable reference to this player's [`SubtitleManager`].
    pub fn subtitles_mut(&mut self) -> &mut SubtitleManager {
        &mut self.subtitles
    }

    /// Returns the audio renditions associated with the currently selected HLS variant (if any).
    #[must_use]
    pub fn hls_audio_renditions(&self) -> Vec<HlsMediaRendition> {
        if let Some(ActiveManifest::HlsMaster { playlist, .. }) = &self.manifest {
            let rung = self
                .last_abr_decision
                .as_ref()
                .map(|d| d.rung_index)
                .unwrap_or(0);
            let sorted = playlist.variants_by_bandwidth();
            if let Some(variant) = sorted.get(rung) {
                return playlist
                    .audio_renditions_for(variant)
                    .into_iter()
                    .cloned()
                    .collect();
            }
        }
        Vec::new()
    }

    /// Returns cumulative rebuffer events for this player.
    #[must_use]
    pub fn total_rebuffer_events(&self) -> u64 {
        self.total_rebuffer_events
    }

    /// Returns cumulative MSE gap jumps performed for this player.
    #[must_use]
    pub fn total_gap_jumps(&self) -> u64 {
        self.total_gap_jumps
    }

    /// Returns cumulative seek operations performed on this player.
    #[must_use]
    pub fn total_seek_count(&self) -> u64 {
        self.total_seek_count
    }
}

fn variant_info_from_hls(index: usize, v: &HlsVariantStream) -> VariantInfo {
    VariantInfo {
        id: format!("hls-variant-{index}"),
        bandwidth_bps: v.bandwidth,
        width: v.resolution.map(|r| r.width),
        height: v.resolution.map(|r| r.height),
        frame_rate: v.frame_rate,
        codecs: if v.codecs.is_empty() {
            None
        } else {
            Some(v.codecs.join(","))
        },
        uri: Some(v.uri.clone()),
    }
}

fn hls_media_to_schedule(
    playlist: &HlsMediaPlaylist,
    max_segments: usize,
) -> Vec<SegmentScheduleEntry> {
    let mut t = 0.0f64;
    let mut out = Vec::with_capacity(playlist.segments.len().min(max_segments));
    for (i, seg) in playlist.segments.iter().take(max_segments).enumerate() {
        out.push(SegmentScheduleEntry {
            sequence_index: (playlist.media_sequence as usize).saturating_add(i),
            uri: seg.uri.clone(),
            start_time_secs: t,
            duration_secs: seg.duration,
            init_uri: seg.map.as_ref().map(|m| m.uri.clone()),
            is_discontinuity: seg.discontinuity,
        });
        t += seg.duration;
    }
    out
}

/// Telemetry snapshot for [`MediaPlaybackBridge`].
#[derive(Debug, Clone, PartialEq)]
pub struct MediaBridgeStats {
    pub player_count: usize,
    pub active_player_id: Option<u64>,
    pub active_lifecycle: PlaybackLifecycleState,
    pub active_source_kind: MediaSourceKind,
    pub active_current_time_secs: f64,
    pub active_duration_secs: Option<f64>,
    pub active_buffered_ahead_secs: f64,
    pub active_abr_bandwidth_bps: Option<u64>,
    pub total_abr_switches: u64,
    pub total_mse_bytes_appended: u64,
    pub total_mse_segments_appended: u64,
    pub total_subtitle_tracks: usize,
    pub total_cue_transitions: u64,
    pub audio_context_state: AudioContextState,
    pub audio_quantums_rendered: u64,
    pub audio_is_ducked: bool,
    pub pip_active: bool,
    pub media_session_actions_dispatched: u64,
}

/// **`I-09` Media Playback Bridge**: Coordinates multiple media players, HLS/DASH parsing,
/// hybrid EWMA+BOLA ABR switching, W3C MSE `MediaSource`/`SourceBuffer` tracking,
/// WebVTT/SRT/TTML subtitle cue lookup, Web Audio 128-frame DSP graph ticking, and
/// Android `MediaSession` + Picture-in-Picture state machine.
#[derive(Debug, Clone)]
pub struct MediaPlaybackBridge {
    config: MediaBridgeConfig,
    next_player_id: u64,
    players: BTreeMap<MediaPlayerId, MediaPlayerInstance>,
    active_player_id: Option<MediaPlayerId>,
    audio_dsp: WebAudioDspManager,
    media_session: AndroidMediaSessionBridge,
    wall_clock_secs: f64,
}

impl Default for MediaPlaybackBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaPlaybackBridge {
    /// Creates a new [`MediaPlaybackBridge`] with default mobile configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(MediaBridgeConfig::default())
    }

    /// Creates a new [`MediaPlaybackBridge`] with custom [`MediaBridgeConfig`].
    #[must_use]
    pub fn with_config(config: MediaBridgeConfig) -> Self {
        let audio_dsp = WebAudioDspManager::new(config.audio_sample_rate, config.ducking_gain);
        Self {
            config,
            next_player_id: 1,
            players: BTreeMap::new(),
            active_player_id: None,
            audio_dsp,
            media_session: AndroidMediaSessionBridge::new(),
            wall_clock_secs: 0.0,
        }
    }

    /// Creates a new media player instance and activates it if none is currently active.
    pub fn create_player(&mut self, label: impl Into<String>) -> MediaPlayerId {
        let id = MediaPlayerId(self.next_player_id);
        self.next_player_id = self.next_player_id.saturating_add(1);
        let player = MediaPlayerInstance::new(id, label.into(), &self.config);
        self.players.insert(id, player);
        if self.active_player_id.is_none() {
            self.active_player_id = Some(id);
        }
        id
    }

    /// Destroys a media player instance and reassigns the active player if needed.
    pub fn destroy_player(&mut self, id: MediaPlayerId) -> Result<(), BridgeError> {
        if self.players.remove(&id).is_none() {
            return Err(BridgeError::PlayerNotFound(id));
        }
        if self.active_player_id == Some(id) {
            self.active_player_id = self.players.keys().next().copied();
            self.sync_media_session_from_active();
        }
        Ok(())
    }

    /// Selects which player drives the Android `MediaSession`.
    pub fn set_active_player(&mut self, id: MediaPlayerId) -> Result<(), BridgeError> {
        if !self.players.contains_key(&id) {
            return Err(BridgeError::PlayerNotFound(id));
        }
        self.active_player_id = Some(id);
        self.sync_media_session_from_active();
        Ok(())
    }

    /// Returns the active [`MediaPlayerId`], if any.
    #[must_use]
    pub fn active_player_id(&self) -> Option<MediaPlayerId> {
        self.active_player_id
    }

    /// Returns an immutable reference to a player.
    #[must_use]
    pub fn player(&self, id: MediaPlayerId) -> Option<&MediaPlayerInstance> {
        self.players.get(&id)
    }

    /// Returns a mutable reference to a player.
    pub fn player_mut(&mut self, id: MediaPlayerId) -> Option<&mut MediaPlayerInstance> {
        self.players.get_mut(&id)
    }

    /// Returns a reference to the shared Web Audio DSP manager.
    #[must_use]
    pub fn audio_dsp(&self) -> &WebAudioDspManager {
        &self.audio_dsp
    }

    /// Returns a mutable reference to the shared Web Audio DSP manager.
    pub fn audio_dsp_mut(&mut self) -> &mut WebAudioDspManager {
        &mut self.audio_dsp
    }

    /// Returns a reference to the Android `MediaSession` & PiP bridge.
    #[must_use]
    pub fn media_session(&self) -> &AndroidMediaSessionBridge {
        &self.media_session
    }

    /// Returns a mutable reference to the Android `MediaSession` & PiP bridge.
    pub fn media_session_mut(&mut self) -> &mut AndroidMediaSessionBridge {
        &mut self.media_session
    }

    /// Parses and attaches an HLS M3U8 playlist to `player_id`.
    pub fn load_hls_manifest(
        &mut self,
        player_id: MediaPlayerId,
        m3u8_text: &str,
        base_uri: Option<&str>,
    ) -> Result<ManifestSummary, BridgeError> {
        let abr_cfg = self.config.abr_config.clone();
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        let summary = player.load_hls_manifest(m3u8_text, base_uri, abr_cfg)?;
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(summary)
    }

    /// Parses and attaches a DASH MPD manifest to `player_id`.
    pub fn load_dash_manifest(
        &mut self,
        player_id: MediaPlayerId,
        mpd_xml: &str,
    ) -> Result<ManifestSummary, BridgeError> {
        let abr_cfg = self.config.abr_config.clone();
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        let summary = player.load_dash_manifest(mpd_xml, abr_cfg)?;
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(summary)
    }

    /// Adds an MSE `SourceBuffer` to `player_id`.
    pub fn add_mse_source_buffer(
        &mut self,
        player_id: MediaPlayerId,
        mime_type: &str,
        label: Option<&str>,
    ) -> Result<usize, BridgeError> {
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        if player.source_kind == MediaSourceKind::None {
            player.source_kind = MediaSourceKind::DirectMse;
        }
        player.mse.add_source_buffer(mime_type, label)
    }

    /// Appends an MSE init or media segment into `player_id`'s `SourceBuffer`.
    pub fn append_mse_segment(
        &mut self,
        player_id: MediaPlayerId,
        buffer_index: usize,
        mime_hint: Option<&str>,
        data: &[u8],
    ) -> Result<usize, BridgeError> {
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        let frames = player.mse.append_segment(buffer_index, mime_hint, data)?;
        if player.lifecycle == PlaybackLifecycleState::Idle
            || player.lifecycle == PlaybackLifecycleState::Loading
        {
            player.lifecycle = PlaybackLifecycleState::Ready;
        }
        if player.lifecycle == PlaybackLifecycleState::Buffering
            && player.mse.buffered_ahead(player.current_time_secs)
                >= self.config.stall_buffer_threshold_secs
        {
            player.lifecycle = PlaybackLifecycleState::Playing;
        }
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(frames)
    }

    /// Reports a segment download and runs ABR selection for `player_id`.
    pub fn report_download_and_select_abr(
        &mut self,
        player_id: MediaPlayerId,
        bytes: u64,
        download_duration_secs: f64,
        explicit_buffer_secs: Option<f64>,
    ) -> Result<Option<AbrDecision>, BridgeError> {
        let now = self.wall_clock_secs;
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        player.report_segment_download(bytes, download_duration_secs);
        let buf = explicit_buffer_secs
            .unwrap_or_else(|| player.mse.buffered_ahead(player.current_time_secs));
        Ok(player.evaluate_abr(buf, now))
    }

    /// Loads a WebVTT, SRT, or TTML subtitle track into `player_id`.
    pub fn load_subtitle_track(
        &mut self,
        player_id: MediaPlayerId,
        id: impl Into<String>,
        kind: TextTrackKind,
        label: impl Into<String>,
        language: impl Into<String>,
        format: SubtitleFormat,
        payload: &str,
        make_showing: bool,
    ) -> Result<(usize, usize), BridgeError> {
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        player
            .subtitles
            .load_track(id, kind, label, language, format, payload, make_showing)
    }

    /// Queries currently active subtitle cues at `player_id`'s current playback timestamp.
    pub fn active_subtitles(
        &self,
        player_id: MediaPlayerId,
    ) -> Result<Vec<ActiveSubtitleCue>, BridgeError> {
        let player = self
            .players
            .get(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        Ok(player.subtitles.active_cues_at(player.current_time_secs))
    }

    /// Starts or resumes playback on `player_id`, updating `AudioContext` and `MediaSession`.
    pub fn play(&mut self, player_id: MediaPlayerId) -> Result<(), BridgeError> {
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        if player.lifecycle == PlaybackLifecycleState::Ended {
            player.current_time_secs = 0.0;
        }
        player.lifecycle = PlaybackLifecycleState::Playing;
        if self.audio_dsp.state() == AudioContextState::Suspended {
            let _ = self.audio_dsp.resume();
        }
        if self.active_player_id == Some(player_id) {
            self.media_session.set_audio_focus(AudioFocusState::Gain);
            self.sync_media_session_from_active();
        }
        Ok(())
    }

    /// Pauses playback on `player_id` and updates `MediaSession`.
    pub fn pause(&mut self, player_id: MediaPlayerId) -> Result<(), BridgeError> {
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        player.lifecycle = PlaybackLifecycleState::Paused;
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(())
    }

    /// Seeks `player_id` to `target_secs`, clamping to `[0, duration]` if duration is known.
    pub fn seek(
        &mut self,
        player_id: MediaPlayerId,
        target_secs: f64,
    ) -> Result<Vec<CueTransitionRecord>, BridgeError> {
        if !target_secs.is_finite() || target_secs < 0.0 {
            return Err(BridgeError::InvalidArgument(
                "seek target must be finite and non-negative".to_string(),
            ));
        }
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        let clamped = match player.duration_secs {
            Some(dur) if dur.is_finite() && dur >= 0.0 => target_secs.clamp(0.0, dur),
            _ => target_secs,
        };
        player.current_time_secs = clamped;
        player.total_seek_count = player.total_seek_count.saturating_add(1);
        player.mse.update_playback_time(clamped);
        let transitions = player.subtitles.update_time(clamped);
        if player.lifecycle == PlaybackLifecycleState::Ended {
            player.lifecycle = PlaybackLifecycleState::Paused;
        }
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(transitions)
    }

    /// Sets playback rate on `player_id` (clamped to `[0.25, 4.0]`).
    pub fn set_playback_rate(
        &mut self,
        player_id: MediaPlayerId,
        rate: f64,
    ) -> Result<(), BridgeError> {
        if !rate.is_finite() || rate <= 0.0 {
            return Err(BridgeError::InvalidArgument(
                "playback rate must be positive and finite".to_string(),
            ));
        }
        let player = self
            .players
            .get_mut(&player_id)
            .ok_or(BridgeError::PlayerNotFound(player_id))?;
        player.playback_rate = rate.clamp(0.25, 4.0);
        if self.active_player_id == Some(player_id) {
            self.sync_media_session_from_active();
        }
        Ok(())
    }

    /// Processes all queued Android `MediaSession` actions against the active player.
    pub fn process_pending_media_session_actions(&mut self) -> usize {
        let actions = self.media_session.drain_actions();
        let count = actions.len();
        let Some(active_id) = self.active_player_id else {
            return count;
        };
        for details in actions {
            match details.action {
                MediaSessionAction::Play => {
                    let _ = self.play(active_id);
                }
                MediaSessionAction::Pause | MediaSessionAction::Stop => {
                    let _ = self.pause(active_id);
                }
                MediaSessionAction::SeekForward => {
                    let offset = details.seek_offset.unwrap_or(10.0);
                    if let Some(cur) = self.players.get(&active_id).map(|p| p.current_time_secs) {
                        let _ = self.seek(active_id, cur + offset);
                    }
                }
                MediaSessionAction::SeekBackward => {
                    let offset = details.seek_offset.unwrap_or(10.0);
                    if let Some(cur) = self.players.get(&active_id).map(|p| p.current_time_secs) {
                        let _ = self.seek(active_id, (cur - offset).max(0.0));
                    }
                }
                MediaSessionAction::SeekTo => {
                    if let Some(t) = details.seek_time {
                        let _ = self.seek(active_id, t);
                    }
                }
                MediaSessionAction::NextTrack
                | MediaSessionAction::PreviousTrack
                | MediaSessionAction::SkipAd => {}
            }
        }
        count
    }

    /// Applies an Android AudioFocus change to the active player and Web Audio master bus.
    pub fn handle_audio_focus_change(&mut self, focus: AudioFocusState) {
        self.media_session.set_audio_focus(focus);
        match focus {
            AudioFocusState::Gain | AudioFocusState::GainTransient => {
                self.audio_dsp.set_ducked(false);
            }
            AudioFocusState::GainTransientMayDuck => {
                self.audio_dsp.set_ducked(true);
            }
            AudioFocusState::Loss | AudioFocusState::LossTransient => {
                self.audio_dsp.set_ducked(false);
                if let Some(id) = self.active_player_id {
                    let _ = self.pause(id);
                }
            }
            AudioFocusState::None => {}
        }
    }

    /// Advances all playing players by `dt_secs`, runs MSE gap-jump / stall checks, updates
    /// subtitle cues, ticks Web Audio DSP quantums, and syncs `MediaSession`.
    ///
    /// Returns all subtitle cue transitions emitted during this tick.
    pub fn tick(&mut self, dt_secs: f64) -> Result<Vec<CueTransitionRecord>, BridgeError> {
        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            return Ok(Vec::new());
        }
        self.wall_clock_secs += dt_secs;
        let _ = self.process_pending_media_session_actions();

        let mut all_transitions = Vec::new();
        let max_gap = self.config.max_gap_jump_secs;
        let stall_threshold = self.config.stall_buffer_threshold_secs;
        let now = self.wall_clock_secs;

        for player in self.players.values_mut() {
            if player.lifecycle != PlaybackLifecycleState::Playing {
                continue;
            }
            let next_time = player.current_time_secs + dt_secs * player.playback_rate;

            // If MSE buffers are attached, perform gap-jump and rebuffer stall checks.
            if player.mse.source_buffer_count() > 0 && player.mse.all_initialized() {
                let buffered_ahead = player.mse.buffered_ahead(next_time);
                if buffered_ahead < stall_threshold
                    && player.mse.ready_state() != MediaSourceReadyState::Ended
                {
                    if let Some(jump_target) = player.mse.gap_jump_target(next_time, max_gap) {
                        player.current_time_secs = jump_target;
                        player.total_gap_jumps = player.total_gap_jumps.saturating_add(1);
                    } else {
                        player.report_rebuffer(now);
                        continue;
                    }
                } else {
                    player.current_time_secs = next_time;
                }
            } else {
                player.current_time_secs = next_time;
            }

            // Clamp or loop at duration end.
            if let Some(dur) = player.duration_secs {
                if dur.is_finite() && player.current_time_secs >= dur {
                    if player.looping {
                        player.current_time_secs = 0.0;
                    } else {
                        player.current_time_secs = dur;
                        player.lifecycle = PlaybackLifecycleState::Ended;
                    }
                }
            }

            player.mse.update_playback_time(player.current_time_secs);
            let transitions = player.subtitles.update_time(player.current_time_secs);
            all_transitions.extend(transitions);
        }

        if self.audio_dsp.state() == AudioContextState::Running {
            let _ = self.audio_dsp.tick_duration(dt_secs)?;
        }

        self.sync_media_session_from_active();
        Ok(all_transitions)
    }

    /// Resets all players, Web Audio DSP graph, MediaSession, and PiP state on page navigation.
    pub fn on_navigation_reset(&mut self) {
        self.players.clear();
        self.active_player_id = None;
        self.audio_dsp =
            WebAudioDspManager::new(self.config.audio_sample_rate, self.config.ducking_gain);
        self.media_session = AndroidMediaSessionBridge::new();
        self.wall_clock_secs = 0.0;
    }

    /// Synchronizes the Android `MediaSession` state and position from the currently active player.
    pub fn sync_media_session_from_active(&mut self) {
        let Some(active_id) = self.active_player_id else {
            self.media_session
                .set_playback_state(MediaPlaybackState::None);
            return;
        };
        let Some(player) = self.players.get(&active_id) else {
            return;
        };
        self.media_session
            .set_playback_state(player.lifecycle.to_media_session_state());
        let dur = player
            .duration_secs
            .or_else(|| {
                let d = player.mse.duration();
                if d.is_finite() && d >= 0.0 {
                    Some(d)
                } else {
                    None
                }
            })
            .unwrap_or(player.current_time_secs.max(0.0));
        let _ = self.media_session.set_position_state(
            dur.max(player.current_time_secs),
            player.playback_rate,
            player.current_time_secs,
        );
    }

    /// Captures a comprehensive telemetry snapshot of the media subsystem.
    #[must_use]
    pub fn snapshot_stats(&self) -> MediaBridgeStats {
        let active = self
            .active_player_id
            .and_then(|id| self.players.get(&id));
        let total_abr_switches: u64 = self
            .players
            .values()
            .filter_map(|p| p.abr_stats())
            .map(|s| s.upswitches + s.downswitches + s.panic_downgrades)
            .sum();
        let total_mse_bytes_appended: u64 = self
            .players
            .values()
            .map(|p| p.mse.total_bytes_appended())
            .sum();
        let total_mse_segments_appended: u64 = self
            .players
            .values()
            .map(|p| p.mse.total_segments_appended())
            .sum();
        let total_subtitle_tracks: usize = self
            .players
            .values()
            .map(|p| p.subtitles.track_count())
            .sum();
        let total_cue_transitions: u64 = self
            .players
            .values()
            .map(|p| p.subtitles.total_cue_transitions())
            .sum();

        MediaBridgeStats {
            player_count: self.players.len(),
            active_player_id: self.active_player_id.map(|id| id.0),
            active_lifecycle: active
                .map(|p| p.lifecycle)
                .unwrap_or(PlaybackLifecycleState::Idle),
            active_source_kind: active.map(|p| p.source_kind).unwrap_or(MediaSourceKind::None),
            active_current_time_secs: active.map(|p| p.current_time_secs).unwrap_or(0.0),
            active_duration_secs: active.and_then(|p| p.duration_secs),
            active_buffered_ahead_secs: active
                .map(|p| p.mse.buffered_ahead(p.current_time_secs))
                .unwrap_or(0.0),
            active_abr_bandwidth_bps: active
                .and_then(|p| p.last_abr_decision())
                .map(|d| d.bandwidth_bps),
            total_abr_switches,
            total_mse_bytes_appended,
            total_mse_segments_appended,
            total_subtitle_tracks,
            total_cue_transitions,
            audio_context_state: self.audio_dsp.state(),
            audio_quantums_rendered: self.audio_dsp.total_quantums_rendered(),
            audio_is_ducked: self.audio_dsp.is_ducked(),
            pip_active: self.media_session.is_pip_active(),
            media_session_actions_dispatched: self.media_session.total_actions_dispatched(),
        }
    }
}

// ============================================================================
// Section 3: I-10 / K-02 AccessibilityBridge (AxTree, TalkBack JSON, Focus, Live Regions)
// ============================================================================

/// A queued ARIA live-region announcement ready for Android TalkBack `announceForAccessibility`.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveAnnouncement {
    pub sequence_id: u64,
    pub source_ax_node: Option<AxNodeId>,
    pub politeness: LivePoliteness,
    pub text: String,
    pub queued_at_secs: f64,
    pub atomic: bool,
}

impl LiveAnnouncement {
    /// Serializes this announcement to a compact JSON object for Android JNI.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut jb = JsonBuilder::with_capacity(192);
        self.write_json(&mut jb);
        jb.finish()
    }

    fn write_json(&self, jb: &mut JsonBuilder) {
        jb.begin_object();
        jb.field_u64("sequenceId", self.sequence_id);
        jb.field_opt_u64(
            "sourceAxNode",
            self.source_ax_node.map(|id| id.0 as u64),
        );
        jb.field_str("politeness", self.politeness.as_str());
        jb.field_str("text", &self.text);
        jb.field_f64("queuedAtSecs", self.queued_at_secs);
        jb.field_bool("atomic", self.atomic);
        jb.end_object();
    }
}

/// Priority queue for ARIA live-region announcements (`Assertive` preempts `Polite`).
#[derive(Debug, Clone)]
pub struct LiveRegionQueue {
    assertive: VecDeque<LiveAnnouncement>,
    polite: VecDeque<LiveAnnouncement>,
    next_sequence_id: u64,
    max_len: usize,
    dedup_window_secs: f64,
    last_polite_text: Option<(String, f64)>,
    total_enqueued: u64,
    total_drained: u64,
    total_dropped_dedup: u64,
    total_dropped_overflow: u64,
}

impl LiveRegionQueue {
    /// Creates a new live-region queue with a maximum combined length and polite dedup window.
    #[must_use]
    pub fn new(max_len: usize, dedup_window_secs: f64) -> Self {
        Self {
            assertive: VecDeque::new(),
            polite: VecDeque::new(),
            next_sequence_id: 1,
            max_len: max_len.max(1),
            dedup_window_secs: dedup_window_secs.max(0.0),
            last_polite_text: None,
            total_enqueued: 0,
            total_drained: 0,
            total_dropped_dedup: 0,
            total_dropped_overflow: 0,
        }
    }

    /// Enqueues a live-region announcement. Returns `Some(sequence_id)` if accepted,
    /// or `None` if `politeness == Off`, text is blank, or deduplicated.
    pub fn enqueue(
        &mut self,
        source_ax_node: Option<AxNodeId>,
        politeness: LivePoliteness,
        text: impl Into<String>,
        now_secs: f64,
        atomic: bool,
    ) -> Option<u64> {
        if politeness == LivePoliteness::Off {
            return None;
        }
        let cleaned = text.into().trim().to_string();
        if cleaned.is_empty() {
            return None;
        }

        if politeness == LivePoliteness::Polite {
            if let Some((prev_text, prev_time)) = &self.last_polite_text {
                if prev_text == &cleaned && (now_secs - *prev_time).abs() <= self.dedup_window_secs
                {
                    self.total_dropped_dedup = self.total_dropped_dedup.saturating_add(1);
                    return None;
                }
            }
            self.last_polite_text = Some((cleaned.clone(), now_secs));
        }

        // Enforce capacity cap: drop oldest polite first, then oldest assertive.
        while self.len() >= self.max_len {
            if self.polite.pop_front().is_some() || self.assertive.pop_front().is_some() {
                self.total_dropped_overflow = self.total_dropped_overflow.saturating_add(1);
            } else {
                break;
            }
        }

        let seq = self.next_sequence_id;
        self.next_sequence_id = self.next_sequence_id.saturating_add(1);
        let entry = LiveAnnouncement {
            sequence_id: seq,
            source_ax_node,
            politeness,
            text: cleaned,
            queued_at_secs: now_secs,
            atomic,
        };

        match politeness {
            LivePoliteness::Assertive => self.assertive.push_back(entry),
            LivePoliteness::Polite => self.polite.push_back(entry),
            LivePoliteness::Off => return None,
        }

        self.total_enqueued = self.total_enqueued.saturating_add(1);
        Some(seq)
    }

    /// Pops the highest-priority next announcement (`Assertive` before `Polite`).
    pub fn pop_next(&mut self) -> Option<LiveAnnouncement> {
        let item = self
            .assertive
            .pop_front()
            .or_else(|| self.polite.pop_front());
        if item.is_some() {
            self.total_drained = self.total_drained.saturating_add(1);
        }
        item
    }

    /// Peeks at the next announcement without removing it.
    #[must_use]
    pub fn peek_next(&self) -> Option<&LiveAnnouncement> {
        self.assertive.front().or_else(|| self.polite.front())
    }

    /// Drains all pending announcements in priority order (`Assertive` first, then `Polite`).
    pub fn drain_all(&mut self) -> Vec<LiveAnnouncement> {
        let mut out = Vec::with_capacity(self.len());
        while let Some(item) = self.pop_next() {
            out.push(item);
        }
        out
    }

    /// Drains all pending announcements and serializes them into a JSON array string.
    pub fn drain_as_json(&mut self) -> String {
        let items = self.drain_all();
        let mut jb = JsonBuilder::with_capacity(items.len() * 128 + 16);
        jb.begin_array();
        for item in &items {
            item.write_json(&mut jb);
        }
        jb.end_array();
        jb.finish()
    }

    /// Clears all pending announcements (e.g. on page navigation).
    pub fn clear(&mut self) {
        self.assertive.clear();
        self.polite.clear();
        self.last_polite_text = None;
    }

    /// Total pending announcements across both assertive and polite queues.
    #[must_use]
    pub fn len(&self) -> usize {
        self.assertive.len() + self.polite.len()
    }

    /// True if no announcements are pending.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.assertive.is_empty() && self.polite.is_empty()
    }

    /// True if at least one `Assertive` announcement is waiting.
    #[must_use]
    pub fn has_assertive_pending(&self) -> bool {
        !self.assertive.is_empty()
    }

    /// Number of pending assertive announcements.
    #[must_use]
    pub fn assertive_len(&self) -> usize {
        self.assertive.len()
    }

    /// Number of pending polite announcements.
    #[must_use]
    pub fn polite_len(&self) -> usize {
        self.polite.len()
    }

    /// Cumulative announcements accepted since creation.
    #[must_use]
    pub fn total_enqueued(&self) -> u64 {
        self.total_enqueued
    }

    /// Cumulative announcements popped/drained since creation.
    #[must_use]
    pub fn total_drained(&self) -> u64 {
        self.total_drained
    }

    /// Cumulative announcements dropped by polite deduplication.
    #[must_use]
    pub fn total_dropped_dedup(&self) -> u64 {
        self.total_dropped_dedup
    }

    /// Cumulative announcements evicted due to queue capacity.
    #[must_use]
    pub fn total_dropped_overflow(&self) -> u64 {
        self.total_dropped_overflow
    }
}

/// Direction for keyboard Tab or TalkBack linear/granular focus traversal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTraversalDirection {
    Forward,
    Backward,
}

/// TalkBack / screen-reader structural navigation granularity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationGranularity {
    /// Standard sequential Tab focusable order.
    Focusable,
    /// TalkBack reading order (all semantic leaf & interactive nodes).
    ReadingOrder,
    /// Headings (`h1`-`h6` / `role="heading"`).
    Heading,
    /// Specific heading level (`1..=6`).
    HeadingLevel(u32),
    /// WAI-ARIA landmarks (`main`, `navigation`, `banner`, `contentinfo`, etc.).
    Landmark,
    /// Hyperlinks (`role="link"`).
    Link,
    /// Form controls (buttons, inputs, checkboxes, selects, sliders, etc.).
    Control,
    /// Live regions (`aria-live="polite" | "assertive"`).
    LiveRegion,
}

/// Result of a focus traversal step.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusMoveResult {
    pub previous_ax_node: Option<AxNodeId>,
    pub new_ax_node: Option<AxNodeId>,
    pub dom_node: Option<DomNodeId>,
    pub role: Option<AriaRole>,
    pub accessible_name: String,
    pub wrapped: bool,
}

/// Result of an Explore-by-Touch accessibility hit-test at `(x, y)`.
#[derive(Debug, Clone, PartialEq)]
pub struct HitTestA11yResult {
    pub x: f32,
    pub y: f32,
    pub ax_node: Option<AxNodeId>,
    pub dom_node: Option<DomNodeId>,
    pub role: Option<AriaRole>,
    pub accessible_name: String,
    pub bounds: Option<AxRect>,
    pub interactive: bool,
    pub hit_chain_len: usize,
}

/// Incoming Android TalkBack `performAction(virtualViewId, action, arguments)` request.
#[derive(Debug, Clone, PartialEq)]
pub struct TalkBackActionRequest {
    pub target_ax_node: AxNodeId,
    pub action: AndroidAction,
    pub text_argument: Option<String>,
    pub granularity: Option<NavigationGranularity>,
}

/// Semantic outcome returned to the Android host / engine after executing a TalkBack action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TalkBackActionOutcome {
    /// Focus moved inside the accessibility tree.
    FocusUpdated(Option<AxNodeId>),
    /// Host should synthesize a click/activation on this DOM node.
    ActivateDomNode(DomNodeId),
    /// Host should scroll the container or viewport.
    ScrollRequested {
        target_dom_node: Option<DomNodeId>,
        forward: bool,
    },
    /// Host should set text value on an editable DOM control.
    SetTextRequested {
        target_dom_node: DomNodeId,
        text: String,
    },
    /// Host should toggle expand/collapse on a disclosure/combobox DOM node.
    ToggleExpandedRequested {
        target_dom_node: DomNodeId,
        expand: bool,
    },
    /// Action was valid and handled internally with no extra host side-effect.
    Handled,
    /// Action is not supported on the target node.
    Unsupported(String),
}

/// Full result of processing a [`TalkBackActionRequest`].
#[derive(Debug, Clone, PartialEq)]
pub struct TalkBackActionResult {
    pub succeeded: bool,
    pub target_ax_node: AxNodeId,
    pub action: AndroidAction,
    pub outcome: TalkBackActionOutcome,
}

/// Summary of an `AxTree` diff emitted after a DOM/layout rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TalkBackEventBatch {
    pub revision: u64,
    pub events: Vec<AxTreeEvent>,
    pub live_announcements_enqueued: usize,
}

/// Severity level for an accessibility audit finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yAuditSeverity {
    Error,
    Warning,
    Info,
}

impl A11yAuditSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// Individual accessibility audit issue detected on the current [`AxTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yAuditFinding {
    pub rule_id: &'static str,
    pub severity: A11yAuditSeverity,
    pub ax_node: AxNodeId,
    pub dom_node: Option<DomNodeId>,
    pub message: String,
}

/// Aggregate accessibility audit report for the current page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yAuditReport {
    pub total_nodes: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub findings: Vec<A11yAuditFinding>,
}

impl A11yAuditReport {
    /// Serializes the audit report to JSON for DevTools / JNI inspection.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut jb = JsonBuilder::with_capacity(self.findings.len() * 128 + 128);
        jb.begin_object();
        jb.field_usize("totalNodes", self.total_nodes);
        jb.field_usize("errorCount", self.error_count);
        jb.field_usize("warningCount", self.warning_count);
        jb.field_usize("infoCount", self.info_count);
        jb.begin_field_array("findings");
        for f in &self.findings {
            jb.begin_object();
            jb.field_str("ruleId", f.rule_id);
            jb.field_str("severity", f.severity.as_str());
            jb.field_u64("axNodeId", f.ax_node.0 as u64);
            jb.field_opt_u64("domNodeId", f.dom_node.map(|n| u64::from(n.raw())));
            jb.field_str("message", &f.message);
            jb.end_object();
        }
        jb.end_array();
        jb.end_object();
        jb.finish()
    }
}

/// Form validation result wired into TalkBack live announcements and focus recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValidationSummary {
    pub valid: bool,
    pub invalid_count: usize,
    pub first_invalid_dom_node: Option<DomNodeId>,
    pub first_invalid_ax_node: Option<AxNodeId>,
    pub announcement_text: Option<String>,
    pub report: FormValidationReport,
}

/// Telemetry snapshot for [`AccessibilityBridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yBridgeStats {
    pub talkback_enabled: bool,
    pub explore_by_touch_enabled: bool,
    pub tree_revision: u64,
    pub ax_node_count: usize,
    pub focusable_count: usize,
    pub heading_count: usize,
    pub landmark_count: usize,
    pub live_region_count: usize,
    pub accessibility_focus_id: Option<u32>,
    pub input_focus_id: Option<u32>,
    pub pending_live_announcements: usize,
    pub pending_assertive_announcements: usize,
    pub total_live_announcements_enqueued: u64,
    pub total_tree_rebuilds: u64,
    pub total_talkback_actions: u64,
    pub total_hit_tests: u64,
}

/// **`I-10` / `K-02` Accessibility (TalkBack) Bridge**:
/// Builds and incrementally diffs `nirvana_a11y::AxTree` from DOM + layout boxes, exports
/// Android TalkBack `AccessibilityNodeInfo` JSON snapshots, handles Tab/reading-order/granular
/// focus traversal and Explore-by-Touch hit-testing, and manages a priority ARIA live-region
/// announcement queue.
#[derive(Debug, Clone)]
pub struct AccessibilityBridge {
    config: A11yBridgeConfig,
    tree: Option<AxTree>,
    tree_revision: u64,
    viewport: Option<AxRect>,
    talkback_enabled: bool,
    explore_by_touch_enabled: bool,
    accessibility_focus: Option<AxNodeId>,
    input_focus: Option<AxNodeId>,
    live_queue: LiveRegionQueue,
    event_history: VecDeque<TalkBackEventBatch>,
    clock_secs: f64,
    total_tree_rebuilds: u64,
    total_talkback_actions: u64,
    total_hit_tests: u64,
}

impl Default for AccessibilityBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessibilityBridge {
    /// Creates a new [`AccessibilityBridge`] with default Android TalkBack settings.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(A11yBridgeConfig::default())
    }

    /// Creates a new [`AccessibilityBridge`] with custom [`A11yBridgeConfig`].
    #[must_use]
    pub fn with_config(config: A11yBridgeConfig) -> Self {
        let live_queue =
            LiveRegionQueue::new(config.max_live_queue_len, config.live_dedup_window_secs);
        Self {
            config,
            tree: None,
            tree_revision: 0,
            viewport: None,
            talkback_enabled: false,
            explore_by_touch_enabled: false,
            accessibility_focus: None,
            input_focus: None,
            live_queue,
            event_history: VecDeque::new(),
            clock_secs: 0.0,
            total_tree_rebuilds: 0,
            total_talkback_actions: 0,
            total_hit_tests: 0,
        }
    }

    /// Enables or disables TalkBack integration (mirrors Android `AccessibilityManager.isEnabled()`).
    pub fn set_talkback_enabled(&mut self, enabled: bool) {
        self.talkback_enabled = enabled;
    }

    /// Returns whether TalkBack is currently enabled.
    #[must_use]
    pub fn is_talkback_enabled(&self) -> bool {
        self.talkback_enabled
    }

    /// Enables or disables Android Explore-by-Touch mode.
    pub fn set_explore_by_touch_enabled(&mut self, enabled: bool) {
        self.explore_by_touch_enabled = enabled;
    }

    /// Returns whether Explore-by-Touch is enabled.
    #[must_use]
    pub fn is_explore_by_touch_enabled(&self) -> bool {
        self.explore_by_touch_enabled
    }

    /// Updates the viewport rectangle used for TalkBack `visibleToUser` calculations.
    pub fn set_viewport(&mut self, viewport: Option<AxRect>) {
        self.viewport = viewport;
    }

    /// Updates the Android package name embedded in exported `AccessibilityNodeInfo` objects.
    pub fn set_package_name(&mut self, package_name: impl Into<String>) {
        self.config.package_name = package_name.into();
    }

    /// Advances the internal bridge clock (used for live-region deduplication windows).
    pub fn advance_clock(&mut self, dt_secs: f64) {
        if dt_secs.is_finite() && dt_secs > 0.0 {
            self.clock_secs += dt_secs;
        }
    }

    /// Rebuilds the [`AxTree`] from `dom` and optional layout bounding boxes (`HashMap<DomNodeId, AxRect>`),
    /// diffs against the previous snapshot, and automatically enqueues any ARIA live-region announcements.
    pub fn rebuild_from_dom(
        &mut self,
        dom: &DomTree,
        layout_rects: Option<&HashMap<DomNodeId, AxRect>>,
        focused_dom_node: Option<DomNodeId>,
    ) -> TalkBackEventBatch {
        let options = AxTreeOptions {
            prune_generic_wrappers: self.config.prune_generic_wrappers,
            focused_dom_node,
            viewport: self.viewport,
            package_name: self.config.package_name.clone(),
        };

        let new_tree = AxTree::from_dom_with_options(dom, layout_rects, &options);
        self.apply_new_tree(new_tree)
    }

    /// Rebuilds the [`AxTree`] using `nirvana_core::geometry::Rect` layout boxes directly.
    pub fn rebuild_from_dom_and_core_rects(
        &mut self,
        dom: &DomTree,
        layout_rects: &HashMap<DomNodeId, Rect>,
        focused_dom_node: Option<DomNodeId>,
    ) -> TalkBackEventBatch {
        let converted: HashMap<DomNodeId, AxRect> = layout_rects
            .iter()
            .map(|(&id, &r)| (id, AxRect::from_core_rect(r)))
            .collect();
        self.rebuild_from_dom(dom, Some(&converted), focused_dom_node)
    }

    fn apply_new_tree(&mut self, new_tree: AxTree) -> TalkBackEventBatch {
        let events = match &self.tree {
            Some(old_tree) => diff_trees(old_tree, &new_tree),
            None => Vec::new(),
        };

        let mut announcements_enqueued = 0usize;
        for ev in &events {
            if let AxTreeEvent::LiveRegionAnnouncement {
                ax_node,
                politeness,
                text,
            } = ev
            {
                let atomic = new_tree
                    .get(*ax_node)
                    .map(|n| n.states.atomic)
                    .unwrap_or(false);
                if self
                    .live_queue
                    .enqueue(Some(*ax_node), *politeness, text.clone(), self.clock_secs, atomic)
                    .is_some()
                {
                    announcements_enqueued += 1;
                }
            }
        }

        // Preserve input focus from tree or validate existing accessibility focus.
        self.input_focus = new_tree.focused_node();
        if let Some(a11y_id) = self.accessibility_focus {
            if new_tree.get(a11y_id).is_none() {
                self.accessibility_focus = self.input_focus.or_else(|| Some(new_tree.root_id()));
            }
        } else if self.input_focus.is_some() {
            self.accessibility_focus = self.input_focus;
        }

        self.tree = Some(new_tree);
        self.tree_revision = self.tree_revision.saturating_add(1);
        self.total_tree_rebuilds = self.total_tree_rebuilds.saturating_add(1);

        let batch = TalkBackEventBatch {
            revision: self.tree_revision,
            events,
            live_announcements_enqueued: announcements_enqueued,
        };
        if self.event_history.len() >= self.config.max_event_history.max(1) {
            self.event_history.pop_front();
        }
        self.event_history.push_back(batch.clone());
        batch
    }

    /// Returns a reference to the current [`AxTree`], if built.
    #[must_use]
    pub fn tree(&self) -> Option<&AxTree> {
        self.tree.as_ref()
    }

    /// Returns the monotonic revision number of the current `AxTree`.
    #[must_use]
    pub fn tree_revision(&self) -> u64 {
        self.tree_revision
    }

    /// Returns the current TalkBack accessibility focus node ID.
    #[must_use]
    pub fn accessibility_focus(&self) -> Option<AxNodeId> {
        self.accessibility_focus
    }

    /// Returns the current keyboard/input focus node ID.
    #[must_use]
    pub fn input_focus(&self) -> Option<AxNodeId> {
        self.input_focus
    }

    /// Explicitly sets accessibility focus to `ax_node` (validating that it exists).
    pub fn set_accessibility_focus(&mut self, ax_node: Option<AxNodeId>) -> Result<(), BridgeError> {
        if let Some(id) = ax_node {
            let Some(tree) = &self.tree else {
                return Err(BridgeError::AxNodeNotFound(id));
            };
            if tree.get(id).is_none() {
                return Err(BridgeError::AxNodeNotFound(id));
            }
        }
        self.accessibility_focus = ax_node;
        Ok(())
    }

    /// Exports the entire accessibility tree as an Android TalkBack `AccessibilityNodeInfo` JSON array.
    #[must_use]
    pub fn export_talkback_json(&self) -> String {
        match &self.tree {
            Some(tree) => tree.export_talkback_json(&self.config.package_name),
            None => "[]".to_string(),
        }
    }

    /// Exports the entire accessibility tree as structured [`AndroidAccessibilityNodeInfo`] records.
    #[must_use]
    pub fn export_talkback_nodes(&self) -> Vec<AndroidAccessibilityNodeInfo> {
        match &self.tree {
            Some(tree) => tree.export_talkback_tree(&self.config.package_name),
            None => Vec::new(),
        }
    }

    /// Exports a single node's Android TalkBack `AccessibilityNodeInfo` JSON by `AxNodeId`.
    pub fn export_node_talkback_json(&self, ax_node: AxNodeId) -> Result<String, BridgeError> {
        let tree = self
            .tree
            .as_ref()
            .ok_or(BridgeError::AxNodeNotFound(ax_node))?;
        let info = tree
            .to_android_node_info(ax_node, &self.config.package_name)
            .ok_or(BridgeError::AxNodeNotFound(ax_node))?;
        Ok(info.to_json())
    }

    /// Exports a full TalkBack snapshot envelope containing revision, focus IDs, nodes, and pending
    /// live announcements (without draining the live queue).
    #[must_use]
    pub fn export_talkback_envelope_json(&self) -> String {
        let nodes_json = self.export_talkback_json();
        let mut jb = JsonBuilder::with_capacity(nodes_json.len() + 256);
        jb.begin_object();
        jb.field_str("packageName", &self.config.package_name);
        jb.field_u64("revision", self.tree_revision);
        jb.field_bool("talkbackEnabled", self.talkback_enabled);
        jb.field_bool("exploreByTouchEnabled", self.explore_by_touch_enabled);
        jb.field_opt_u64(
            "accessibilityFocusId",
            self.accessibility_focus.map(|id| id.0 as u64),
        );
        jb.field_opt_u64("inputFocusId", self.input_focus.map(|id| id.0 as u64));
        jb.field_usize("pendingLiveAnnouncements", self.live_queue.len());
        jb.field_raw_json("nodes", &nodes_json);
        jb.end_object();
        jb.finish()
    }

    /// Moves sequential keyboard Tab focus forward or backward and updates `input_focus` & `accessibility_focus`.
    pub fn move_focus(&mut self, direction: FocusTraversalDirection) -> FocusMoveResult {
        let previous = self.input_focus.or(self.accessibility_focus);
        let Some(tree) = &self.tree else {
            return FocusMoveResult {
                previous_ax_node: previous,
                new_ax_node: None,
                dom_node: None,
                role: None,
                accessible_name: String::new(),
                wrapped: false,
            };
        };

        let tab_order = tree.build_tab_order();
        let next = match direction {
            FocusTraversalDirection::Forward => tree.next_focusable(previous),
            FocusTraversalDirection::Backward => tree.prev_focusable(previous),
        };

        let wrapped = match (previous, next, tab_order.first(), tab_order.last()) {
            (Some(prev), Some(nxt), Some(&first), Some(&last)) => match direction {
                FocusTraversalDirection::Forward => prev == last && nxt == first,
                FocusTraversalDirection::Backward => prev == first && nxt == last,
            },
            _ => false,
        };

        if let Some(nxt) = next {
            self.input_focus = Some(nxt);
            self.accessibility_focus = Some(nxt);
        }

        let (dom_node, role, accessible_name) = next
            .and_then(|id| tree.get(id))
            .map(|n| (n.dom_node, Some(n.role), n.name.clone()))
            .unwrap_or((None, None, String::new()));

        FocusMoveResult {
            previous_ax_node: previous,
            new_ax_node: next,
            dom_node,
            role,
            accessible_name,
            wrapped,
        }
    }

    /// Moves TalkBack accessibility focus according to [`NavigationGranularity`] (reading order,
    /// headings, heading level, landmarks, links, form controls, live regions).
    pub fn move_by_granularity(
        &mut self,
        granularity: NavigationGranularity,
        direction: FocusTraversalDirection,
    ) -> FocusMoveResult {
        if granularity == NavigationGranularity::Focusable {
            return self.move_focus(direction);
        }

        let previous = self.accessibility_focus;
        let Some(tree) = &self.tree else {
            return FocusMoveResult {
                previous_ax_node: previous,
                new_ax_node: None,
                dom_node: None,
                role: None,
                accessible_name: String::new(),
                wrapped: false,
            };
        };

        if granularity == NavigationGranularity::ReadingOrder {
            let next = match direction {
                FocusTraversalDirection::Forward => tree.next_in_reading_order(previous),
                FocusTraversalDirection::Backward => tree.prev_in_reading_order(previous),
            };
            if let Some(nxt) = next {
                self.accessibility_focus = Some(nxt);
            }
            let (dom_node, role, accessible_name) = next
                .and_then(|id| tree.get(id))
                .map(|n| (n.dom_node, Some(n.role), n.name.clone()))
                .unwrap_or((None, None, String::new()));
            return FocusMoveResult {
                previous_ax_node: previous,
                new_ax_node: next,
                dom_node,
                role,
                accessible_name,
                wrapped: false,
            };
        }

        let candidates: Vec<AxNodeId> = match granularity {
            NavigationGranularity::Heading => tree.headings(),
            NavigationGranularity::HeadingLevel(lvl) => tree
                .headings()
                .into_iter()
                .filter(|&id| tree.get(id).and_then(|n| n.states.level) == Some(lvl))
                .collect(),
            NavigationGranularity::Landmark => tree.landmarks(),
            NavigationGranularity::Link => tree.find_by_role(AriaRole::Link),
            NavigationGranularity::Control => tree
                .subtree_preorder(tree.root_id())
                .into_iter()
                .filter(|&id| {
                    tree.get(id)
                        .map(|n| {
                            !n.states.hidden
                                && (n.is_interactive() || n.editable || n.is_checkable())
                                && n.role != AriaRole::Link
                        })
                        .unwrap_or(false)
                })
                .collect(),
            NavigationGranularity::LiveRegion => tree.live_regions(),
            NavigationGranularity::Focusable | NavigationGranularity::ReadingOrder => Vec::new(),
        };

        if candidates.is_empty() {
            return FocusMoveResult {
                previous_ax_node: previous,
                new_ax_node: None,
                dom_node: None,
                role: None,
                accessible_name: String::new(),
                wrapped: false,
            };
        }

        let (next, wrapped) = match previous.and_then(|p| candidates.iter().position(|&c| c == p)) {
            Some(pos) => match direction {
                FocusTraversalDirection::Forward => {
                    if pos + 1 < candidates.len() {
                        (candidates[pos + 1], false)
                    } else {
                        (candidates[0], true)
                    }
                }
                FocusTraversalDirection::Backward => {
                    if pos > 0 {
                        (candidates[pos - 1], false)
                    } else {
                        (candidates[candidates.len() - 1], true)
                    }
                }
            },
            None => match direction {
                FocusTraversalDirection::Forward => (candidates[0], false),
                FocusTraversalDirection::Backward => (candidates[candidates.len() - 1], false),
            },
        };

        self.accessibility_focus = Some(next);
        let (dom_node, role, accessible_name) = tree
            .get(next)
            .map(|n| (n.dom_node, Some(n.role), n.name.clone()))
            .unwrap_or((None, None, String::new()));

        FocusMoveResult {
            previous_ax_node: previous,
            new_ax_node: Some(next),
            dom_node,
            role,
            accessible_name,
            wrapped,
        }
    }

    /// Performs an Explore-by-Touch hit-test at CSS pixel coordinates `(x, y)` and optionally
    /// updates `accessibility_focus` to the deepest hit node.
    pub fn hit_test_touch(&mut self, x: f32, y: f32, update_focus: bool) -> HitTestA11yResult {
        self.total_hit_tests = self.total_hit_tests.saturating_add(1);
        let Some(tree) = &self.tree else {
            return HitTestA11yResult {
                x,
                y,
                ax_node: None,
                dom_node: None,
                role: None,
                accessible_name: String::new(),
                bounds: None,
                interactive: false,
                hit_chain_len: 0,
            };
        };

        let all_hits = tree.hit_test_all(x, y);
        let primary = tree.hit_test(x, y);
        if update_focus && primary.is_some() {
            self.accessibility_focus = primary;
        }

        match primary.and_then(|id| tree.get(id)) {
            Some(node) => HitTestA11yResult {
                x,
                y,
                ax_node: Some(node.id),
                dom_node: node.dom_node,
                role: Some(node.role),
                accessible_name: node.name.clone(),
                bounds: node.bounds,
                interactive: node.is_interactive(),
                hit_chain_len: all_hits.len(),
            },
            None => HitTestA11yResult {
                x,
                y,
                ax_node: None,
                dom_node: None,
                role: None,
                accessible_name: String::new(),
                bounds: None,
                interactive: false,
                hit_chain_len: all_hits.len(),
            },
        }
    }

    /// Processes an Android TalkBack `AccessibilityNodeProvider.performAction` request.
    pub fn perform_talkback_action(&mut self, req: TalkBackActionRequest) -> TalkBackActionResult {
        self.total_talkback_actions = self.total_talkback_actions.saturating_add(1);
        let Some(tree) = &self.tree else {
            return TalkBackActionResult {
                succeeded: false,
                target_ax_node: req.target_ax_node,
                action: req.action,
                outcome: TalkBackActionOutcome::Unsupported("accessibility tree not built".into()),
            };
        };

        let Some(node) = tree.get(req.target_ax_node).cloned() else {
            return TalkBackActionResult {
                succeeded: false,
                target_ax_node: req.target_ax_node,
                action: req.action,
                outcome: TalkBackActionOutcome::Unsupported(format!(
                    "node {} not found",
                    req.target_ax_node
                )),
            };
        };

        match req.action {
            AndroidAction::AccessibilityFocus => {
                self.accessibility_focus = Some(node.id);
                TalkBackActionResult {
                    succeeded: true,
                    target_ax_node: node.id,
                    action: req.action,
                    outcome: TalkBackActionOutcome::FocusUpdated(Some(node.id)),
                }
            }
            AndroidAction::ClearAccessibilityFocus => {
                if self.accessibility_focus == Some(node.id) {
                    self.accessibility_focus = None;
                }
                TalkBackActionResult {
                    succeeded: true,
                    target_ax_node: node.id,
                    action: req.action,
                    outcome: TalkBackActionOutcome::FocusUpdated(self.accessibility_focus),
                }
            }
            AndroidAction::Focus => {
                if node.focusable && !node.states.disabled {
                    self.input_focus = Some(node.id);
                    self.accessibility_focus = Some(node.id);
                    TalkBackActionResult {
                        succeeded: true,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::FocusUpdated(Some(node.id)),
                    }
                } else {
                    TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported("node is not focusable".into()),
                    }
                }
            }
            AndroidAction::ClearFocus => {
                if self.input_focus == Some(node.id) {
                    self.input_focus = None;
                }
                TalkBackActionResult {
                    succeeded: true,
                    target_ax_node: node.id,
                    action: req.action,
                    outcome: TalkBackActionOutcome::FocusUpdated(self.input_focus),
                }
            }
            AndroidAction::Click => {
                if node.states.disabled {
                    return TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported("node is disabled".into()),
                    };
                }
                match node.dom_node {
                    Some(dom_id) => TalkBackActionResult {
                        succeeded: true,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::ActivateDomNode(dom_id),
                    },
                    None => TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported(
                            "no backing DOM node for click".into(),
                        ),
                    },
                }
            }
            AndroidAction::ScrollForward | AndroidAction::ScrollBackward => {
                let forward = req.action == AndroidAction::ScrollForward;
                TalkBackActionResult {
                    succeeded: true,
                    target_ax_node: node.id,
                    action: req.action,
                    outcome: TalkBackActionOutcome::ScrollRequested {
                        target_dom_node: node.dom_node,
                        forward,
                    },
                }
            }
            AndroidAction::SetText => {
                if !node.editable || node.states.readonly || node.states.disabled {
                    return TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported("node is not editable".into()),
                    };
                }
                match (node.dom_node, req.text_argument) {
                    (Some(dom_id), Some(text)) => TalkBackActionResult {
                        succeeded: true,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::SetTextRequested {
                            target_dom_node: dom_id,
                            text,
                        },
                    },
                    _ => TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported(
                            "missing DOM node or text argument".into(),
                        ),
                    },
                }
            }
            AndroidAction::Expand | AndroidAction::Collapse => {
                let expand = req.action == AndroidAction::Expand;
                match node.dom_node {
                    Some(dom_id) => TalkBackActionResult {
                        succeeded: true,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::ToggleExpandedRequested {
                            target_dom_node: dom_id,
                            expand,
                        },
                    },
                    None => TalkBackActionResult {
                        succeeded: false,
                        target_ax_node: node.id,
                        action: req.action,
                        outcome: TalkBackActionOutcome::Unsupported(
                            "no backing DOM node for expand/collapse".into(),
                        ),
                    },
                }
            }
            AndroidAction::NextAtMovementGranularity
            | AndroidAction::PreviousAtMovementGranularity => {
                let dir = if req.action == AndroidAction::NextAtMovementGranularity {
                    FocusTraversalDirection::Forward
                } else {
                    FocusTraversalDirection::Backward
                };
                let gran = req.granularity.unwrap_or(NavigationGranularity::ReadingOrder);
                let moved = self.move_by_granularity(gran, dir);
                TalkBackActionResult {
                    succeeded: moved.new_ax_node.is_some(),
                    target_ax_node: node.id,
                    action: req.action,
                    outcome: TalkBackActionOutcome::FocusUpdated(moved.new_ax_node),
                }
            }
            _ => TalkBackActionResult {
                succeeded: true,
                target_ax_node: node.id,
                action: req.action,
                outcome: TalkBackActionOutcome::Handled,
            },
        }
    }

    /// Manually queues an ARIA live-region announcement (`Polite` or `Assertive`).
    pub fn announce_live_region(
        &mut self,
        source_ax_node: Option<AxNodeId>,
        politeness: LivePoliteness,
        text: impl Into<String>,
        atomic: bool,
    ) -> Option<u64> {
        self.live_queue
            .enqueue(source_ax_node, politeness, text, self.clock_secs, atomic)
    }

    /// Pops the next highest-priority live-region announcement (`Assertive` before `Polite`).
    pub fn pop_next_announcement(&mut self) -> Option<LiveAnnouncement> {
        self.live_queue.pop_next()
    }

    /// Drains all pending live-region announcements in priority order.
    pub fn drain_live_announcements(&mut self) -> Vec<LiveAnnouncement> {
        self.live_queue.drain_all()
    }

    /// Drains all pending live-region announcements formatted as a JSON array for Android JNI.
    pub fn drain_live_announcements_json(&mut self) -> String {
        self.live_queue.drain_as_json()
    }

    /// Returns a reference to the underlying [`LiveRegionQueue`].
    #[must_use]
    pub fn live_queue(&self) -> &LiveRegionQueue {
        &self.live_queue
    }

    /// Validates an HTML5 `<form>` via `nirvana_a11y::forms::validate_form`, announces any
    /// constraint violation as an `Assertive` TalkBack alert, and focuses the first invalid control.
    pub fn validate_form_and_announce(
        &mut self,
        dom: &DomTree,
        form_node: DomNodeId,
    ) -> FormValidationSummary {
        let report = validate_form(dom, form_node);
        let invalid_entries: Vec<_> = report
            .entries
            .iter()
            .filter(|e| !e.validity.valid())
            .collect();
        let invalid_count = invalid_entries.len();
        let first_invalid_dom_node = invalid_entries.first().map(|e| e.node);
        let first_invalid_ax_node = first_invalid_dom_node
            .and_then(|dom_id| self.tree.as_ref().and_then(|t| t.ax_for_dom(dom_id)));

        let announcement_text = if report.valid {
            None
        } else {
            let first_msg = invalid_entries
                .first()
                .map(|e| {
                    if e.name.is_empty() {
                        e.message.clone()
                    } else {
                        format!("{}: {}", e.name, e.message)
                    }
                })
                .unwrap_or_else(|| "Form contains invalid fields".to_string());
            let summary = if invalid_count == 1 {
                format!("Form error: {first_msg}")
            } else {
                format!("{invalid_count} form errors. First error: {first_msg}")
            };
            self.live_queue.enqueue(
                first_invalid_ax_node,
                LivePoliteness::Assertive,
                summary.clone(),
                self.clock_secs,
                true,
            );
            if let Some(ax_id) = first_invalid_ax_node {
                self.accessibility_focus = Some(ax_id);
                self.input_focus = Some(ax_id);
            }
            Some(summary)
        };

        FormValidationSummary {
            valid: report.valid,
            invalid_count,
            first_invalid_dom_node,
            first_invalid_ax_node,
            announcement_text,
            report,
        }
    }

    /// Runs a structural WCAG / Android accessibility audit over the current [`AxTree`].
    #[must_use]
    pub fn audit_current_tree(&self) -> A11yAuditReport {
        let Some(tree) = &self.tree else {
            return A11yAuditReport {
                total_nodes: 0,
                error_count: 0,
                warning_count: 0,
                info_count: 0,
                findings: Vec::new(),
            };
        };

        let mut findings = Vec::new();
        let mut main_landmarks = 0usize;
        let mut prev_heading_level: Option<u32> = None;
        let min_target = self.config.min_touch_target_px;

        for node in tree.nodes() {
            if node.states.hidden {
                continue;
            }

            // 1. Interactive controls must have an accessible name.
            if node.is_interactive() && node.name.trim().is_empty() {
                findings.push(A11yAuditFinding {
                    rule_id: "a11y-interactive-name",
                    severity: A11yAuditSeverity::Error,
                    ax_node: node.id,
                    dom_node: node.dom_node,
                    message: format!(
                        "Interactive {:?} element is missing an accessible name",
                        node.role
                    ),
                });
            }

            // 2. Images without alt text.
            if node.role == AriaRole::Img && node.name.trim().is_empty() {
                findings.push(A11yAuditFinding {
                    rule_id: "a11y-img-alt",
                    severity: A11yAuditSeverity::Error,
                    ax_node: node.id,
                    dom_node: node.dom_node,
                    message: "Image element is missing alternative text (alt / aria-label)".into(),
                });
            }

            // 3. Heading hierarchy skips (e.g. h1 -> h3).
            if node.is_heading() {
                if let Some(level) = node.states.level {
                    if let Some(prev) = prev_heading_level {
                        if level > prev + 1 {
                            findings.push(A11yAuditFinding {
                                rule_id: "a11y-heading-skip",
                                severity: A11yAuditSeverity::Warning,
                                ax_node: node.id,
                                dom_node: node.dom_node,
                                message: format!(
                                    "Heading level skipped from h{prev} to h{level}"
                                ),
                            });
                        }
                    }
                    prev_heading_level = Some(level);
                }
            }

            // 4. Touch target size check (Android Material / WCAG 2.2 AA: >= 48px).
            if node.is_interactive() {
                if let Some(bounds) = node.bounds {
                    if !bounds.is_empty()
                        && (bounds.width < min_target || bounds.height < min_target)
                    {
                        findings.push(A11yAuditFinding {
                            rule_id: "a11y-touch-target-size",
                            severity: A11yAuditSeverity::Warning,
                            ax_node: node.id,
                            dom_node: node.dom_node,
                            message: format!(
                                "Interactive target {:.0}x{:.0}px is smaller than recommended {:.0}x{:.0}px",
                                bounds.width, bounds.height, min_target, min_target
                            ),
                        });
                    }
                }
            }

            // 5. Multiple main landmarks.
            if node.role == AriaRole::Main {
                main_landmarks += 1;
                if main_landmarks > 1 {
                    findings.push(A11yAuditFinding {
                        rule_id: "a11y-multiple-main",
                        severity: A11yAuditSeverity::Warning,
                        ax_node: node.id,
                        dom_node: node.dom_node,
                        message: "Multiple visible <main> landmarks detected".into(),
                    });
                }
            }

            // 6. Invalid ARIA state surfaced for screen-reader diagnostics.
            if node.states.invalid != AriaInvalid::False {
                findings.push(A11yAuditFinding {
                    rule_id: "a11y-aria-invalid",
                    severity: A11yAuditSeverity::Info,
                    ax_node: node.id,
                    dom_node: node.dom_node,
                    message: format!(
                        "Control '{}' is currently marked aria-invalid",
                        node.name
                    ),
                });
            }
        }

        let error_count = findings
            .iter()
            .filter(|f| f.severity == A11yAuditSeverity::Error)
            .count();
        let warning_count = findings
            .iter()
            .filter(|f| f.severity == A11yAuditSeverity::Warning)
            .count();
        let info_count = findings
            .iter()
            .filter(|f| f.severity == A11yAuditSeverity::Info)
            .count();

        A11yAuditReport {
            total_nodes: tree.len(),
            error_count,
            warning_count,
            info_count,
            findings,
        }
    }

    /// Searches the current accessibility tree for nodes matching a case-insensitive name substring.
    #[must_use]
    pub fn find_nodes_by_name(&self, query: &str) -> Vec<&AxNode> {
        let Some(tree) = &self.tree else {
            return Vec::new();
        };
        tree.find_by_name(query)
            .into_iter()
            .filter_map(|id| tree.get(id))
            .collect()
    }

    /// Returns recent `AxTree` diff batches.
    #[must_use]
    pub fn recent_event_batches(&self) -> &VecDeque<TalkBackEventBatch> {
        &self.event_history
    }

    /// Resets the accessibility tree, focus pointers, live-region queue, and diff history on navigation.
    pub fn on_navigation_reset(&mut self) {
        self.tree = None;
        self.accessibility_focus = None;
        self.input_focus = None;
        self.live_queue.clear();
        self.event_history.clear();
    }

    /// Captures a telemetry snapshot of the accessibility subsystem.
    #[must_use]
    pub fn snapshot_stats(&self) -> A11yBridgeStats {
        let (ax_node_count, focusable_count, heading_count, landmark_count, live_region_count) =
            match &self.tree {
                Some(t) => (
                    t.len(),
                    t.focusable_nodes().len(),
                    t.headings().len(),
                    t.landmarks().len(),
                    t.live_regions().len(),
                ),
                None => (0, 0, 0, 0, 0),
            };

        A11yBridgeStats {
            talkback_enabled: self.talkback_enabled,
            explore_by_touch_enabled: self.explore_by_touch_enabled,
            tree_revision: self.tree_revision,
            ax_node_count,
            focusable_count,
            heading_count,
            landmark_count,
            live_region_count,
            accessibility_focus_id: self.accessibility_focus.map(|id| id.0),
            input_focus_id: self.input_focus.map(|id| id.0),
            pending_live_announcements: self.live_queue.len(),
            pending_assertive_announcements: self.live_queue.assertive_len(),
            total_live_announcements_enqueued: self.live_queue.total_enqueued(),
            total_tree_rebuilds: self.total_tree_rebuilds,
            total_talkback_actions: self.total_talkback_actions,
            total_hit_tests: self.total_hit_tests,
        }
    }
}

// ============================================================================
// Section 4: PrintPdfBridge (nirvana_pdf DisplayList -> PDF 1.7 & Android PrintDocumentAdapter)
// ============================================================================

/// Points per millimeter (`72 / 25.4`).
pub const PT_PER_MM: f32 = 72.0 / 25.4;

/// Points per inch (`72.0`).
pub const PT_PER_INCH: f32 = 72.0;

/// Paper size presets supported by [`PrintPdfBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PaperPreset {
    #[default]
    A4,
    Letter,
    Legal,
    A3,
    A5,
    CustomPt { width_pt: f32, height_pt: f32 },
    CustomMm { width_mm: f32, height_mm: f32 },
    CustomInches { width_in: f32, height_in: f32 },
}

impl PaperPreset {
    /// Converts this preset into a `nirvana_pdf::PageSize`.
    #[must_use]
    pub fn to_page_size(self) -> PageSize {
        match self {
            Self::A4 => PageSize::A4,
            Self::Letter => PageSize::Letter,
            Self::Legal => PageSize::Legal,
            Self::A3 => PageSize::A3,
            Self::A5 => PageSize::A5,
            Self::CustomPt {
                width_pt,
                height_pt,
            } => PageSize::Custom {
                width_pt,
                height_pt,
            },
            Self::CustomMm {
                width_mm,
                height_mm,
            } => PageSize::Custom {
                width_pt: width_mm * PT_PER_MM,
                height_pt: height_mm * PT_PER_MM,
            },
            Self::CustomInches {
                width_in,
                height_in,
            } => PageSize::Custom {
                width_pt: width_in * PT_PER_INCH,
                height_pt: height_in * PT_PER_INCH,
            },
        }
    }

    /// Stable label for Android print dialogs and JSON telemetry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A4 => "A4",
            Self::Letter => "Letter",
            Self::Legal => "Legal",
            Self::A3 => "A3",
            Self::A5 => "A5",
            Self::CustomPt { .. } => "CustomPt",
            Self::CustomMm { .. } => "CustomMm",
            Self::CustomInches { .. } => "CustomInches",
        }
    }
}

/// Page orientation for PDF export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrintOrientation {
    #[default]
    Portrait,
    Landscape,
}

impl PrintOrientation {
    #[must_use]
    pub const fn is_landscape(self) -> bool {
        matches!(self, Self::Landscape)
    }
}

/// Margin specification in PDF points with convenient millimeter and inch constructors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarginSpec {
    pub top_pt: f32,
    pub right_pt: f32,
    pub bottom_pt: f32,
    pub left_pt: f32,
}

impl Default for MarginSpec {
    fn default() -> Self {
        Self::uniform_pt(PageMargins::DEFAULT_PT)
    }
}

impl MarginSpec {
    /// Uniform margins on all four sides in PDF points.
    #[must_use]
    pub const fn uniform_pt(pt: f32) -> Self {
        Self {
            top_pt: pt,
            right_pt: pt,
            bottom_pt: pt,
            left_pt: pt,
        }
    }

    /// Uniform margins on all four sides in millimeters.
    #[must_use]
    pub fn uniform_mm(mm: f32) -> Self {
        Self::uniform_pt(mm * PT_PER_MM)
    }

    /// Uniform margins on all four sides in inches.
    #[must_use]
    pub fn uniform_inches(inches: f32) -> Self {
        Self::uniform_pt(inches * PT_PER_INCH)
    }

    /// Zero margins (full-bleed).
    #[must_use]
    pub const fn none() -> Self {
        Self::uniform_pt(0.0)
    }

    /// Converts into `nirvana_pdf::PageMargins`.
    #[must_use]
    pub const fn to_page_margins(self) -> PageMargins {
        PageMargins {
            top_pt: self.top_pt,
            right_pt: self.right_pt,
            bottom_pt: self.bottom_pt,
            left_pt: self.left_pt,
        }
    }
}

/// Optional page-range filter for print preview and job reporting.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PageRangeSpec {
    #[default]
    All,
    Range {
        start_1based: usize,
        end_1based: usize,
    },
    Explicit(Vec<usize>),
}

impl PageRangeSpec {
    /// Expands this spec against `total_pages` into sorted, deduplicated 1-based page numbers.
    pub fn resolve_pages(&self, total_pages: usize) -> Result<Vec<usize>, BridgeError> {
        if total_pages == 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::All => Ok((1..=total_pages).collect()),
            Self::Range {
                start_1based,
                end_1based,
            } => {
                if *start_1based == 0 || *end_1based < *start_1based {
                    return Err(BridgeError::InvalidArgument(format!(
                        "invalid page range {start_1based}..={end_1based}"
                    )));
                }
                let clamped_end = (*end_1based).min(total_pages);
                if *start_1based > clamped_end {
                    return Err(BridgeError::InvalidArgument(format!(
                        "page range start {start_1based} exceeds total pages {total_pages}"
                    )));
                }
                Ok((*start_1based..=clamped_end).collect())
            }
            Self::Explicit(pages) => {
                let mut valid: Vec<usize> = pages
                    .iter()
                    .copied()
                    .filter(|&p| p >= 1 && p <= total_pages)
                    .collect();
                if valid.is_empty() {
                    return Err(BridgeError::InvalidArgument(
                        "explicit page list contains no pages within document bounds".to_string(),
                    ));
                }
                valid.sort_unstable();
                valid.dedup();
                Ok(valid)
            }
        }
    }
}

/// Per-export configuration for [`PrintPdfBridge::export_page_to_pdf`].
#[derive(Debug, Clone, PartialEq)]
pub struct PrintDocumentConfig {
    pub paper: PaperPreset,
    pub orientation: PrintOrientation,
    pub margins: MarginSpec,
    /// Additional scale multiplier on top of `CSS_PX_TO_PDF_PT` (e.g. `1.0` = 100%, clamped `0.1..=4.0`).
    pub scale: f32,
    /// When true, renders opaque white page background (and background boxes).
    pub print_backgrounds: bool,
    /// Optional running header left template (supports `{title}`, `{url}`, `{date}`, `{page}`, `{pages}`).
    pub header_left: Option<String>,
    /// Optional running header right template.
    pub header_right: Option<String>,
    /// Optional running footer left template.
    pub footer_left: Option<String>,
    /// Optional running footer right template.
    pub footer_right: Option<String>,
    /// Enable/disable running headers & footers completely.
    pub show_header_footer: bool,
    /// Document title substituted for `{title}` and written into PDF `/Info /Title`.
    pub title: String,
    /// Document URL substituted for `{url}` and written into PDF `/Info /Subject`.
    pub url: String,
    /// Optional formatted date string substituted for `{date}`.
    pub date_label: String,
    /// Optional author written into PDF `/Info /Author`.
    pub author: String,
    /// Stream encoding/compression (`Flate` by default).
    pub encoding: StreamEncoding,
    /// Optional page range selection metadata.
    pub page_range: PageRangeSpec,
    /// Maximum pages allowed for this export.
    pub max_pages: usize,
}

impl Default for PrintDocumentConfig {
    fn default() -> Self {
        Self {
            paper: PaperPreset::A4,
            orientation: PrintOrientation::Portrait,
            margins: MarginSpec::default(),
            scale: 1.0,
            print_backgrounds: true,
            header_left: Some("{title}".to_string()),
            header_right: Some("{date}".to_string()),
            footer_left: Some("{url}".to_string()),
            footer_right: Some("Page {page} of {pages}".to_string()),
            show_header_footer: true,
            title: "Nirvana Page".to_string(),
            url: String::new(),
            date_label: String::new(),
            author: String::new(),
            encoding: StreamEncoding::Flate,
            page_range: PageRangeSpec::All,
            max_pages: 500,
        }
    }
}

impl PrintDocumentConfig {
    /// Convenience constructor for US Letter portrait export.
    #[must_use]
    pub fn letter() -> Self {
        Self {
            paper: PaperPreset::Letter,
            ..Self::default()
        }
    }

    /// Convenience constructor for ISO A4 portrait export.
    #[must_use]
    pub fn a4() -> Self {
        Self {
            paper: PaperPreset::A4,
            ..Self::default()
        }
    }

    /// Expands document-level template placeholders (`{title}`, `{url}`, `{date}`) while
    /// preserving `{page}` and `{pages}` for `nirvana_pdf`'s per-page renderer.
    fn expand_template(&self, template: &Option<String>) -> Option<String> {
        let raw = template.as_deref()?;
        let expanded = raw
            .replace("{title}", &self.title)
            .replace("{url}", &self.url)
            .replace("{date}", &self.date_label);
        let trimmed = expanded.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// Converts this bridge config into a `nirvana_pdf::PdfExportOptions`.
    #[must_use]
    pub fn to_pdf_export_options(&self, max_pages_cap: usize) -> PdfExportOptions {
        let header_footer = if self.show_header_footer {
            Some(HeaderFooterConfig {
                header_left: self.expand_template(&self.header_left),
                header_right: self.expand_template(&self.header_right),
                footer_left: self.expand_template(&self.footer_left),
                footer_right: self.expand_template(&self.footer_right),
                font: PdfFont::Helvetica,
                font_size_pt: 8.5,
                color: PdfColor::rgb(0.38, 0.42, 0.48),
            })
        } else {
            None
        };

        let metadata = PdfMetadata {
            title: self.title.clone(),
            author: self.author.clone(),
            subject: self.url.clone(),
            keywords: "NirvanaBrowser,Android,PrintToPDF".to_string(),
            creator: "Nirvana Browser Engine".to_string(),
            producer: "nirvana_pdf 1.7".to_string(),
        };

        PdfExportOptions {
            page_size: self.paper.to_page_size(),
            landscape: self.orientation.is_landscape(),
            margins: self.margins.to_page_margins(),
            scale: if self.scale.is_finite() {
                self.scale.clamp(0.1, 4.0)
            } else {
                1.0
            },
            background: if self.print_backgrounds {
                Some(PdfColor::WHITE)
            } else {
                None
            },
            header_footer,
            metadata,
            encoding: self.encoding,
            max_pages: self.max_pages.min(max_pages_cap).max(1),
        }
    }
}

/// Structured geometric page block for building printable `DisplayList`s without requiring
/// pre-loaded font faces (useful for synthetic reports, cards, wireframes, and test exports).
#[derive(Debug, Clone, PartialEq)]
pub enum PrintContentBlock {
    /// Filled rectangle with optional border.
    Box {
        x_px: f32,
        y_px: f32,
        width_px: f32,
        height_px: f32,
        fill: Rgba,
        border_color: Option<Rgba>,
        border_width_px: f32,
    },
    /// Rounded card container with fill and optional rounded border.
    Card {
        x_px: f32,
        y_px: f32,
        width_px: f32,
        height_px: f32,
        radius_px: f32,
        fill: Rgba,
        border_color: Option<Rgba>,
    },
    /// Horizontal rule / section divider.
    Divider {
        x_px: f32,
        y_px: f32,
        width_px: f32,
        thickness_px: f32,
        color: Rgba,
    },
}

/// Converts a slice of [`PrintContentBlock`]s into a `nirvana_gfx::DisplayList`.
#[must_use]
pub fn build_display_list_from_blocks(blocks: &[PrintContentBlock]) -> DisplayList {
    let mut commands = Vec::with_capacity(blocks.len() * 2);
    for block in blocks {
        match *block {
            PrintContentBlock::Box {
                x_px,
                y_px,
                width_px,
                height_px,
                fill,
                border_color,
                border_width_px,
            } => {
                let rect = Rect::new(x_px, y_px, width_px, height_px);
                commands.push(DisplayCommand::SolidColor { rect, color: fill });
                if let Some(bc) = border_color {
                    if border_width_px > 0.0 {
                        commands.push(DisplayCommand::Border {
                            rect,
                            widths: EdgeSizes {
                                top: border_width_px,
                                right: border_width_px,
                                bottom: border_width_px,
                                left: border_width_px,
                            },
                            color: bc,
                        });
                    }
                }
            }
            PrintContentBlock::Card {
                x_px,
                y_px,
                width_px,
                height_px,
                radius_px,
                fill,
                border_color,
            } => {
                let rect = Rect::new(x_px, y_px, width_px, height_px);
                commands.push(DisplayCommand::RoundedRect {
                    rect,
                    radius: radius_px,
                    color: fill,
                });
                if let Some(bc) = border_color {
                    commands.push(DisplayCommand::RoundedBorder {
                        rect,
                        radius: radius_px,
                        widths: EdgeSizes {
                            top: 1.0,
                            right: 1.0,
                            bottom: 1.0,
                            left: 1.0,
                        },
                        color: bc,
                    });
                }
            }
            PrintContentBlock::Divider {
                x_px,
                y_px,
                width_px,
                thickness_px,
                color,
            } => {
                commands.push(DisplayCommand::SolidColor {
                    rect: Rect::new(x_px, y_px, width_px, thickness_px.max(1.0)),
                    color,
                });
            }
        }
    }
    DisplayList { commands }
}

/// Pagination layout preview returned during Android `PrintDocumentAdapter.onLayout`.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintPaginationPreview {
    pub page_width_pt: f32,
    pub page_height_pt: f32,
    pub printable_width_pt: f32,
    pub printable_height_pt: f32,
    pub content_height_px: f32,
    pub estimated_page_count: usize,
    pub selected_pages: Vec<usize>,
}

/// Opaque handle identifying a print job managed by [`PrintPdfBridge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrintJobId(pub u64);

/// Lifecycle state of an Android `PrintDocumentAdapter` job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintJobState {
    Queued,
    LaidOut,
    Completed,
    Cancelled,
    Failed,
}

impl PrintJobState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::LaidOut => "laid_out",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// Persistent summary of a print job for history and Android UI status.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintJobRecord {
    pub id: PrintJobId,
    pub title: String,
    pub paper: PaperPreset,
    pub orientation: PrintOrientation,
    pub state: PrintJobState,
    pub page_count: usize,
    pub byte_size: usize,
    pub error_message: Option<String>,
}

/// Result of exporting a page to PDF 1.7 bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintExportResult {
    pub job_id: PrintJobId,
    pub pdf_bytes: Vec<u8>,
    pub stats: PdfExportStats,
    pub validation: Option<PdfValidationReport>,
    pub page_width_pt: f32,
    pub page_height_pt: f32,
    pub selected_pages: Vec<usize>,
}

/// Telemetry snapshot for [`PrintPdfBridge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintBridgeStats {
    pub active_jobs: usize,
    pub total_jobs_started: u64,
    pub total_jobs_completed: u64,
    pub total_jobs_cancelled: u64,
    pub total_jobs_failed: u64,
    pub total_pages_exported: u64,
    pub total_pdf_bytes_exported: u64,
    pub last_export_page_count: usize,
    pub last_export_byte_size: usize,
}

/// **Print-to-PDF Bridge**: Wires `nirvana_pdf` to export page `DisplayList`s or structured
/// content blocks into validated multi-page PDF 1.7 bytes with configurable paper size,
/// margins, scaling, headers/footers, and Android `PrintDocumentAdapter` job management.
#[derive(Debug, Clone)]
pub struct PrintPdfBridge {
    config: PrintBridgeConfig,
    next_job_id: u64,
    active_jobs: BTreeMap<PrintJobId, PrintJobRecord>,
    job_history: VecDeque<PrintJobRecord>,
    total_jobs_started: u64,
    total_jobs_completed: u64,
    total_jobs_cancelled: u64,
    total_jobs_failed: u64,
    total_pages_exported: u64,
    total_pdf_bytes_exported: u64,
    last_export_page_count: usize,
    last_export_byte_size: usize,
}

impl Default for PrintPdfBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl PrintPdfBridge {
    /// Creates a new [`PrintPdfBridge`] with default A4 / 0.5-inch margin settings.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(PrintBridgeConfig::default())
    }

    /// Creates a new [`PrintPdfBridge`] with custom [`PrintBridgeConfig`].
    #[must_use]
    pub fn with_config(config: PrintBridgeConfig) -> Self {
        Self {
            config,
            next_job_id: 1,
            active_jobs: BTreeMap::new(),
            job_history: VecDeque::new(),
            total_jobs_started: 0,
            total_jobs_completed: 0,
            total_jobs_cancelled: 0,
            total_jobs_failed: 0,
            total_pages_exported: 0,
            total_pdf_bytes_exported: 0,
            last_export_page_count: 0,
            last_export_byte_size: 0,
        }
    }

    /// Computes pagination preview metrics (`onLayout`) without rendering PDF streams.
    pub fn preview_layout_pagination(
        &self,
        display_list: &DisplayList,
        doc_config: &PrintDocumentConfig,
    ) -> Result<PrintPaginationPreview, BridgeError> {
        let opts = doc_config.to_pdf_export_options(self.config.max_pages_limit);
        let (page_w, page_h) = opts.page_size.dimensions_pt(opts.landscape);
        let printable_w = page_w - opts.margins.left_pt - opts.margins.right_pt;
        let printable_h = page_h - opts.margins.top_pt - opts.margins.bottom_pt;
        if printable_w <= 1.0 || printable_h <= 1.0 {
            return Err(BridgeError::InvalidArgument(
                "margins exceed available paper dimensions".to_string(),
            ));
        }

        let content_height_px = compute_display_list_height_px(display_list);
        let total_height_pt = content_height_px * CSS_PX_TO_PDF_PT * opts.scale;
        let raw_pages = if total_height_pt <= 0.0 {
            1usize
        } else {
            (total_height_pt / printable_h).ceil().max(1.0) as usize
        };
        let estimated_page_count = raw_pages.min(opts.max_pages);
        let selected_pages = doc_config.page_range.resolve_pages(estimated_page_count)?;

        Ok(PrintPaginationPreview {
            page_width_pt: page_w,
            page_height_pt: page_h,
            printable_width_pt: printable_w,
            printable_height_pt: printable_h,
            content_height_px,
            estimated_page_count,
            selected_pages,
        })
    }

    /// Starts an Android `PrintDocumentAdapter` job (`onStart`) and returns its [`PrintJobId`].
    pub fn begin_print_job(&mut self, doc_config: &PrintDocumentConfig) -> PrintJobId {
        let id = PrintJobId(self.next_job_id);
        self.next_job_id = self.next_job_id.saturating_add(1);
        self.total_jobs_started = self.total_jobs_started.saturating_add(1);
        let record = PrintJobRecord {
            id,
            title: doc_config.title.clone(),
            paper: doc_config.paper,
            orientation: doc_config.orientation,
            state: PrintJobState::Queued,
            page_count: 0,
            byte_size: 0,
            error_message: None,
        };
        self.active_jobs.insert(id, record);
        id
    }

    /// Runs the layout phase (`onLayout`) on an active print job.
    pub fn layout_print_job(
        &mut self,
        job_id: PrintJobId,
        display_list: &DisplayList,
        doc_config: &PrintDocumentConfig,
    ) -> Result<PrintPaginationPreview, BridgeError> {
        if !self.active_jobs.contains_key(&job_id) {
            return Err(BridgeError::PrintJobNotFound(job_id));
        }
        let preview = self.preview_layout_pagination(display_list, doc_config)?;
        if let Some(rec) = self.active_jobs.get_mut(&job_id) {
            rec.state = PrintJobState::LaidOut;
            rec.page_count = preview.estimated_page_count;
        }
        Ok(preview)
    }

    /// Cancels an active print job and archives it into job history.
    pub fn cancel_print_job(&mut self, job_id: PrintJobId) -> Result<(), BridgeError> {
        let mut rec = self
            .active_jobs
            .remove(&job_id)
            .ok_or(BridgeError::PrintJobNotFound(job_id))?;
        rec.state = PrintJobState::Cancelled;
        self.total_jobs_cancelled = self.total_jobs_cancelled.saturating_add(1);
        self.archive_job(rec);
        Ok(())
    }

    /// Writes a multi-page PDF 1.7 document for an existing print job (`onWrite`).
    pub fn write_print_job(
        &mut self,
        job_id: PrintJobId,
        display_list: &DisplayList,
        doc_config: &PrintDocumentConfig,
    ) -> Result<PrintExportResult, BridgeError> {
        if !self.active_jobs.contains_key(&job_id) {
            return Err(BridgeError::PrintJobNotFound(job_id));
        }
        let opts = doc_config.to_pdf_export_options(self.config.max_pages_limit);
        let (page_width_pt, page_height_pt) = opts.page_size.dimensions_pt(opts.landscape);

        let export_outcome = export_display_list_to_document(display_list, &opts);
        let (doc, stats) = match export_outcome {
            Ok(pair) => pair,
            Err(err) => {
                self.fail_job(job_id, err.to_string());
                return Err(BridgeError::Pdf(err));
            }
        };

        let selected_pages = match doc_config.page_range.resolve_pages(stats.page_count) {
            Ok(pages) => pages,
            Err(err) => {
                self.fail_job(job_id, err.to_string());
                return Err(err);
            }
        };

        let pdf_bytes = doc.to_bytes();
        if pdf_bytes.len() > self.config.max_output_bytes {
            let msg = format!(
                "exported PDF ({} bytes) exceeds configured limit ({} bytes)",
                pdf_bytes.len(),
                self.config.max_output_bytes
            );
            self.fail_job(job_id, msg.clone());
            return Err(BridgeError::InvalidState(msg));
        }

        let validation = if self.config.validate_output {
            match validate_pdf_structure(&pdf_bytes) {
                Ok(report) => Some(report),
                Err(err) => {
                    self.fail_job(job_id, err.to_string());
                    return Err(BridgeError::Pdf(err));
                }
            }
        } else {
            None
        };

        if let Some(mut rec) = self.active_jobs.remove(&job_id) {
            rec.state = PrintJobState::Completed;
            rec.page_count = stats.page_count;
            rec.byte_size = pdf_bytes.len();
            self.archive_job(rec);
        }

        self.total_jobs_completed = self.total_jobs_completed.saturating_add(1);
        self.total_pages_exported = self
            .total_pages_exported
            .saturating_add(stats.page_count as u64);
        self.total_pdf_bytes_exported = self
            .total_pdf_bytes_exported
            .saturating_add(pdf_bytes.len() as u64);
        self.last_export_page_count = stats.page_count;
        self.last_export_byte_size = pdf_bytes.len();

        Ok(PrintExportResult {
            job_id,
            pdf_bytes,
            stats,
            validation,
            page_width_pt,
            page_height_pt,
            selected_pages,
        })
    }

    /// One-shot convenience API: creates a print job, exports `display_list` to multi-page
    /// PDF 1.7 bytes using `doc_config`, validates the PDF structure, and returns the result.
    pub fn export_page_to_pdf(
        &mut self,
        display_list: &DisplayList,
        doc_config: &PrintDocumentConfig,
    ) -> Result<PrintExportResult, BridgeError> {
        let job_id = self.begin_print_job(doc_config);
        self.write_print_job(job_id, display_list, doc_config)
    }

    /// One-shot convenience API for exporting structured [`PrintContentBlock`]s to PDF 1.7 bytes.
    pub fn export_content_blocks_to_pdf(
        &mut self,
        blocks: &[PrintContentBlock],
        doc_config: &PrintDocumentConfig,
    ) -> Result<PrintExportResult, BridgeError> {
        let dl = build_display_list_from_blocks(blocks);
        self.export_page_to_pdf(&dl, doc_config)
    }

    /// Looks up a job record in either active jobs or archived job history.
    #[must_use]
    pub fn job_record(&self, job_id: PrintJobId) -> Option<&PrintJobRecord> {
        self.active_jobs
            .get(&job_id)
            .or_else(|| self.job_history.iter().find(|r| r.id == job_id))
    }

    /// Returns archived print job history.
    #[must_use]
    pub fn recent_jobs(&self) -> &VecDeque<PrintJobRecord> {
        &self.job_history
    }

    /// Cancels any in-flight print jobs on page navigation (preserving historical stats).
    pub fn on_navigation_reset(&mut self) {
        let active_ids: Vec<PrintJobId> = self.active_jobs.keys().copied().collect();
        for id in active_ids {
            let _ = self.cancel_print_job(id);
        }
    }

    /// Captures a telemetry snapshot of the Print-to-PDF subsystem.
    #[must_use]
    pub fn snapshot_stats(&self) -> PrintBridgeStats {
        PrintBridgeStats {
            active_jobs: self.active_jobs.len(),
            total_jobs_started: self.total_jobs_started,
            total_jobs_completed: self.total_jobs_completed,
            total_jobs_cancelled: self.total_jobs_cancelled,
            total_jobs_failed: self.total_jobs_failed,
            total_pages_exported: self.total_pages_exported,
            total_pdf_bytes_exported: self.total_pdf_bytes_exported,
            last_export_page_count: self.last_export_page_count,
            last_export_byte_size: self.last_export_byte_size,
        }
    }

    fn fail_job(&mut self, job_id: PrintJobId, reason: String) {
        if let Some(mut rec) = self.active_jobs.remove(&job_id) {
            rec.state = PrintJobState::Failed;
            rec.error_message = Some(reason);
            self.archive_job(rec);
        }
        self.total_jobs_failed = self.total_jobs_failed.saturating_add(1);
    }

    fn archive_job(&mut self, record: PrintJobRecord) {
        let cap = self.config.max_job_history.max(1);
        if self.job_history.len() >= cap {
            self.job_history.pop_front();
        }
        self.job_history.push_back(record);
    }
}

// ============================================================================
// Section 5: Unified MediaA11yPdfBridge Coordinator
// ============================================================================

/// Summary returned by [`MediaA11yPdfBridge::tick`].
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeTickReport {
    pub cue_transitions: Vec<CueTransitionRecord>,
    pub captions_forwarded_to_a11y: usize,
    pub audio_ducked_for_a11y: bool,
}

/// Combined telemetry snapshot returned by [`MediaA11yPdfBridge::snapshot_stats`].
#[derive(Debug, Clone, PartialEq)]
pub struct MediaA11yPdfStats {
    pub navigation_generation: u64,
    pub current_url: String,
    pub current_title: String,
    pub media: MediaBridgeStats,
    pub a11y: A11yBridgeStats,
    pub pdf: PrintBridgeStats,
    pub total_captions_forwarded_to_a11y: u64,
    pub audio_ducking_active_for_a11y: bool,
}

impl MediaA11yPdfStats {
    /// Serializes the unified stats snapshot into deterministic JSON for Android JNI / DevTools.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut jb = JsonBuilder::with_capacity(1024);
        jb.begin_object();
        jb.field_u64("navigationGeneration", self.navigation_generation);
        jb.field_str("currentUrl", &self.current_url);
        jb.field_str("currentTitle", &self.current_title);
        jb.field_u64(
            "totalCaptionsForwardedToA11y",
            self.total_captions_forwarded_to_a11y,
        );
        jb.field_bool("audioDuckingActiveForA11y", self.audio_ducking_active_for_a11y);

        jb.begin_field_object("media");
        jb.field_usize("playerCount", self.media.player_count);
        jb.field_opt_u64("activePlayerId", self.media.active_player_id);
        jb.field_str("activeLifecycle", self.media.active_lifecycle.as_str());
        jb.field_str("activeSourceKind", self.media.active_source_kind.as_str());
        jb.field_f64("activeCurrentTimeSecs", self.media.active_current_time_secs);
        jb.field_opt_f64("activeDurationSecs", self.media.active_duration_secs);
        jb.field_f64(
            "activeBufferedAheadSecs",
            self.media.active_buffered_ahead_secs,
        );
        jb.field_opt_u64("activeAbrBandwidthBps", self.media.active_abr_bandwidth_bps);
        jb.field_u64("totalAbrSwitches", self.media.total_abr_switches);
        jb.field_u64("totalMseBytesAppended", self.media.total_mse_bytes_appended);
        jb.field_u64(
            "totalMseSegmentsAppended",
            self.media.total_mse_segments_appended,
        );
        jb.field_usize("totalSubtitleTracks", self.media.total_subtitle_tracks);
        jb.field_u64("totalCueTransitions", self.media.total_cue_transitions);
        jb.field_u64("audioQuantumsRendered", self.media.audio_quantums_rendered);
        jb.field_bool("audioIsDucked", self.media.audio_is_ducked);
        jb.field_bool("pipActive", self.media.pip_active);
        jb.field_u64(
            "mediaSessionActionsDispatched",
            self.media.media_session_actions_dispatched,
        );
        jb.end_object();

        jb.begin_field_object("a11y");
        jb.field_bool("talkbackEnabled", self.a11y.talkback_enabled);
        jb.field_bool("exploreByTouchEnabled", self.a11y.explore_by_touch_enabled);
        jb.field_u64("treeRevision", self.a11y.tree_revision);
        jb.field_usize("axNodeCount", self.a11y.ax_node_count);
        jb.field_usize("focusableCount", self.a11y.focusable_count);
        jb.field_usize("headingCount", self.a11y.heading_count);
        jb.field_usize("landmarkCount", self.a11y.landmark_count);
        jb.field_usize("liveRegionCount", self.a11y.live_region_count);
        jb.field_opt_u64(
            "accessibilityFocusId",
            self.a11y.accessibility_focus_id.map(u64::from),
        );
        jb.field_opt_u64("inputFocusId", self.a11y.input_focus_id.map(u64::from));
        jb.field_usize(
            "pendingLiveAnnouncements",
            self.a11y.pending_live_announcements,
        );
        jb.field_usize(
            "pendingAssertiveAnnouncements",
            self.a11y.pending_assertive_announcements,
        );
        jb.field_u64(
            "totalLiveAnnouncementsEnqueued",
            self.a11y.total_live_announcements_enqueued,
        );
        jb.field_u64("totalTreeRebuilds", self.a11y.total_tree_rebuilds);
        jb.field_u64("totalTalkbackActions", self.a11y.total_talkback_actions);
        jb.field_u64("totalHitTests", self.a11y.total_hit_tests);
        jb.end_object();

        jb.begin_field_object("pdf");
        jb.field_usize("activeJobs", self.pdf.active_jobs);
        jb.field_u64("totalJobsStarted", self.pdf.total_jobs_started);
        jb.field_u64("totalJobsCompleted", self.pdf.total_jobs_completed);
        jb.field_u64("totalJobsCancelled", self.pdf.total_jobs_cancelled);
        jb.field_u64("totalJobsFailed", self.pdf.total_jobs_failed);
        jb.field_u64("totalPagesExported", self.pdf.total_pages_exported);
        jb.field_u64("totalPdfBytesExported", self.pdf.total_pdf_bytes_exported);
        jb.field_usize("lastExportPageCount", self.pdf.last_export_page_count);
        jb.field_usize("lastExportByteSize", self.pdf.last_export_byte_size);
        jb.end_object();

        jb.end_object();
        jb.finish()
    }
}

/// Unified coordinator embedding [`MediaPlaybackBridge`], [`AccessibilityBridge`], and
/// [`PrintPdfBridge`] for direct embedding inside `NirvanaEngine`.
#[derive(Debug, Clone)]
pub struct MediaA11yPdfBridge {
    config: BridgeConfig,
    pub media: MediaPlaybackBridge,
    pub a11y: AccessibilityBridge,
    pub pdf: PrintPdfBridge,
    current_url: String,
    current_title: String,
    navigation_generation: u64,
    total_captions_forwarded_to_a11y: u64,
    audio_ducked_for_a11y: bool,
}

impl Default for MediaA11yPdfBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaA11yPdfBridge {
    /// Creates a new unified [`MediaA11yPdfBridge`] with default mobile configuration.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(BridgeConfig::default())
    }

    /// Creates a new unified [`MediaA11yPdfBridge`] with custom [`BridgeConfig`].
    #[must_use]
    pub fn with_config(config: BridgeConfig) -> Self {
        let media = MediaPlaybackBridge::with_config(config.media.clone());
        let a11y = AccessibilityBridge::with_config(config.a11y.clone());
        let pdf = PrintPdfBridge::with_config(config.pdf.clone());
        Self {
            config,
            media,
            a11y,
            pdf,
            current_url: String::new(),
            current_title: String::new(),
            navigation_generation: 0,
            total_captions_forwarded_to_a11y: 0,
            audio_ducked_for_a11y: false,
        }
    }

    /// Resets per-document state across media, accessibility, and in-flight print jobs when
    /// navigating to a new page.
    pub fn on_navigation_reset(&mut self) {
        self.media.on_navigation_reset();
        self.a11y.on_navigation_reset();
        self.pdf.on_navigation_reset();
        self.current_url.clear();
        self.current_title.clear();
        self.audio_ducked_for_a11y = false;
        self.navigation_generation = self.navigation_generation.saturating_add(1);
    }

    /// Commits a new navigation target (`url`, `title`), resetting previous page state and
    /// updating default MediaSession & PDF document metadata.
    pub fn on_navigation_commit(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
    ) {
        self.on_navigation_reset();
        self.current_url = url.into();
        self.current_title = title.into();
    }

    /// Returns the current page URL tracked by this coordinator.
    #[must_use]
    pub fn current_url(&self) -> &str {
        &self.current_url
    }

    /// Returns the current page title tracked by this coordinator.
    #[must_use]
    pub fn current_title(&self) -> &str {
        &self.current_title
    }

    /// Returns the monotonic navigation generation counter.
    #[must_use]
    pub fn navigation_generation(&self) -> u64 {
        self.navigation_generation
    }

    /// Advances media playback, subtitle transitions, Web Audio DSP quantums, and
    /// cross-subsystem TalkBack coordination (caption forwarding + assertive audio ducking).
    pub fn tick(&mut self, dt_secs: f64) -> Result<BridgeTickReport, BridgeError> {
        self.a11y.advance_clock(dt_secs);
        let cue_transitions = self.media.tick(dt_secs)?;

        let mut captions_forwarded = 0usize;
        if self.config.forward_captions_to_a11y && self.a11y.is_talkback_enabled() {
            for tr in &cue_transitions {
                if tr.entered && !tr.plain_text.trim().is_empty() {
                    if self
                        .a11y
                        .announce_live_region(
                            None,
                            LivePoliteness::Polite,
                            tr.plain_text.clone(),
                            false,
                        )
                        .is_some()
                    {
                        captions_forwarded += 1;
                        self.total_captions_forwarded_to_a11y = self
                            .total_captions_forwarded_to_a11y
                            .saturating_add(1);
                    }
                }
            }
        }

        // Duck Web Audio while TalkBack has assertive announcements pending.
        let should_duck = self.config.duck_audio_for_a11y
            && self.a11y.is_talkback_enabled()
            && self.a11y.live_queue().has_assertive_pending();
        if should_duck != self.audio_ducked_for_a11y {
            self.audio_ducked_for_a11y = should_duck;
            self.media.audio_dsp_mut().set_ducked(should_duck);
        }

        Ok(BridgeTickReport {
            cue_transitions,
            captions_forwarded_to_a11y: captions_forwarded,
            audio_ducked_for_a11y: self.audio_ducked_for_a11y,
        })
    }

    /// Convenience helper that exports `display_list` to PDF 1.7, automatically filling
    /// `title` and `url` from the coordinator's current navigation context if blank.
    pub fn export_page_to_pdf(
        &mut self,
        display_list: &DisplayList,
        mut doc_config: PrintDocumentConfig,
    ) -> Result<PrintExportResult, BridgeError> {
        if doc_config.title.trim().is_empty() && !self.current_title.is_empty() {
            doc_config.title = self.current_title.clone();
        }
        if doc_config.url.trim().is_empty() && !self.current_url.is_empty() {
            doc_config.url = self.current_url.clone();
        }
        self.pdf.export_page_to_pdf(display_list, &doc_config)
    }

    /// Captures a unified telemetry snapshot across media, accessibility, and Print-to-PDF.
    #[must_use]
    pub fn snapshot_stats(&self) -> MediaA11yPdfStats {
        MediaA11yPdfStats {
            navigation_generation: self.navigation_generation,
            current_url: self.current_url.clone(),
            current_title: self.current_title.clone(),
            media: self.media.snapshot_stats(),
            a11y: self.a11y.snapshot_stats(),
            pdf: self.pdf.snapshot_stats(),
            total_captions_forwarded_to_a11y: self.total_captions_forwarded_to_a11y,
            audio_ducking_active_for_a11y: self.audio_ducked_for_a11y,
        }
    }

    /// Exports the unified coordinator telemetry snapshot as a JSON string for Android JNI.
    #[must_use]
    pub fn export_status_json(&self) -> String {
        self.snapshot_stats().to_json()
    }
}
