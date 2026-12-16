#![forbid(unsafe_code)]

//! Video Streaming Resilience, MSE Bounds/Quota Governor, HLS/DASH Retry/Failover,
//! ABR Rebuffer Hysteresis, Corrupt Container Scanner & Decoder Fallback Engine.
//!
//! Designed to eliminate real mobile playback crashes, OOM allocations, integer overflows,
//! thread-local switch-state races, mid-GOP eviction panics, hotlink/Referer blocks,
//! cellular bitrate ping-ponging, and malformed fMP4/WebM/H.264 stream crashes.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

use nirvana_url::Url;

// ============================================================================
// Section 0: Core Errors, Time Arithmetic & Bounded Diagnostic Telemetry
// ============================================================================

/// Default mobile MSE SourceBuffer memory quota (48 MiB).
pub const DEFAULT_MOBILE_MSE_QUOTA_BYTES: usize = 48 * 1024 * 1024;
/// Default safety margin behind the current playhead before back-buffer eviction (2.0 s).
pub const DEFAULT_BACK_BUFFER_SAFETY_US: i64 = 2_000_000;
/// Default minimum forward buffer protected ahead of the playhead during tail eviction (4.0 s).
pub const DEFAULT_MIN_FORWARD_BUFFER_US: i64 = 4_000_000;
/// Default high-watermark ratio (85%) triggering proactive GOP eviction.
pub const DEFAULT_QUOTA_HIGH_WATERMARK: f64 = 0.85;
/// Default low-watermark ratio (70%) targeted during eviction runs.
pub const DEFAULT_QUOTA_LOW_WATERMARK: f64 = 0.70;
/// Default maximum single-read chunk cap for JNI `nativeRead` (4 MiB).
pub const DEFAULT_MAX_SINGLE_READ_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum allocation guard for untrusted container lengths (16 MiB).
pub const DEFAULT_MAX_CONTAINER_ALLOC_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum ISO-BMFF / EBML container recursion depth.
pub const DEFAULT_MAX_CONTAINER_DEPTH: usize = 16;

/// Unified error type across the streaming resilience subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamingResilienceError {
    /// Negative or out-of-range byte offset or read length.
    InvalidBounds { context: &'static str, detail: String },
    /// Checked integer arithmetic overflowed.
    IntegerOverflow { operation: &'static str },
    /// Invalid or non-finite timestamp (NaN, Infinity, or out-of-range).
    InvalidTimestamp { context: &'static str, value_bits: u64 },
    /// Invalid reader or source identifier.
    InvalidIdentifier { context: &'static str, raw_value: i64 },
    /// Invalid configuration parameter.
    InvalidConfig(String),
    /// MSE SourceBuffer quota cannot be satisfied even after GOP-aligned eviction.
    QuotaExceeded { used: usize, incoming: usize, quota: usize },
    /// Requested reader handle was not found in the switch/session registry.
    UnknownReader { reader_id: u64 },
    /// No healthy CDN mirror endpoints remain available (all open circuit or excluded).
    NoHealthyMirrors { total_mirrors: usize },
    /// Segment URL could not be parsed or rewritten against mirror base URL.
    InvalidSegmentUrl { url: String, detail: String },
    /// Segment fetch exhausted all retry attempts or retry time budget.
    RetryExhausted { attempts: u32, detail: String },
    /// No ABR rungs remain available (empty ladder or all rungs blacklisted).
    NoViableAbrRung,
    /// Container payload is irreversibly corrupted or exceeds safety limits.
    CorruptContainer { format: &'static str, detail: String },
    /// All decoder fallback paths failed or were exhausted.
    DecoderFallbackExhausted { last_error_code: &'static str, detail: String },
}

impl fmt::Display for StreamingResilienceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBounds { context, detail } => {
                write!(f, "invalid bounds in {context}: {detail}")
            }
            Self::IntegerOverflow { operation } => {
                write!(f, "checked integer overflow during {operation}")
            }
            Self::InvalidTimestamp { context, value_bits } => {
                write!(
                    f,
                    "invalid timestamp in {context} (raw f64 bits 0x{value_bits:016x})"
                )
            }
            Self::InvalidIdentifier { context, raw_value } => {
                write!(f, "invalid identifier for {context}: {raw_value}")
            }
            Self::InvalidConfig(msg) => write!(f, "invalid resilience configuration: {msg}"),
            Self::QuotaExceeded { used, incoming, quota } => {
                write!(
                    f,
                    "MSE quota exceeded: used={used} + incoming={incoming} > quota={quota}"
                )
            }
            Self::UnknownReader { reader_id } => {
                write!(f, "unknown MSE reader id {reader_id}")
            }
            Self::NoHealthyMirrors { total_mirrors } => {
                write!(f, "no healthy mirrors available out of {total_mirrors}")
            }
            Self::InvalidSegmentUrl { url, detail } => {
                write!(f, "invalid segment URL '{url}': {detail}")
            }
            Self::RetryExhausted { attempts, detail } => {
                write!(f, "segment retries exhausted after {attempts} attempts: {detail}")
            }
            Self::NoViableAbrRung => write!(f, "no viable ABR rung available"),
            Self::CorruptContainer { format, detail } => {
                write!(f, "corrupt {format} container: {detail}")
            }
            Self::DecoderFallbackExhausted { last_error_code, detail } => {
                write!(
                    f,
                    "decoder fallback exhausted ({last_error_code}): {detail}"
                )
            }
        }
    }
}

impl std::error::Error for StreamingResilienceError {}

/// Convenience result alias for streaming resilience operations.
pub type ResilienceResult<T> = Result<T, StreamingResilienceError>;

/// Logical media track classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaTrackKind {
    Video,
    Audio,
    Text,
    Muxed,
}

impl MediaTrackKind {
    /// Returns a canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Text => "text",
            Self::Muxed => "muxed",
        }
    }
}

/// Codec family recognized for fallback planning and container inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainerCodecFamily {
    H264,
    H265,
    Vp9,
    Av1,
    Aac,
    Opus,
    Unknown,
}

impl ContainerCodecFamily {
    /// Infers codec family from an RFC 6381 or MIME codec string.
    #[must_use]
    pub fn from_codec_str(codec: &str) -> Self {
        let lower = codec.trim().to_ascii_lowercase();
        if lower.starts_with("avc1") || lower.starts_with("avc3") || lower.contains("h264") {
            Self::H264
        } else if lower.starts_with("hvc1")
            || lower.starts_with("hev1")
            || lower.contains("h265")
            || lower.contains("hevc")
        {
            Self::H265
        } else if lower.starts_with("vp09") || lower == "vp9" {
            Self::Vp9
        } else if lower.starts_with("av01") || lower == "av1" {
            Self::Av1
        } else if lower.starts_with("mp4a") || lower == "aac" {
            Self::Aac
        } else if lower == "opus" {
            Self::Opus
        } else {
            Self::Unknown
        }
    }

    /// Returns a canonical string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::H265 => "h265",
            Self::Vp9 => "vp9",
            Self::Av1 => "av1",
            Self::Aac => "aac",
            Self::Opus => "opus",
            Self::Unknown => "unknown",
        }
    }
}

/// Severity level for diagnostic events and container anomalies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResilienceSeverity {
    Info,
    Warning,
    Degraded,
    Critical,
}

impl ResilienceSeverity {
    /// Returns a canonical uppercase string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Degraded => "DEGRADED",
            Self::Critical => "CRITICAL",
        }
    }
}

/// A structured diagnostic telemetry record emitted by resilience subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEvent {
    pub timestamp_ms: u64,
    pub component: String,
    pub code: String,
    pub severity: ResilienceSeverity,
    pub message: String,
    pub attributes: Vec<(String, String)>,
}

impl DiagnosticEvent {
    /// Constructs a new diagnostic event.
    #[must_use]
    pub fn new(
        timestamp_ms: u64,
        component: impl Into<String>,
        code: impl Into<String>,
        severity: ResilienceSeverity,
        message: impl Into<String>,
    ) -> Self {
        Self {
            timestamp_ms,
            component: component.into(),
            code: code.into(),
            severity,
            message: message.into(),
            attributes: Vec::new(),
        }
    }

    /// Appends a structured key-value attribute to the event.
    #[must_use]
    pub fn with_attr(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.attributes.push((key.into(), val.into()));
        self
    }
}

/// Bounded ring buffer for diagnostic telemetry so mobile RAM stays capped.
#[derive(Debug, Clone)]
pub struct DiagnosticRingBuffer {
    capacity: usize,
    events: VecDeque<DiagnosticEvent>,
    total_recorded: u64,
    total_dropped: u64,
}

impl DiagnosticRingBuffer {
    /// Creates a ring buffer holding at most `capacity` recent events (minimum 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            events: VecDeque::with_capacity(cap.min(256)),
            total_recorded: 0,
            total_dropped: 0,
        }
    }

    /// Pushes an event, evicting the oldest event if at capacity.
    pub fn push(&mut self, event: DiagnosticEvent) {
        self.total_recorded = self.total_recorded.saturating_add(1);
        if self.events.len() >= self.capacity {
            self.events.pop_front();
            self.total_dropped = self.total_dropped.saturating_add(1);
        }
        self.events.push_back(event);
    }

    /// Returns the buffered events from oldest to newest.
    #[must_use]
    pub fn events(&self) -> &VecDeque<DiagnosticEvent> {
        &self.events
    }

    /// Returns total events recorded since creation.
    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    /// Returns total events evicted due to ring buffer cap.
    #[must_use]
    pub const fn total_dropped(&self) -> u64 {
        self.total_dropped
    }

    /// Returns the number of currently retained events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns true if no events are currently buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Clears buffered events while retaining cumulative counters.
    pub fn clear(&mut self) {
        self.events.clear();
    }
}

impl Default for DiagnosticRingBuffer {
    fn default() -> Self {
        Self::new(128)
    }
}

/// Converts seconds (`f64`) to microseconds (`i64`) with strict NaN/Inf and overflow guards.
pub fn secs_to_us_checked(context: &'static str, secs: f64) -> ResilienceResult<i64> {
    if !secs.is_finite() {
        return Err(StreamingResilienceError::InvalidTimestamp {
            context,
            value_bits: secs.to_bits(),
        });
    }
    let scaled = secs * 1_000_000.0;
    if !scaled.is_finite() || scaled < (i64::MIN as f64) || scaled > (i64::MAX as f64) {
        return Err(StreamingResilienceError::InvalidTimestamp {
            context,
            value_bits: secs.to_bits(),
        });
    }
    Ok(scaled.round() as i64)
}

/// Converts seconds (`f64`) to non-negative microseconds (`i64`), clamping negative finite values to 0.
pub fn secs_to_nonneg_us_clamped(context: &'static str, secs: f64) -> ResilienceResult<i64> {
    if !secs.is_finite() {
        return Err(StreamingResilienceError::InvalidTimestamp {
            context,
            value_bits: secs.to_bits(),
        });
    }
    if secs <= 0.0 {
        return Ok(0);
    }
    let max_secs = (i64::MAX as f64) / 1_000_000.0;
    if secs >= max_secs {
        return Ok(i64::MAX);
    }
    Ok((secs * 1_000_000.0).round() as i64)
}

/// Converts microseconds (`i64`) to seconds (`f64`).
#[must_use]
pub fn us_to_secs(us: i64) -> f64 {
    (us as f64) / 1_000_000.0
}

// ============================================================================
// Section 1: MSE Bounds Validation, Zero-Panic Stream Reader & Quota Governor
// ============================================================================

/// Validated byte span into a caller-owned buffer for MSE `nativeRead` / copy operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MseReadSpan {
    /// Validated start byte offset within the target buffer.
    pub offset: usize,
    /// Validated byte count to transfer (`0` when EOF or zero-length wait).
    pub len: usize,
    /// Total buffer capacity against which this span was validated.
    pub total_capacity: usize,
    /// True if the requested length was clamped down to fit buffer bounds or chunk cap.
    pub clamped: bool,
    /// True if `offset >= total_capacity` or no space remains.
    pub eof: bool,
}

impl MseReadSpan {
    /// Returns the exclusive end index (`offset + len`), guaranteed `<= total_capacity`.
    #[must_use]
    pub const fn end(&self) -> usize {
        self.offset + self.len
    }

    /// Returns true if zero bytes are covered by this span.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Safely returns an immutable slice of `buf` covering this span, verifying length at runtime.
    #[must_use]
    pub fn slice<'a>(&self, buf: &'a [u8]) -> Option<&'a [u8]> {
        let end = self.offset.checked_add(self.len)?;
        if end <= buf.len() {
            buf.get(self.offset..end)
        } else {
            None
        }
    }

    /// Safely returns a mutable slice of `buf` covering this span, verifying length at runtime.
    #[must_use]
    pub fn slice_mut<'a>(&self, buf: &'a mut [u8]) -> Option<&'a mut [u8]> {
        let end = self.offset.checked_add(self.len)?;
        if end <= buf.len() {
            buf.get_mut(self.offset..end)
        } else {
            None
        }
    }

    /// Safely copies `src` bytes into `dst` within this validated span, returning bytes copied.
    /// Never panics regardless of `src` or `dst` lengths.
    #[must_use]
    pub fn copy_from_slice_clamped(&self, dst: &mut [u8], src: &[u8]) -> usize {
        let Some(target) = self.slice_mut(dst) else {
            return 0;
        };
        let copy_len = target.len().min(src.len());
        if copy_len == 0 {
            return 0;
        }
        target[..copy_len].copy_from_slice(&src[..copy_len]);
        copy_len
    }
}

/// Validated parameters for `MseBridge.nativeOpenReader(id, track, time)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MseReaderOpenParams {
    pub source_id: u64,
    pub track_index: usize,
    pub start_time_secs: f64,
    pub start_time_us: i64,
    pub was_clamped: bool,
}

/// Validated parameters for `MseBridge.nativeRead(reader, buf, off, len)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MseReadRequest {
    pub reader_id: u64,
    pub span: MseReadSpan,
}

/// Bounds and sanity validator for JNI/MSE stream readers (`nativeOpenReader`, `nativeRead`, `nativeSeek`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MseStreamBoundsValidator {
    /// Maximum allowed track index to prevent pathological allocations or wraps.
    pub max_track_index: usize,
    /// Maximum single read chunk size in bytes.
    pub max_single_read_bytes: usize,
    /// Maximum allowed buffer capacity accepted from JNI callers.
    pub max_buffer_capacity: usize,
}

impl Default for MseStreamBoundsValidator {
    fn default() -> Self {
        Self {
            max_track_index: 256,
            max_single_read_bytes: DEFAULT_MAX_SINGLE_READ_BYTES,
            max_buffer_capacity: 64 * 1024 * 1024,
        }
    }
}

impl MseStreamBoundsValidator {
    /// Creates a validator with explicit limits.
    pub fn new(
        max_track_index: usize,
        max_single_read_bytes: usize,
        max_buffer_capacity: usize,
    ) -> ResilienceResult<Self> {
        if max_single_read_bytes == 0 || max_buffer_capacity == 0 {
            return Err(StreamingResilienceError::InvalidConfig(
                "max_single_read_bytes and max_buffer_capacity must be > 0".to_string(),
            ));
        }
        Ok(Self {
            max_track_index,
            max_single_read_bytes,
            max_buffer_capacity,
        })
    }

    /// Strictly validates `nativeOpenReader(id, track, time)` parameters, rejecting negative IDs,
    /// out-of-range tracks, negative timestamps, or non-finite floats.
    pub fn validate_open_params(
        &self,
        raw_source_id: i64,
        raw_track: i32,
        raw_time_secs: f64,
    ) -> ResilienceResult<MseReaderOpenParams> {
        if raw_source_id < 0 {
            return Err(StreamingResilienceError::InvalidIdentifier {
                context: "nativeOpenReader.source_id",
                raw_value: raw_source_id,
            });
        }
        if raw_track < 0 {
            return Err(StreamingResilienceError::InvalidIdentifier {
                context: "nativeOpenReader.track",
                raw_value: i64::from(raw_track),
            });
        }
        let track_index = raw_track as usize;
        if track_index > self.max_track_index {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeOpenReader.track",
                detail: format!("track {track_index} exceeds max {}", self.max_track_index),
            });
        }
        if !raw_time_secs.is_finite() || raw_time_secs < 0.0 {
            return Err(StreamingResilienceError::InvalidTimestamp {
                context: "nativeOpenReader.time",
                value_bits: raw_time_secs.to_bits(),
            });
        }
        let start_time_us = secs_to_nonneg_us_clamped("nativeOpenReader.time", raw_time_secs)?;
        Ok(MseReaderOpenParams {
            source_id: raw_source_id as u64,
            track_index,
            start_time_secs: raw_time_secs,
            start_time_us,
            was_clamped: false,
        })
    }

    /// Clamping variant of `nativeOpenReader` validation for resilient production bridges:
    /// clamps negative timestamps to `0.0`, rejects negative IDs/tracks and `NaN`/`Inf` cleanly.
    pub fn clamp_open_params(
        &self,
        raw_source_id: i64,
        raw_track: i32,
        raw_time_secs: f64,
    ) -> ResilienceResult<MseReaderOpenParams> {
        if raw_source_id < 0 {
            return Err(StreamingResilienceError::InvalidIdentifier {
                context: "nativeOpenReader.source_id",
                raw_value: raw_source_id,
            });
        }
        if raw_track < 0 {
            return Err(StreamingResilienceError::InvalidIdentifier {
                context: "nativeOpenReader.track",
                raw_value: i64::from(raw_track),
            });
        }
        let track_index = raw_track as usize;
        if track_index > self.max_track_index {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeOpenReader.track",
                detail: format!("track {track_index} exceeds max {}", self.max_track_index),
            });
        }
        if !raw_time_secs.is_finite() {
            return Err(StreamingResilienceError::InvalidTimestamp {
                context: "nativeOpenReader.time",
                value_bits: raw_time_secs.to_bits(),
            });
        }
        let was_clamped = raw_time_secs < 0.0;
        let clamped_secs = if was_clamped { 0.0 } else { raw_time_secs };
        let start_time_us = secs_to_nonneg_us_clamped("nativeOpenReader.time", clamped_secs)?;
        Ok(MseReaderOpenParams {
            source_id: raw_source_id as u64,
            track_index,
            start_time_secs: clamped_secs,
            start_time_us,
            was_clamped,
        })
    }

    /// Validates and clamps a byte read span for `nativeRead(reader, buf, off, len)`.
    ///
    /// Guards against:
    /// - `offset < 0`
    /// - `requested_len < 0`
    /// - `offset + requested_len` signed or unsigned integer overflow
    /// - `offset > buf_capacity` (EOF / out-of-bounds)
    /// - Oversized `buf_capacity` or `requested_len` exceeding `max_single_read_bytes`
    pub fn validate_read_span(
        &self,
        buf_capacity: usize,
        offset: i64,
        requested_len: i64,
    ) -> ResilienceResult<MseReadSpan> {
        if buf_capacity > self.max_buffer_capacity {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeRead.buf_capacity",
                detail: format!(
                    "buffer capacity {buf_capacity} exceeds max {}",
                    self.max_buffer_capacity
                ),
            });
        }
        if offset < 0 {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeRead.offset",
                detail: format!("negative offset {offset}"),
            });
        }
        if requested_len < 0 {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeRead.len",
                detail: format!("negative length {requested_len}"),
            });
        }

        if offset.checked_add(requested_len).is_none() {
            return Err(StreamingResilienceError::IntegerOverflow {
                operation: "nativeRead offset + len",
            });
        }
        let off_u64 = offset as u64;
        let len_u64 = requested_len as u64;

        let Ok(off_usize) = usize::try_from(off_u64) else {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeRead.offset",
                detail: format!("offset {off_u64} exceeds usize::MAX"),
            });
        };

        if off_usize > buf_capacity {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "nativeRead.offset",
                detail: format!("offset {off_usize} exceeds buffer capacity {buf_capacity}"),
            });
        }

        if off_usize == buf_capacity || requested_len == 0 {
            return Ok(MseReadSpan {
                offset: off_usize,
                len: 0,
                total_capacity: buf_capacity,
                clamped: false,
                eof: off_usize == buf_capacity,
            });
        }

        let available = buf_capacity - off_usize;
        let req_usize = usize::try_from(len_u64).unwrap_or(usize::MAX);
        let cap_limit = available.min(self.max_single_read_bytes);
        let effective_len = req_usize.min(cap_limit);
        let clamped = effective_len < req_usize;

        Ok(MseReadSpan {
            offset: off_usize,
            len: effective_len,
            total_capacity: buf_capacity,
            clamped,
            eof: false,
        })
    }

    /// Validates a full `nativeRead(reader, buf, off, len)` call, returning `MseReadRequest`.
    pub fn validate_read_request(
        &self,
        raw_reader_id: i64,
        buf_capacity: usize,
        offset: i64,
        requested_len: i64,
    ) -> ResilienceResult<MseReadRequest> {
        if raw_reader_id < 0 {
            return Err(StreamingResilienceError::InvalidIdentifier {
                context: "nativeRead.reader_id",
                raw_value: raw_reader_id,
            });
        }
        let span = self.validate_read_span(buf_capacity, offset, requested_len)?;
        Ok(MseReadRequest {
            reader_id: raw_reader_id as u64,
            span,
        })
    }

    /// Validates and clamps a seek target against optional media duration and seekable ranges.
    pub fn validate_seek_target_us(
        &self,
        raw_target_secs: f64,
        duration_secs: Option<f64>,
        seekable_ranges_us: &[(i64, i64)],
    ) -> ResilienceResult<i64> {
        if !raw_target_secs.is_finite() {
            return Err(StreamingResilienceError::InvalidTimestamp {
                context: "seek_target",
                value_bits: raw_target_secs.to_bits(),
            });
        }
        let mut target_us = secs_to_nonneg_us_clamped("seek_target", raw_target_secs)?;
        if let Some(dur) = duration_secs
            && dur.is_finite()
            && dur >= 0.0
        {
            let dur_us = secs_to_nonneg_us_clamped("seek_duration", dur)?;
            target_us = target_us.min(dur_us);
        }
        if seekable_ranges_us.is_empty() {
            return Ok(target_us);
        }

        // If inside any seekable range, return as-is; otherwise snap to nearest range boundary.
        let mut best_target = target_us;
        let mut best_dist = i64::MAX;
        for &(start, end) in seekable_ranges_us {
            let lo = start.min(end).max(0);
            let hi = start.max(end).max(0);
            if target_us >= lo && target_us <= hi {
                return Ok(target_us);
            }
            let clamped = target_us.clamp(lo, hi);
            let dist = target_us.abs_diff(clamped);
            let dist_i64 = i64::try_from(dist).unwrap_or(i64::MAX);
            if dist_i64 < best_dist {
                best_dist = dist_i64;
                best_target = clamped;
            }
        }
        Ok(best_target)
    }
}

/// Per-reader init-segment switch event replacing unsafe thread-local `LAST_SWITCH` state.
#[derive(Debug, Clone, PartialEq)]
pub struct MseSwitchEvent {
    pub reader_id: u64,
    pub switch_time_secs: f64,
    pub switch_time_us: i64,
    pub generation: u64,
    pub old_codec: Option<String>,
    pub new_codec: Option<String>,
    pub consumed: bool,
}

/// Thread-safe-by-design per-reader switch registry avoiding cross-thread `LAST_SWITCH` races.
#[derive(Debug, Clone, Default)]
pub struct MseSwitchStateRegistry {
    readers: HashMap<u64, MseSwitchEvent>,
    generation_counter: u64,
}

impl MseSwitchStateRegistry {
    /// Creates an empty per-reader switch registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an open reader handle.
    pub fn register_reader(&mut self, reader_id: u64) {
        self.readers.entry(reader_id).or_insert(MseSwitchEvent {
            reader_id,
            switch_time_secs: 0.0,
            switch_time_us: 0,
            generation: 0,
            old_codec: None,
            new_codec: None,
            consumed: true,
        });
    }

    /// Records an init-segment switch for `reader_id` with finite timestamp validation.
    pub fn record_switch(
        &mut self,
        reader_id: u64,
        switch_time_secs: f64,
        old_codec: Option<String>,
        new_codec: Option<String>,
    ) -> ResilienceResult<u64> {
        let switch_time_us =
            secs_to_nonneg_us_clamped("MseSwitchStateRegistry.switch_time", switch_time_secs)?;
        let clamped_secs = if switch_time_secs < 0.0 {
            0.0
        } else {
            switch_time_secs
        };
        self.generation_counter = self.generation_counter.saturating_add(1);
        let switch_gen = self.generation_counter;
        self.readers.insert(
            reader_id,
            MseSwitchEvent {
                reader_id,
                switch_time_secs: clamped_secs,
                switch_time_us,
                generation: switch_gen,
                old_codec,
                new_codec,
                consumed: false,
            },
        );
        Ok(switch_gen)
    }

    /// Consumes and returns the pending switch timestamp in seconds for `reader_id`.
    /// Returns `Ok(None)` if no unconsumed switch is pending.
    pub fn consume_switch_time(&mut self, reader_id: u64) -> ResilienceResult<Option<f64>> {
        let Some(entry) = self.readers.get_mut(&reader_id) else {
            return Err(StreamingResilienceError::UnknownReader { reader_id });
        };
        if entry.consumed {
            return Ok(None);
        }
        entry.consumed = true;
        Ok(Some(entry.switch_time_secs))
    }

    /// Peeks the latest switch event for `reader_id` without consuming it.
    #[must_use]
    pub fn peek_switch(&self, reader_id: u64) -> Option<&MseSwitchEvent> {
        self.readers.get(&reader_id)
    }

    /// Removes a closed reader from the registry.
    pub fn close_reader(&mut self, reader_id: u64) -> bool {
        self.readers.remove(&reader_id).is_some()
    }

    /// Returns the number of tracked readers.
    #[must_use]
    pub fn active_reader_count(&self) -> usize {
        self.readers.len()
    }
}

/// Configuration for `MseSourceQuotaGovernor` (mobile RAM-bounded SourceBuffer eviction).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MseQuotaConfig {
    /// Hard memory ceiling in bytes (default: 48 MiB on mobile).
    pub quota_bytes: usize,
    /// High watermark ratio (`0.0..=1.0`) above which proactive eviction triggers.
    pub high_watermark_ratio: f64,
    /// Low watermark ratio (`0.0..high_watermark_ratio`) targeted during eviction.
    pub low_watermark_ratio: f64,
    /// Safety margin strictly behind `current_playhead_us` protected from back-buffer eviction.
    pub back_buffer_safety_margin_us: i64,
    /// Minimum forward buffer ahead of `current_playhead_us` protected from tail eviction.
    pub min_forward_buffer_us: i64,
    /// Whether eviction must always delete complete keyframe-aligned GOPs.
    pub require_keyframe_aligned_eviction: bool,
}

impl Default for MseQuotaConfig {
    fn default() -> Self {
        Self::mobile_48mib()
    }
}

impl MseQuotaConfig {
    /// Standard 48 MiB mobile quota preset.
    #[must_use]
    pub const fn mobile_48mib() -> Self {
        Self {
            quota_bytes: DEFAULT_MOBILE_MSE_QUOTA_BYTES,
            high_watermark_ratio: DEFAULT_QUOTA_HIGH_WATERMARK,
            low_watermark_ratio: DEFAULT_QUOTA_LOW_WATERMARK,
            back_buffer_safety_margin_us: DEFAULT_BACK_BUFFER_SAFETY_US,
            min_forward_buffer_us: DEFAULT_MIN_FORWARD_BUFFER_US,
            require_keyframe_aligned_eviction: true,
        }
    }

    /// Tight 24 MiB low-RAM Android Go / 2 GiB device preset.
    #[must_use]
    pub const fn mobile_low_ram_24mib() -> Self {
        Self {
            quota_bytes: 24 * 1024 * 1024,
            high_watermark_ratio: 0.80,
            low_watermark_ratio: 0.60,
            back_buffer_safety_margin_us: 1_500_000,
            min_forward_buffer_us: 3_000_000,
            require_keyframe_aligned_eviction: true,
        }
    }

    /// Audio-only 8 MiB preset.
    #[must_use]
    pub const fn audio_only_8mib() -> Self {
        Self {
            quota_bytes: 8 * 1024 * 1024,
            high_watermark_ratio: 0.85,
            low_watermark_ratio: 0.65,
            back_buffer_safety_margin_us: 2_000_000,
            min_forward_buffer_us: 4_000_000,
            require_keyframe_aligned_eviction: true,
        }
    }

    /// Validates quota invariants.
    pub fn validate(&self) -> ResilienceResult<()> {
        if self.quota_bytes == 0 {
            return Err(StreamingResilienceError::InvalidConfig(
                "quota_bytes must be > 0".to_string(),
            ));
        }
        if !self.high_watermark_ratio.is_finite()
            || !self.low_watermark_ratio.is_finite()
            || self.low_watermark_ratio <= 0.0
            || self.low_watermark_ratio >= self.high_watermark_ratio
            || self.high_watermark_ratio > 1.0
        {
            return Err(StreamingResilienceError::InvalidConfig(
                "watermarks must satisfy 0 < low < high <= 1.0".to_string(),
            ));
        }
        if self.back_buffer_safety_margin_us < 0 || self.min_forward_buffer_us < 0 {
            return Err(StreamingResilienceError::InvalidConfig(
                "buffer margins must be non-negative".to_string(),
            ));
        }
        Ok(())
    }

    /// High watermark in bytes.
    #[must_use]
    pub fn high_watermark_bytes(&self) -> usize {
        ((self.quota_bytes as f64) * self.high_watermark_ratio).floor() as usize
    }

    /// Low watermark in bytes.
    #[must_use]
    pub fn low_watermark_bytes(&self) -> usize {
        ((self.quota_bytes as f64) * self.low_watermark_ratio).floor() as usize
    }
}

/// Metadata for a single coded media frame tracked by the MSE quota governor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodedFrameRecord {
    pub frame_id: u64,
    pub track_id: u32,
    pub pts_us: i64,
    pub dts_us: i64,
    pub duration_us: i64,
    pub byte_size: usize,
    pub is_keyframe: bool,
    pub init_segment_id: u32,
}

impl CodedFrameRecord {
    /// End presentation timestamp (`pts_us + duration_us.max(0)`).
    #[must_use]
    pub const fn end_pts_us(&self) -> i64 {
        self.pts_us.saturating_add(if self.duration_us > 0 {
            self.duration_us
        } else {
            0
        })
    }
}

/// Eviction phase indicating where a GOP was reclaimed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EvictionPhase {
    /// Safe back-buffer GOP strictly ending before `playhead_us - safety_margin`.
    BackBuffer,
    /// Forward tail GOP strictly starting after `playhead_us + min_forward_buffer`.
    ForwardTail,
}

/// A single keyframe-aligned GOP eviction action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionRange {
    pub gop_id: u64,
    pub start_pts_us: i64,
    pub end_pts_us: i64,
    pub bytes_freed: usize,
    pub frames_removed: usize,
    pub phase: EvictionPhase,
}

/// Summary of an active GOP group in the governor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GopGroupSummary {
    pub gop_id: u64,
    pub track_id: u32,
    pub start_pts_us: i64,
    pub end_pts_us: i64,
    pub start_dts_us: i64,
    pub frame_count: usize,
    pub total_bytes: usize,
    pub starts_with_keyframe: bool,
}

#[derive(Debug, Clone)]
struct GopBucket {
    gop_id: u64,
    track_id: u32,
    start_pts_us: i64,
    end_pts_us: i64,
    start_dts_us: i64,
    total_bytes: usize,
    starts_with_keyframe: bool,
    frames: Vec<CodedFrameRecord>,
}

impl GopBucket {
    fn from_first_frame(gop_id: u64, frame: CodedFrameRecord) -> Self {
        let end_pts = frame.end_pts_us();
        Self {
            gop_id,
            track_id: frame.track_id,
            start_pts_us: frame.pts_us,
            end_pts_us: end_pts,
            start_dts_us: frame.dts_us,
            total_bytes: frame.byte_size,
            starts_with_keyframe: frame.is_keyframe,
            frames: vec![frame],
        }
    }

    fn push_frame(&mut self, frame: CodedFrameRecord) {
        self.start_pts_us = self.start_pts_us.min(frame.pts_us);
        self.end_pts_us = self.end_pts_us.max(frame.end_pts_us());
        self.start_dts_us = self.start_dts_us.min(frame.dts_us);
        self.total_bytes = self.total_bytes.saturating_add(frame.byte_size);
        self.frames.push(frame);
    }

    fn summary(&self) -> GopGroupSummary {
        GopGroupSummary {
            gop_id: self.gop_id,
            track_id: self.track_id,
            start_pts_us: self.start_pts_us,
            end_pts_us: self.end_pts_us,
            start_dts_us: self.start_dts_us,
            frame_count: self.frames.len(),
            total_bytes: self.total_bytes,
            starts_with_keyframe: self.starts_with_keyframe,
        }
    }
}

/// Plan produced by `MseSourceQuotaGovernor::plan_eviction` prior to committing removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodedFrameEvictionPlan {
    pub evictions: Vec<EvictionRange>,
    pub total_bytes_to_free: usize,
    pub total_frames_to_remove: usize,
    pub used_bytes_before: usize,
    pub incoming_bytes: usize,
    pub projected_remaining_bytes: usize,
    pub satisfies_low_watermark: bool,
    pub requires_quota_exceeded_error: bool,
    pub preserved_playhead_gop: Option<u64>,
}

impl CodedFrameEvictionPlan {
    /// Returns true if no eviction actions are required.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.evictions.is_empty() && !self.requires_quota_exceeded_error
    }
}

/// Cumulative quota telemetry metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MseQuotaMetrics {
    pub current_used_bytes: usize,
    pub peak_used_bytes: usize,
    pub current_frame_count: usize,
    pub current_gop_count: usize,
    pub total_appended_bytes: u64,
    pub total_evicted_bytes: u64,
    pub total_evicted_gops: u64,
    pub back_buffer_eviction_gops: u64,
    pub forward_tail_eviction_gops: u64,
    pub eviction_runs: u64,
    pub quota_rejections: u64,
}

/// Keyframe-aligned mobile RAM governor for MSE SourceBuffers.
///
/// Enforces a hard byte quota (default 48 MiB) with proactive back-buffer and forward-tail
/// GOP eviction so ExoPlayer/MediaCodec never crashes with missing IDR reference frames
/// or OOMs on mobile devices.
#[derive(Debug, Clone)]
pub struct MseSourceQuotaGovernor {
    config: MseQuotaConfig,
    gops: BTreeMap<u64, GopBucket>,
    active_gop_by_track: HashMap<u32, u64>,
    next_gop_id: u64,
    used_bytes: usize,
    frame_count: usize,
    peak_used_bytes: usize,
    total_appended_bytes: u64,
    total_evicted_bytes: u64,
    total_evicted_gops: u64,
    back_buffer_eviction_gops: u64,
    forward_tail_eviction_gops: u64,
    eviction_runs: u64,
    quota_rejections: u64,
}

impl MseSourceQuotaGovernor {
    /// Creates a new quota governor after validating `config`.
    pub fn new(config: MseQuotaConfig) -> ResilienceResult<Self> {
        config.validate()?;
        Ok(Self {
            config,
            gops: BTreeMap::new(),
            active_gop_by_track: HashMap::new(),
            next_gop_id: 1,
            used_bytes: 0,
            frame_count: 0,
            peak_used_bytes: 0,
            total_appended_bytes: 0,
            total_evicted_bytes: 0,
            total_evicted_gops: 0,
            back_buffer_eviction_gops: 0,
            forward_tail_eviction_gops: 0,
            eviction_runs: 0,
            quota_rejections: 0,
        })
    }

    /// Creates a governor with the default 48 MiB mobile profile.
    #[must_use]
    pub fn mobile_default() -> Self {
        Self {
            config: MseQuotaConfig::mobile_48mib(),
            gops: BTreeMap::new(),
            active_gop_by_track: HashMap::new(),
            next_gop_id: 1,
            used_bytes: 0,
            frame_count: 0,
            peak_used_bytes: 0,
            total_appended_bytes: 0,
            total_evicted_bytes: 0,
            total_evicted_gops: 0,
            back_buffer_eviction_gops: 0,
            forward_tail_eviction_gops: 0,
            eviction_runs: 0,
            quota_rejections: 0,
        }
    }

    /// Returns the active quota configuration.
    #[must_use]
    pub const fn config(&self) -> &MseQuotaConfig {
        &self.config
    }

    /// Returns current used bytes across all buffered GOPs.
    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Returns remaining bytes before hitting `quota_bytes`.
    #[must_use]
    pub const fn available_bytes(&self) -> usize {
        self.config.quota_bytes.saturating_sub(self.used_bytes)
    }

    /// Returns whether `incoming_bytes` fits immediately without eviction.
    #[must_use]
    pub fn fits_without_eviction(&self, incoming_bytes: usize) -> bool {
        self.used_bytes
            .checked_add(incoming_bytes)
            .is_some_and(|total| total <= self.config.quota_bytes)
    }

    /// Identifies the GOP containing `playhead_us`, if any.
    #[must_use]
    pub fn playhead_gop_id(&self, playhead_us: i64) -> Option<u64> {
        self.gops
            .values()
            .find(|g| playhead_us >= g.start_pts_us && playhead_us <= g.end_pts_us)
            .map(|g| g.gop_id)
    }

    /// Computes a keyframe-aligned eviction plan for appending `incoming_bytes` at `playhead_us`.
    ///
    /// Eviction order:
    /// 1. Back-buffer GOPs whose `end_pts_us <= playhead_us - back_buffer_safety_margin_us`, oldest first.
    /// 2. Forward-tail GOPs whose `start_pts_us >= playhead_us + min_forward_buffer_us`, furthest first.
    ///
    /// Never evicts the playhead GOP or partial GOPs.
    #[must_use]
    pub fn plan_eviction(&self, playhead_us: i64, incoming_bytes: usize) -> CodedFrameEvictionPlan {
        let high_wm = self.config.high_watermark_bytes();
        let low_wm = self.config.low_watermark_bytes();
        let playhead_gop = self.playhead_gop_id(playhead_us);

        let Some(projected_with_incoming) = self.used_bytes.checked_add(incoming_bytes) else {
            return CodedFrameEvictionPlan {
                evictions: Vec::new(),
                total_bytes_to_free: 0,
                total_frames_to_remove: 0,
                used_bytes_before: self.used_bytes,
                incoming_bytes,
                projected_remaining_bytes: self.used_bytes,
                satisfies_low_watermark: false,
                requires_quota_exceeded_error: true,
                preserved_playhead_gop: playhead_gop,
            };
        };

        if incoming_bytes > self.config.quota_bytes {
            return CodedFrameEvictionPlan {
                evictions: Vec::new(),
                total_bytes_to_free: 0,
                total_frames_to_remove: 0,
                used_bytes_before: self.used_bytes,
                incoming_bytes,
                projected_remaining_bytes: self.used_bytes,
                satisfies_low_watermark: false,
                requires_quota_exceeded_error: true,
                preserved_playhead_gop: playhead_gop,
            };
        }

        if projected_with_incoming <= high_wm && projected_with_incoming <= self.config.quota_bytes {
            return CodedFrameEvictionPlan {
                evictions: Vec::new(),
                total_bytes_to_free: 0,
                total_frames_to_remove: 0,
                used_bytes_before: self.used_bytes,
                incoming_bytes,
                projected_remaining_bytes: projected_with_incoming,
                satisfies_low_watermark: projected_with_incoming <= low_wm,
                requires_quota_exceeded_error: false,
                preserved_playhead_gop: playhead_gop,
            };
        }

        let target_post_append = low_wm.min(self.config.quota_bytes);
        let max_post_append = self.config.quota_bytes;
        let needed_to_reach_target = projected_with_incoming.saturating_sub(target_post_append);
        let minimum_needed_for_quota = projected_with_incoming.saturating_sub(max_post_append);

        let safe_back_cutoff = playhead_us.saturating_sub(self.config.back_buffer_safety_margin_us);
        let safe_forward_cutoff = playhead_us.saturating_add(self.config.min_forward_buffer_us);

        let mut evictions = Vec::new();
        let mut chosen_ids = HashSet::new();
        let mut freed = 0usize;
        let mut frames_removed = 0usize;

        // Phase 1: Back-buffer GOPs strictly before playhead - safety_margin, oldest first.
        let mut back_candidates: Vec<&GopBucket> = self
            .gops
            .values()
            .filter(|g| {
                Some(g.gop_id) != playhead_gop
                    && g.end_pts_us <= safe_back_cutoff
                    && (!self.config.require_keyframe_aligned_eviction || g.starts_with_keyframe)
            })
            .collect();
        back_candidates.sort_by_key(|g| (g.end_pts_us, g.start_pts_us, g.gop_id));

        for gop in back_candidates {
            if freed >= needed_to_reach_target {
                break;
            }
            chosen_ids.insert(gop.gop_id);
            freed = freed.saturating_add(gop.total_bytes);
            frames_removed = frames_removed.saturating_add(gop.frames.len());
            evictions.push(EvictionRange {
                gop_id: gop.gop_id,
                start_pts_us: gop.start_pts_us,
                end_pts_us: gop.end_pts_us,
                bytes_freed: gop.total_bytes,
                frames_removed: gop.frames.len(),
                phase: EvictionPhase::BackBuffer,
            });
        }

        // Phase 2: Forward tail GOPs beyond min_forward_buffer, furthest-ahead first.
        if freed < needed_to_reach_target {
            let mut forward_candidates: Vec<&GopBucket> = self
                .gops
                .values()
                .filter(|g| {
                    !chosen_ids.contains(&g.gop_id)
                        && Some(g.gop_id) != playhead_gop
                        && g.start_pts_us >= safe_forward_cutoff
                        && (!self.config.require_keyframe_aligned_eviction || g.starts_with_keyframe)
                })
                .collect();
            forward_candidates.sort_by(|a, b| {
                b.start_pts_us
                    .cmp(&a.start_pts_us)
                    .then_with(|| b.gop_id.cmp(&a.gop_id))
            });

            for gop in forward_candidates {
                if freed >= needed_to_reach_target {
                    break;
                }
                chosen_ids.insert(gop.gop_id);
                freed = freed.saturating_add(gop.total_bytes);
                frames_removed = frames_removed.saturating_add(gop.frames.len());
                evictions.push(EvictionRange {
                    gop_id: gop.gop_id,
                    start_pts_us: gop.start_pts_us,
                    end_pts_us: gop.end_pts_us,
                    bytes_freed: gop.total_bytes,
                    frames_removed: gop.frames.len(),
                    phase: EvictionPhase::ForwardTail,
                });
            }
        }

        let remaining_after_evict = self.used_bytes.saturating_sub(freed);
        let projected_remaining = remaining_after_evict.saturating_add(incoming_bytes);
        let requires_quota_exceeded_error = freed < minimum_needed_for_quota;
        let satisfies_low_watermark = !requires_quota_exceeded_error && projected_remaining <= low_wm;

        CodedFrameEvictionPlan {
            evictions,
            total_bytes_to_free: freed,
            total_frames_to_remove: frames_removed,
            used_bytes_before: self.used_bytes,
            incoming_bytes,
            projected_remaining_bytes: if requires_quota_exceeded_error {
                remaining_after_evict
            } else {
                projected_remaining
            },
            satisfies_low_watermark,
            requires_quota_exceeded_error,
            preserved_playhead_gop: playhead_gop,
        }
    }

    /// Commits a previously computed `CodedFrameEvictionPlan`, returning total bytes actually freed.
    pub fn apply_eviction_plan(&mut self, plan: &CodedFrameEvictionPlan) -> usize {
        if plan.evictions.is_empty() {
            return 0;
        }
        self.eviction_runs = self.eviction_runs.saturating_add(1);
        let mut freed = 0usize;
        for range in &plan.evictions {
            if let Some(removed) = self.gops.remove(&range.gop_id) {
                freed = freed.saturating_add(removed.total_bytes);
                self.used_bytes = self.used_bytes.saturating_sub(removed.total_bytes);
                self.frame_count = self.frame_count.saturating_sub(removed.frames.len());
                self.total_evicted_bytes = self
                    .total_evicted_bytes
                    .saturating_add(removed.total_bytes as u64);
                self.total_evicted_gops = self.total_evicted_gops.saturating_add(1);
                match range.phase {
                    EvictionPhase::BackBuffer => {
                        self.back_buffer_eviction_gops =
                            self.back_buffer_eviction_gops.saturating_add(1);
                    }
                    EvictionPhase::ForwardTail => {
                        self.forward_tail_eviction_gops =
                            self.forward_tail_eviction_gops.saturating_add(1);
                    }
                }
                if self.active_gop_by_track.get(&removed.track_id) == Some(&range.gop_id) {
                    self.active_gop_by_track.remove(&removed.track_id);
                }
            }
        }
        freed
    }

    /// Appends a coded frame, automatically planning and executing GOP-aligned eviction if needed.
    /// Returns `QuotaExceeded` if even after all safe evictions the frame does not fit.
    pub fn append_frame(
        &mut self,
        frame: CodedFrameRecord,
        playhead_us: i64,
    ) -> ResilienceResult<CodedFrameEvictionPlan> {
        let plan = self.plan_eviction(playhead_us, frame.byte_size);
        let _ = self.apply_eviction_plan(&plan);

        if plan.requires_quota_exceeded_error {
            self.quota_rejections = self.quota_rejections.saturating_add(1);
            return Err(StreamingResilienceError::QuotaExceeded {
                used: self.used_bytes,
                incoming: frame.byte_size,
                quota: self.config.quota_bytes,
            });
        }

        let start_new_gop = frame.is_keyframe || !self.active_gop_by_track.contains_key(&frame.track_id);
        let frame_bytes = frame.byte_size;
        let track_id = frame.track_id;

        if start_new_gop {
            let gop_id = self.next_gop_id;
            self.next_gop_id = self.next_gop_id.saturating_add(1);
            let bucket = GopBucket::from_first_frame(gop_id, frame);
            self.gops.insert(gop_id, bucket);
            self.active_gop_by_track.insert(track_id, gop_id);
        } else if let Some(&gop_id) = self.active_gop_by_track.get(&track_id)
            && let Some(bucket) = self.gops.get_mut(&gop_id)
        {
            bucket.push_frame(frame);
        }

        self.used_bytes = self.used_bytes.saturating_add(frame_bytes);
        self.frame_count = self.frame_count.saturating_add(1);
        self.peak_used_bytes = self.peak_used_bytes.max(self.used_bytes);
        self.total_appended_bytes = self.total_appended_bytes.saturating_add(frame_bytes as u64);

        Ok(plan)
    }

    /// Removes whole GOPs strictly overlapping `[start_us, end_us)` while maintaining GOP integrity.
    pub fn remove_gop_aligned_range(&mut self, start_us: i64, end_us: i64) -> ResilienceResult<usize> {
        if start_us >= end_us {
            return Err(StreamingResilienceError::InvalidBounds {
                context: "remove_gop_aligned_range",
                detail: format!("start_us ({start_us}) must be < end_us ({end_us})"),
            });
        }
        let to_remove: Vec<u64> = self
            .gops
            .values()
            .filter(|g| g.start_pts_us >= start_us && g.end_pts_us <= end_us)
            .map(|g| g.gop_id)
            .collect();

        let mut freed = 0usize;
        for gop_id in to_remove {
            if let Some(removed) = self.gops.remove(&gop_id) {
                freed = freed.saturating_add(removed.total_bytes);
                self.used_bytes = self.used_bytes.saturating_sub(removed.total_bytes);
                self.frame_count = self.frame_count.saturating_sub(removed.frames.len());
                self.total_evicted_bytes = self
                    .total_evicted_bytes
                    .saturating_add(removed.total_bytes as u64);
                self.total_evicted_gops = self.total_evicted_gops.saturating_add(1);
                if self.active_gop_by_track.get(&removed.track_id) == Some(&gop_id) {
                    self.active_gop_by_track.remove(&removed.track_id);
                }
            }
        }
        Ok(freed)
    }

    /// Lists all buffered GOP summaries sorted by start PTS.
    #[must_use]
    pub fn gop_summaries(&self) -> Vec<GopGroupSummary> {
        let mut out: Vec<GopGroupSummary> = self.gops.values().map(GopBucket::summary).collect();
        out.sort_by_key(|s| (s.start_pts_us, s.gop_id));
        out
    }

    /// Computes coalesced buffered `[start_us, end_us]` ranges across buffered GOPs.
    #[must_use]
    pub fn buffered_ranges_us(&self) -> Vec<(i64, i64)> {
        let mut intervals: Vec<(i64, i64)> = self
            .gops
            .values()
            .map(|g| (g.start_pts_us, g.end_pts_us))
            .collect();
        if intervals.is_empty() {
            return intervals;
        }
        intervals.sort_by_key(|&(s, e)| (s, e));
        let mut merged: Vec<(i64, i64)> = Vec::with_capacity(intervals.len());
        for (s, e) in intervals {
            if let Some(last) = merged.last_mut()
                && s <= last.1.saturating_add(50_000)
            {
                last.1 = last.1.max(e);
                continue;
            }
            merged.push((s, e));
        }
        merged
    }

    /// Returns a snapshot of quota governor metrics.
    #[must_use]
    pub fn metrics(&self) -> MseQuotaMetrics {
        MseQuotaMetrics {
            current_used_bytes: self.used_bytes,
            peak_used_bytes: self.peak_used_bytes,
            current_frame_count: self.frame_count,
            current_gop_count: self.gops.len(),
            total_appended_bytes: self.total_appended_bytes,
            total_evicted_bytes: self.total_evicted_bytes,
            total_evicted_gops: self.total_evicted_gops,
            back_buffer_eviction_gops: self.back_buffer_eviction_gops,
            forward_tail_eviction_gops: self.forward_tail_eviction_gops,
            eviction_runs: self.eviction_runs,
            quota_rejections: self.quota_rejections,
        }
    }
}

// ============================================================================
// Section 2: HLS/DASH Segment Fetch Retry, Jittered Backoff & Mirror Failover
// ============================================================================

/// Classification of HTTP or transport failures when fetching media segments or manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpFailureKind {
    Timeout,
    ConnectError,
    DnsError,
    ConnectionReset,
    Unauthorized401,
    Forbidden403,
    NotFound404,
    Gone410,
    TooManyRequests429,
    ServerError5xx(u16),
    RefererBlocked,
    TruncatedBody,
    CorruptPayload,
}

impl HttpFailureKind {
    /// Maps an HTTP status code to a failure kind when applicable.
    #[must_use]
    pub const fn from_http_status(status: u16) -> Option<Self> {
        match status {
            401 => Some(Self::Unauthorized401),
            403 => Some(Self::Forbidden403),
            404 => Some(Self::NotFound404),
            410 => Some(Self::Gone410),
            429 => Some(Self::TooManyRequests429),
            500..=599 => Some(Self::ServerError5xx(status)),
            _ => None,
        }
    }

    /// Returns true if this error indicates an expired auth token or stale playlist entry.
    #[must_use]
    pub const fn suggests_manifest_refresh(self) -> bool {
        matches!(
            self,
            Self::Unauthorized401 | Self::Forbidden403 | Self::Gone410
        )
    }

    /// Returns true if this failure warrants immediate or thresholded mirror failover.
    #[must_use]
    pub const fn is_mirror_fault(self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::ConnectError
                | Self::DnsError
                | Self::ConnectionReset
                | Self::NotFound404
                | Self::ServerError5xx(_)
                | Self::TruncatedBody
                | Self::CorruptPayload
        )
    }

    /// Returns a canonical string code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "TIMEOUT",
            Self::ConnectError => "CONNECT_ERROR",
            Self::DnsError => "DNS_ERROR",
            Self::ConnectionReset => "CONNECTION_RESET",
            Self::Unauthorized401 => "HTTP_401",
            Self::Forbidden403 => "HTTP_403",
            Self::NotFound404 => "HTTP_404",
            Self::Gone410 => "HTTP_410",
            Self::TooManyRequests429 => "HTTP_429",
            Self::ServerError5xx(_) => "HTTP_5XX",
            Self::RefererBlocked => "REFERER_BLOCKED",
            Self::TruncatedBody => "TRUNCATED_BODY",
            Self::CorruptPayload => "CORRUPT_PAYLOAD",
        }
    }
}

/// Deterministic seeded SplitMix64 PRNG for reproducible Decorrelated Jitter backoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeterministicJitterRng {
    state: u64,
}

impl DeterministicJitterRng {
    /// Creates a new deterministic PRNG from `seed`. Zero seeds are perturbed safely.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let init = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        Self { state: init }
    }

    /// Generates the next pseudo-random `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a uniform integer in `[low, high]` inclusive.
    pub fn range_u64(&mut self, low: u64, high: u64) -> u64 {
        if low >= high {
            return low;
        }
        let span = high - low;
        if span == u64::MAX {
            return self.next_u64();
        }
        low + (self.next_u64() % (span + 1))
    }

    /// Computes AWS-style Decorrelated Jitter backoff:
    /// `sleep = min(max_ms, random_between(base_ms, prev_sleep_ms * 3))`.
    pub fn decorrelated_jitter_ms(&mut self, base_ms: u64, prev_sleep_ms: u64, max_ms: u64) -> u64 {
        let base = base_ms.max(1);
        let cap = max_ms.max(base);
        let upper = prev_sleep_ms.max(base).saturating_mul(3).min(cap);
        self.range_u64(base, upper).min(cap)
    }
}

/// Reason a segment retry requests an upstream manifest/playlist reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManifestRefreshReason {
    AuthTokenExpired401,
    AuthTokenExpired403,
    SegmentGone410,
    PlaylistStale,
    UrlTemplateExpired,
}

/// Policy governing segment fetch retries, jittered backoff, Referer fallback, and mirror failover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentFetchPolicy {
    pub max_attempts: u32,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub max_retry_after_ms: u64,
    pub max_total_retry_window_ms: u64,
    pub refresh_manifest_on_403_410: bool,
    pub drop_referer_on_403_hotlink: bool,
    pub max_manifest_refreshes_per_segment: u32,
    pub failover_after_consecutive_errors: u32,
    pub request_timeout_ms: u64,
    pub ll_hls_timeout_ms: u64,
}

impl Default for SegmentFetchPolicy {
    fn default() -> Self {
        Self::mobile_default()
    }
}

impl SegmentFetchPolicy {
    /// Balanced mobile cellular/Wi-Fi retry policy.
    #[must_use]
    pub const fn mobile_default() -> Self {
        Self {
            max_attempts: 6,
            base_backoff_ms: 200,
            max_backoff_ms: 8_000,
            max_retry_after_ms: 30_000,
            max_total_retry_window_ms: 25_000,
            refresh_manifest_on_403_410: true,
            drop_referer_on_403_hotlink: true,
            max_manifest_refreshes_per_segment: 2,
            failover_after_consecutive_errors: 2,
            request_timeout_ms: 10_000,
            ll_hls_timeout_ms: 3_500,
        }
    }

    /// Aggressive low-latency live HLS/DASH policy with tighter timeouts and fast failover.
    #[must_use]
    pub const fn live_low_latency() -> Self {
        Self {
            max_attempts: 4,
            base_backoff_ms: 120,
            max_backoff_ms: 3_000,
            max_retry_after_ms: 10_000,
            max_total_retry_window_ms: 9_000,
            refresh_manifest_on_403_410: true,
            drop_referer_on_403_hotlink: true,
            max_manifest_refreshes_per_segment: 2,
            failover_after_consecutive_errors: 1,
            request_timeout_ms: 4_000,
            ll_hls_timeout_ms: 2_000,
        }
    }

    /// Patient VOD policy for unstable mobile transit networks.
    #[must_use]
    pub const fn vod_resilient() -> Self {
        Self {
            max_attempts: 8,
            base_backoff_ms: 250,
            max_backoff_ms: 12_000,
            max_retry_after_ms: 45_000,
            max_total_retry_window_ms: 45_000,
            refresh_manifest_on_403_410: true,
            drop_referer_on_403_hotlink: true,
            max_manifest_refreshes_per_segment: 3,
            failover_after_consecutive_errors: 2,
            request_timeout_ms: 12_000,
            ll_hls_timeout_ms: 5_000,
        }
    }

    /// Validates policy bounds.
    pub fn validate(&self) -> ResilienceResult<()> {
        if self.max_attempts == 0 {
            return Err(StreamingResilienceError::InvalidConfig(
                "max_attempts must be >= 1".to_string(),
            ));
        }
        if self.base_backoff_ms == 0 || self.max_backoff_ms < self.base_backoff_ms {
            return Err(StreamingResilienceError::InvalidConfig(
                "backoff bounds must satisfy 0 < base_backoff_ms <= max_backoff_ms".to_string(),
            ));
        }
        if self.max_retry_after_ms < self.base_backoff_ms {
            return Err(StreamingResilienceError::InvalidConfig(
                "max_retry_after_ms must be >= base_backoff_ms".to_string(),
            ));
        }
        Ok(())
    }
}

/// Circuit breaker state for a single CDN mirror endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorCircuitState {
    Closed,
    Open { opened_at_ms: u64, cooldown_ms: u64 },
    HalfOpen { probe_in_flight: bool },
}

/// A single CDN mirror endpoint tracked by `MirrorEndpointPool`.
#[derive(Debug, Clone, PartialEq)]
pub struct MirrorEndpoint {
    pub id: String,
    pub base_url: String,
    pub priority: u32,
    pub health_score: f64,
    pub ewma_latency_ms: f64,
    pub ewma_throughput_bps: f64,
    pub consecutive_failures: u32,
    pub total_requests: u64,
    pub total_failures: u64,
    pub circuit: MirrorCircuitState,
}

impl MirrorEndpoint {
    /// Creates a healthy mirror endpoint after validating its base URL.
    pub fn new(id: impl Into<String>, base_url: impl Into<String>, priority: u32) -> ResilienceResult<Self> {
        let base_url_str = base_url.into();
        let parsed = Url::parse(&base_url_str).map_err(|e| {
            StreamingResilienceError::InvalidSegmentUrl {
                url: base_url_str.clone(),
                detail: format!("{e:?}"),
            }
        })?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(StreamingResilienceError::InvalidSegmentUrl {
                url: base_url_str,
                detail: format!("unsupported mirror scheme '{}'", parsed.scheme()),
            });
        }
        Ok(Self {
            id: id.into(),
            base_url: base_url_str,
            priority,
            health_score: 1.0,
            ewma_latency_ms: 150.0,
            ewma_throughput_bps: 5_000_000.0,
            consecutive_failures: 0,
            total_requests: 0,
            total_failures: 0,
            circuit: MirrorCircuitState::Closed,
        })
    }

    /// Evaluates whether the mirror is eligible for requests at `now_ms`.
    #[must_use]
    pub fn is_available_at(&self, now_ms: u64) -> bool {
        match self.circuit {
            MirrorCircuitState::Closed => true,
            MirrorCircuitState::Open { opened_at_ms, cooldown_ms } => {
                now_ms.saturating_sub(opened_at_ms) >= cooldown_ms
            }
            MirrorCircuitState::HalfOpen { probe_in_flight } => !probe_in_flight,
        }
    }

    /// Computes a composite ranking score (higher is better) balancing health, priority, and latency.
    #[must_use]
    pub fn selection_rank(&self) -> f64 {
        let latency_penalty = (self.ewma_latency_ms.max(10.0) / 1000.0).min(5.0) * 0.08;
        let priority_bonus = 1.0 / (1.0 + f64::from(self.priority) * 0.15);
        (self.health_score * 0.75 + priority_bonus * 0.25 - latency_penalty).clamp(0.0, 1.5)
    }
}

/// Pool of CDN mirror endpoints with circuit breakers, EWMA latency/health scoring, and URL rewriting.
#[derive(Debug, Clone)]
pub struct MirrorEndpointPool {
    mirrors: Vec<MirrorEndpoint>,
    open_threshold: u32,
    base_cooldown_ms: u64,
    max_cooldown_ms: u64,
}

impl MirrorEndpointPool {
    /// Creates a mirror pool with circuit breaker thresholds.
    pub fn new(
        mirrors: Vec<MirrorEndpoint>,
        open_threshold: u32,
        base_cooldown_ms: u64,
        max_cooldown_ms: u64,
    ) -> ResilienceResult<Self> {
        if mirrors.is_empty() {
            return Err(StreamingResilienceError::InvalidConfig(
                "MirrorEndpointPool requires at least one mirror".to_string(),
            ));
        }
        if open_threshold == 0 {
            return Err(StreamingResilienceError::InvalidConfig(
                "open_threshold must be >= 1".to_string(),
            ));
        }
        Ok(Self {
            mirrors,
            open_threshold,
            base_cooldown_ms: base_cooldown_ms.max(500),
            max_cooldown_ms: max_cooldown_ms.max(base_cooldown_ms.max(500)),
        })
    }

    /// Returns an immutable slice of all configured mirrors.
    #[must_use]
    pub fn mirrors(&self) -> &[MirrorEndpoint] {
        &self.mirrors
    }

    /// Advances expired `Open` circuits into `HalfOpen` at `now_ms`.
    pub fn refresh_circuits(&mut self, now_ms: u64) {
        for mirror in &mut self.mirrors {
            if let MirrorCircuitState::Open { opened_at_ms, cooldown_ms } = mirror.circuit
                && now_ms.saturating_sub(opened_at_ms) >= cooldown_ms
            {
                mirror.circuit = MirrorCircuitState::HalfOpen {
                    probe_in_flight: false,
                };
            }
        }
    }

    /// Selects the highest-ranked available mirror at `now_ms`, optionally excluding `exclude_id`.
    /// Transitions a selected `HalfOpen` mirror to `probe_in_flight = true`.
    pub fn select_best_mirror(
        &mut self,
        now_ms: u64,
        exclude_id: Option<&str>,
    ) -> ResilienceResult<MirrorEndpoint> {
        self.refresh_circuits(now_ms);

        let mut best_idx: Option<usize> = None;
        let mut best_rank = f64::NEG_INFINITY;

        for (idx, mirror) in self.mirrors.iter().enumerate() {
            if exclude_id.is_some_and(|ex| ex == mirror.id) {
                continue;
            }
            if !mirror.is_available_at(now_ms) {
                continue;
            }
            let rank = mirror.selection_rank();
            if rank > best_rank {
                best_rank = rank;
                best_idx = Some(idx);
            }
        }

        // Fallback: if excluding left nothing, allow the excluded mirror if it is available.
        if best_idx.is_none() && exclude_id.is_some() {
            for (idx, mirror) in self.mirrors.iter().enumerate() {
                if !mirror.is_available_at(now_ms) {
                    continue;
                }
                let rank = mirror.selection_rank();
                if rank > best_rank {
                    best_rank = rank;
                    best_idx = Some(idx);
                }
            }
        }

        let Some(idx) = best_idx else {
            return Err(StreamingResilienceError::NoHealthyMirrors {
                total_mirrors: self.mirrors.len(),
            });
        };

        if let MirrorCircuitState::HalfOpen { .. } = self.mirrors[idx].circuit {
            self.mirrors[idx].circuit = MirrorCircuitState::HalfOpen {
                probe_in_flight: true,
            };
        }
        Ok(self.mirrors[idx].clone())
    }

    /// Records a successful segment fetch against `mirror_id`, healing its health score and circuit.
    pub fn record_success(&mut self, mirror_id: &str, latency_ms: u64, bytes: usize) {
        let Some(mirror) = self.mirrors.iter_mut().find(|m| m.id == mirror_id) else {
            return;
        };
        mirror.total_requests = mirror.total_requests.saturating_add(1);
        mirror.consecutive_failures = 0;
        mirror.circuit = MirrorCircuitState::Closed;
        mirror.health_score = (mirror.health_score * 0.70 + 0.30).clamp(0.05, 1.0);
        let lat = (latency_ms.max(1)) as f64;
        mirror.ewma_latency_ms = mirror.ewma_latency_ms * 0.75 + lat * 0.25;
        if bytes > 0 {
            let bps = (bytes as f64) * 8.0 * 1000.0 / lat;
            mirror.ewma_throughput_bps = mirror.ewma_throughput_bps * 0.70 + bps * 0.30;
        }
    }

    /// Records a failed segment fetch against `mirror_id`, degrading health and tripping its circuit if needed.
    pub fn record_failure(&mut self, mirror_id: &str, kind: HttpFailureKind, now_ms: u64) {
        let Some(mirror) = self.mirrors.iter_mut().find(|m| m.id == mirror_id) else {
            return;
        };
        mirror.total_requests = mirror.total_requests.saturating_add(1);
        mirror.total_failures = mirror.total_failures.saturating_add(1);
        mirror.consecutive_failures = mirror.consecutive_failures.saturating_add(1);

        let penalty = match kind {
            HttpFailureKind::TooManyRequests429 => 0.12,
            HttpFailureKind::RefererBlocked | HttpFailureKind::Forbidden403 => 0.18,
            HttpFailureKind::Timeout | HttpFailureKind::ServerError5xx(_) => 0.25,
            HttpFailureKind::DnsError | HttpFailureKind::ConnectError => 0.35,
            _ => 0.20,
        };
        mirror.health_score = (mirror.health_score - penalty).clamp(0.05, 1.0);

        let was_half_open = matches!(mirror.circuit, MirrorCircuitState::HalfOpen { .. });
        if was_half_open || mirror.consecutive_failures >= self.open_threshold {
            let shift = mirror
                .consecutive_failures
                .saturating_sub(self.open_threshold)
                .min(6);
            let cooldown = self
                .base_cooldown_ms
                .saturating_mul(1u64 << shift)
                .min(self.max_cooldown_ms);
            mirror.circuit = MirrorCircuitState::Open {
                opened_at_ms: now_ms,
                cooldown_ms: cooldown,
            };
        }
    }

    /// Rewrites a segment path or URL onto the selected mirror's base URL while preserving path & query.
    pub fn rewrite_segment_url(
        &self,
        mirror_id: &str,
        segment_uri: &str,
    ) -> ResilienceResult<String> {
        let Some(mirror) = self.mirrors.iter().find(|m| m.id == mirror_id) else {
            return Err(StreamingResilienceError::InvalidSegmentUrl {
                url: segment_uri.to_string(),
                detail: format!("unknown mirror id '{mirror_id}'"),
            });
        };
        let base = Url::parse(&mirror.base_url).map_err(|e| {
            StreamingResilienceError::InvalidSegmentUrl {
                url: mirror.base_url.clone(),
                detail: format!("{e:?}"),
            }
        })?;

        let trimmed = segment_uri.trim();
        if trimmed.is_empty() {
            return Err(StreamingResilienceError::InvalidSegmentUrl {
                url: segment_uri.to_string(),
                detail: "empty segment URI".to_string(),
            });
        }

        // If the segment URI is already absolute, preserve its path + query on the mirror's origin.
        if let Ok(abs) = Url::parse(trimmed) {
            let mut path_and_query = abs.path().to_string();
            if let Some(q) = abs.query() {
                path_and_query.push('?');
                path_and_query.push_str(q);
            }
            let relative = path_and_query.trim_start_matches('/');
            let joined = base.join(relative).map_err(|e| {
                StreamingResilienceError::InvalidSegmentUrl {
                    url: trimmed.to_string(),
                    detail: format!("{e:?}"),
                }
            })?;
            return Ok(joined.as_str().to_string());
        }

        let joined = base.join(trimmed).map_err(|e| {
            StreamingResilienceError::InvalidSegmentUrl {
                url: trimmed.to_string(),
                detail: format!("{e:?}"),
            }
        })?;
        Ok(joined.as_str().to_string())
    }

    /// Returns count of mirrors currently closed or ready to probe.
    #[must_use]
    pub fn available_mirror_count(&self, now_ms: u64) -> usize {
        self.mirrors
            .iter()
            .filter(|m| m.is_available_at(now_ms))
            .count()
    }
}

/// Next action emitted by `SegmentRetryStateMachine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SegmentRetryDecision {
    /// Retry the same mirror after `delay_ms`.
    RetrySameMirror {
        mirror_id: String,
        url: String,
        delay_ms: u64,
        attempt: u32,
        drop_referer: bool,
    },
    /// Fail over to another healthy mirror after `delay_ms`.
    FailoverToMirror {
        from_mirror_id: String,
        to_mirror_id: String,
        url: String,
        delay_ms: u64,
        attempt: u32,
        drop_referer: bool,
    },
    /// Reload the upstream HLS/DASH manifest (e.g. expired signed URLs / 403 / 410) before retrying.
    RefreshManifestAndRetry {
        reason: ManifestRefreshReason,
        delay_ms: u64,
        attempt: u32,
    },
    /// Stop retrying this segment and propagate failure.
    Abort {
        reason: String,
        final_failure: HttpFailureKind,
        attempts_made: u32,
    },
}

/// Per-segment retry and failover state machine.
#[derive(Debug, Clone)]
pub struct SegmentRetryStateMachine {
    pub segment_seq: u64,
    pub original_uri: String,
    pub active_mirror_id: String,
    pub attempt: u32,
    pub consecutive_mirror_errors: u32,
    pub manifest_refreshes: u32,
    pub referer_dropped: bool,
    pub started_at_ms: u64,
    pub prev_delay_ms: u64,
    policy: SegmentFetchPolicy,
    rng: DeterministicJitterRng,
    history: Vec<(u32, HttpFailureKind, u64)>,
}

impl SegmentRetryStateMachine {
    /// Initializes a retry state machine for a single segment fetch.
    #[must_use]
    pub fn new(
        segment_seq: u64,
        original_uri: impl Into<String>,
        initial_mirror_id: impl Into<String>,
        started_at_ms: u64,
        seed: u64,
        policy: SegmentFetchPolicy,
    ) -> Self {
        let base_delay = policy.base_backoff_ms;
        Self {
            segment_seq,
            original_uri: original_uri.into(),
            active_mirror_id: initial_mirror_id.into(),
            attempt: 0,
            consecutive_mirror_errors: 0,
            manifest_refreshes: 0,
            referer_dropped: false,
            started_at_ms,
            prev_delay_ms: base_delay,
            policy,
            rng: DeterministicJitterRng::new(seed ^ segment_seq.wrapping_mul(0x517C_C1B7_2722_0A95)),
            history: Vec::new(),
        }
    }

    /// Returns recorded failure history `(attempt, kind, timestamp_ms)`.
    #[must_use]
    pub fn history(&self) -> &[(u32, HttpFailureKind, u64)] {
        &self.history
    }

    /// Advances the state machine after a failed fetch attempt and returns the next recovery step.
    pub fn on_failure(
        &mut self,
        kind: HttpFailureKind,
        retry_after_ms: Option<u64>,
        mirror_pool: &mut MirrorEndpointPool,
        now_ms: u64,
    ) -> SegmentRetryDecision {
        self.attempt = self.attempt.saturating_add(1);
        self.history.push((self.attempt, kind, now_ms));

        let elapsed_ms = now_ms.saturating_sub(self.started_at_ms);
        if self.attempt >= self.policy.max_attempts
            || elapsed_ms >= self.policy.max_total_retry_window_ms
        {
            mirror_pool.record_failure(&self.active_mirror_id, kind, now_ms);
            return SegmentRetryDecision::Abort {
                reason: format!(
                    "segment {} retry budget exhausted (attempt {}/{}, elapsed {}ms)",
                    self.segment_seq, self.attempt, self.policy.max_attempts, elapsed_ms
                ),
                final_failure: kind,
                attempts_made: self.attempt,
            };
        }

        // 1. Handle HTTP 429 Retry-After honoring (do not trip circuit immediately unless exhausted).
        if kind == HttpFailureKind::TooManyRequests429 {
            let honored_delay = retry_after_ms
                .map(|ra| ra.clamp(self.policy.base_backoff_ms, self.policy.max_retry_after_ms))
                .unwrap_or_else(|| {
                    self.rng.decorrelated_jitter_ms(
                        self.policy.base_backoff_ms,
                        self.prev_delay_ms,
                        self.policy.max_backoff_ms,
                    )
                });
            self.prev_delay_ms = honored_delay.min(self.policy.max_backoff_ms);

            // Try an alternate mirror immediately if one is healthy and Retry-After is long (> 2s).
            if honored_delay > 2_000
                && let Ok(alt) = mirror_pool.select_best_mirror(now_ms, Some(&self.active_mirror_id))
                && alt.id != self.active_mirror_id
            {
                let old_id = self.active_mirror_id.clone();
                self.active_mirror_id = alt.id.clone();
                self.consecutive_mirror_errors = 0;
                let url = mirror_pool
                    .rewrite_segment_url(&self.active_mirror_id, &self.original_uri)
                    .unwrap_or_else(|_| self.original_uri.clone());
                return SegmentRetryDecision::FailoverToMirror {
                    from_mirror_id: old_id,
                    to_mirror_id: self.active_mirror_id.clone(),
                    url,
                    delay_ms: self.policy.base_backoff_ms,
                    attempt: self.attempt,
                    drop_referer: self.referer_dropped,
                };
            }

            let url = mirror_pool
                .rewrite_segment_url(&self.active_mirror_id, &self.original_uri)
                .unwrap_or_else(|_| self.original_uri.clone());
            return SegmentRetryDecision::RetrySameMirror {
                mirror_id: self.active_mirror_id.clone(),
                url,
                delay_ms: honored_delay,
                attempt: self.attempt,
                drop_referer: self.referer_dropped,
            };
        }

        // 2. Handle Referer hotlink block (matching VideoPlayerDialog drop-Referer retry).
        if (kind == HttpFailureKind::RefererBlocked
            || (kind == HttpFailureKind::Forbidden403 && self.policy.drop_referer_on_403_hotlink))
            && !self.referer_dropped
        {
            self.referer_dropped = true;
            let delay = self.rng.decorrelated_jitter_ms(
                self.policy.base_backoff_ms,
                self.prev_delay_ms,
                self.policy.max_backoff_ms,
            );
            self.prev_delay_ms = delay;
            let url = mirror_pool
                .rewrite_segment_url(&self.active_mirror_id, &self.original_uri)
                .unwrap_or_else(|_| self.original_uri.clone());
            return SegmentRetryDecision::RetrySameMirror {
                mirror_id: self.active_mirror_id.clone(),
                url,
                delay_ms: delay,
                attempt: self.attempt,
                drop_referer: true,
            };
        }

        // 3. Handle 401/403/410 token-expiry manifest refresh.
        if kind.suggests_manifest_refresh()
            && self.policy.refresh_manifest_on_403_410
            && self.manifest_refreshes < self.policy.max_manifest_refreshes_per_segment
        {
            self.manifest_refreshes = self.manifest_refreshes.saturating_add(1);
            let reason = match kind {
                HttpFailureKind::Unauthorized401 => ManifestRefreshReason::AuthTokenExpired401,
                HttpFailureKind::Gone410 => ManifestRefreshReason::SegmentGone410,
                _ => ManifestRefreshReason::AuthTokenExpired403,
            };
            let delay = self.rng.decorrelated_jitter_ms(
                self.policy.base_backoff_ms,
                self.prev_delay_ms,
                self.policy.max_backoff_ms,
            );
            self.prev_delay_ms = delay;
            return SegmentRetryDecision::RefreshManifestAndRetry {
                reason,
                delay_ms: delay,
                attempt: self.attempt,
            };
        }

        // 4. General network / 5xx / corrupt payload fault: update mirror health & consider failover.
        self.consecutive_mirror_errors = self.consecutive_mirror_errors.saturating_add(1);
        mirror_pool.record_failure(&self.active_mirror_id, kind, now_ms);

        let delay = self.rng.decorrelated_jitter_ms(
            self.policy.base_backoff_ms,
            self.prev_delay_ms,
            self.policy.max_backoff_ms,
        );
        self.prev_delay_ms = delay;

        if self.consecutive_mirror_errors >= self.policy.failover_after_consecutive_errors
            && let Ok(next_mirror) =
                mirror_pool.select_best_mirror(now_ms, Some(&self.active_mirror_id))
            && next_mirror.id != self.active_mirror_id
        {
            let old_id = self.active_mirror_id.clone();
            self.active_mirror_id = next_mirror.id.clone();
            self.consecutive_mirror_errors = 0;
            let url = mirror_pool
                .rewrite_segment_url(&self.active_mirror_id, &self.original_uri)
                .unwrap_or_else(|_| self.original_uri.clone());
            return SegmentRetryDecision::FailoverToMirror {
                from_mirror_id: old_id,
                to_mirror_id: self.active_mirror_id.clone(),
                url,
                delay_ms: delay,
                attempt: self.attempt,
                drop_referer: self.referer_dropped,
            };
        }

        let url = mirror_pool
            .rewrite_segment_url(&self.active_mirror_id, &self.original_uri)
            .unwrap_or_else(|_| self.original_uri.clone());
        SegmentRetryDecision::RetrySameMirror {
            mirror_id: self.active_mirror_id.clone(),
            url,
            delay_ms: delay,
            attempt: self.attempt,
            drop_referer: self.referer_dropped,
        }
    }

    /// Marks the active segment download as succeeded and updates mirror pool metrics.
    pub fn on_success(
        &mut self,
        mirror_pool: &mut MirrorEndpointPool,
        latency_ms: u64,
        bytes: usize,
    ) {
        mirror_pool.record_success(&self.active_mirror_id, latency_ms, bytes);
        self.consecutive_mirror_errors = 0;
    }
}

/// Live-edge DVR drift adjustment recommendation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LiveDriftAction {
    /// Playhead is within acceptable live latency window; maintain 1.0x speed.
    HoldNormalRate,
    /// Slightly behind target live latency; speed up smoothly (e.g. 1.03x - 1.08x).
    CatchUpRate(f64),
    /// Slightly ahead of target live latency (danger of buffer starvation); slow down slightly (e.g. 0.96x).
    SlowDownRate(f64),
    /// Playhead drifted far behind live window or outside DVR start; hard-seek to safe live edge.
    SeekToLiveEdge { target_us: i64 },
    /// Upstream live manifest has stalled (no new segments across multiple polls).
    ManifestStaleRefresh,
    /// Stream reached explicit ENDLIST / static transition.
    StreamEnded,
}

/// Snapshot of a live manifest poll used by `ManifestStallDetector`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestPollSnapshot {
    pub polled_at_ms: u64,
    pub media_sequence: u64,
    pub dvr_window_start_us: i64,
    pub live_edge_us: i64,
    pub target_duration_us: i64,
    pub has_endlist: bool,
}

/// Detects live manifest stalls and computes smooth DVR sliding-window drift corrections.
#[derive(Debug, Clone)]
pub struct ManifestStallDetector {
    target_live_latency_segments: f64,
    max_catchup_drift_us: i64,
    stall_multiplier: f64,
    max_stale_polls: u32,
    last_media_sequence: Option<u64>,
    last_sequence_advance_ms: Option<u64>,
    stale_poll_count: u32,
    latest_snapshot: Option<ManifestPollSnapshot>,
}

impl Default for ManifestStallDetector {
    fn default() -> Self {
        Self::new(3.0, 18_000_000, 3.0, 4)
    }
}

impl ManifestStallDetector {
    /// Creates a detector with configurable live latency targets and stall thresholds.
    #[must_use]
    pub fn new(
        target_live_latency_segments: f64,
        max_catchup_drift_us: i64,
        stall_multiplier: f64,
        max_stale_polls: u32,
    ) -> Self {
        Self {
            target_live_latency_segments: target_live_latency_segments.max(1.0),
            max_catchup_drift_us: max_catchup_drift_us.max(2_000_000),
            stall_multiplier: stall_multiplier.max(1.5),
            max_stale_polls: max_stale_polls.max(2),
            last_media_sequence: None,
            last_sequence_advance_ms: None,
            stale_poll_count: 0,
            latest_snapshot: None,
        }
    }

    /// Records a manifest poll and evaluates live drift + staleness at `playhead_us`.
    pub fn record_poll(
        &mut self,
        snapshot: ManifestPollSnapshot,
        playhead_us: i64,
    ) -> LiveDriftAction {
        match self.last_media_sequence {
            None => {
                self.last_media_sequence = Some(snapshot.media_sequence);
                self.last_sequence_advance_ms = Some(snapshot.polled_at_ms);
                self.stale_poll_count = 0;
            }
            Some(prev_seq) if snapshot.media_sequence > prev_seq => {
                self.last_media_sequence = Some(snapshot.media_sequence);
                self.last_sequence_advance_ms = Some(snapshot.polled_at_ms);
                self.stale_poll_count = 0;
            }
            Some(_) => {
                self.stale_poll_count = self.stale_poll_count.saturating_add(1);
            }
        }
        self.latest_snapshot = Some(snapshot);

        if snapshot.has_endlist {
            return LiveDriftAction::StreamEnded;
        }

        let target_dur_ms = (snapshot.target_duration_us.max(1_000_000) / 1000) as f64;
        let stale_elapsed_ms = self
            .last_sequence_advance_ms
            .map_or(0, |t| snapshot.polled_at_ms.saturating_sub(t));
        if self.stale_poll_count >= self.max_stale_polls
            && (stale_elapsed_ms as f64) >= target_dur_ms * self.stall_multiplier
        {
            return LiveDriftAction::ManifestStaleRefresh;
        }

        self.evaluate_live_drift(snapshot, playhead_us)
    }

    /// Computes live-edge drift correction for a given `snapshot` and `playhead_us`.
    #[must_use]
    pub fn evaluate_live_drift(
        &self,
        snapshot: ManifestPollSnapshot,
        playhead_us: i64,
    ) -> LiveDriftAction {
        if snapshot.has_endlist {
            return LiveDriftAction::StreamEnded;
        }
        let target_dur = snapshot.target_duration_us.max(1_000_000);
        let desired_offset_us = ((target_dur as f64) * self.target_live_latency_segments) as i64;
        let desired_playhead_us = snapshot.live_edge_us.saturating_sub(desired_offset_us);
        let safe_target_us = desired_playhead_us.max(snapshot.dvr_window_start_us);

        // If playhead fell outside the DVR sliding window, hard seek immediately.
        if playhead_us < snapshot.dvr_window_start_us {
            return LiveDriftAction::SeekToLiveEdge {
                target_us: safe_target_us,
            };
        }

        // Positive drift means playhead is lagging behind the desired live point.
        let lag_us = desired_playhead_us.saturating_sub(playhead_us);
        if lag_us > self.max_catchup_drift_us {
            return LiveDriftAction::SeekToLiveEdge {
                target_us: safe_target_us,
            };
        }
        if lag_us > 1_500_000 {
            let ratio = (lag_us as f64) / (self.max_catchup_drift_us as f64);
            let speed = (1.02 + ratio * 0.06).clamp(1.02, 1.08);
            return LiveDriftAction::CatchUpRate(speed);
        }

        // Too close to live edge (< 1 segment behind edge): slow gently to prevent rebuffers.
        let ahead_us = playhead_us.saturating_sub(desired_playhead_us);
        if ahead_us > (target_dur / 2) {
            return LiveDriftAction::SlowDownRate(0.96);
        }

        LiveDriftAction::HoldNormalRate
    }

    /// Returns how many consecutive polls had no media sequence advancement.
    #[must_use]
    pub const fn stale_poll_count(&self) -> u32 {
        self.stale_poll_count
    }

    /// Returns the most recently observed manifest snapshot, if any.
    #[must_use]
    pub const fn latest_snapshot(&self) -> Option<&ManifestPollSnapshot> {
        self.latest_snapshot.as_ref()
    }
}

// ============================================================================
// Section 3: ABR Stall Recovery, Rebuffer Hysteresis & GOP Seek Snap
// ============================================================================

/// ABR rendition specification used for bitrate stepping and codec filtering.
#[derive(Debug, Clone, PartialEq)]
pub struct AbrRungSpec {
    pub id: String,
    pub bitrate_bps: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    pub is_audio_only: bool,
    pub hdr_10bit: bool,
    pub min_buffer_us: i64,
}

impl AbrRungSpec {
    /// Creates a video ABR rung specification.
    #[must_use]
    pub fn video(
        id: impl Into<String>,
        bitrate_bps: u64,
        width: u32,
        height: u32,
        fps: f64,
        codec: impl Into<String>,
        hdr_10bit: bool,
    ) -> Self {
        Self {
            id: id.into(),
            bitrate_bps,
            width,
            height,
            fps,
            codec: codec.into(),
            is_audio_only: false,
            hdr_10bit,
            min_buffer_us: 2_000_000,
        }
    }

    /// Creates an audio-only emergency fallback rung specification.
    #[must_use]
    pub fn audio_only(
        id: impl Into<String>,
        bitrate_bps: u64,
        codec: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            bitrate_bps,
            width: 0,
            height: 0,
            fps: 0.0,
            codec: codec.into(),
            is_audio_only: true,
            hdr_10bit: false,
            min_buffer_us: 500_000,
        }
    }
}

/// Throughput sample from a completed segment download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThroughputSample {
    pub bytes: usize,
    pub duration_ms: u64,
    pub timestamp_ms: u64,
    pub from_cache: bool,
}

/// Dual-window EWMA bandwidth estimator with oscillation variance tracking.
#[derive(Debug, Clone)]
pub struct ThroughputEwmaTracker {
    fast_half_life_s: f64,
    slow_half_life_s: f64,
    fast_estimate_bps: f64,
    slow_estimate_bps: f64,
    fast_weight_sum: f64,
    slow_weight_sum: f64,
    recent_bps: VecDeque<f64>,
    sample_count: u64,
    min_sample_bytes: usize,
}

impl Default for ThroughputEwmaTracker {
    fn default() -> Self {
        Self::new(3.0, 10.0, 16 * 1024)
    }
}

impl ThroughputEwmaTracker {
    /// Creates a dual-half-life EWMA tracker (filtering samples smaller than `min_sample_bytes`).
    #[must_use]
    pub fn new(fast_half_life_s: f64, slow_half_life_s: f64, min_sample_bytes: usize) -> Self {
        Self {
            fast_half_life_s: fast_half_life_s.max(0.5),
            slow_half_life_s: slow_half_life_s.max(1.0),
            fast_estimate_bps: 0.0,
            slow_estimate_bps: 0.0,
            fast_weight_sum: 0.0,
            slow_weight_sum: 0.0,
            recent_bps: VecDeque::with_capacity(16),
            sample_count: 0,
            min_sample_bytes,
        }
    }

    /// Feeds a download sample, ignoring cached or negligibly small bursts.
    pub fn add_sample(&mut self, sample: ThroughputSample) {
        if sample.from_cache || sample.bytes < self.min_sample_bytes || sample.duration_ms == 0 {
            return;
        }
        let dur_s = (sample.duration_ms as f64) / 1000.0;
        let bps = ((sample.bytes as f64) * 8.0) / dur_s;
        if !bps.is_finite() || bps <= 0.0 {
            return;
        }

        let fast_alpha = (-dur_s / self.fast_half_life_s).exp();
        let slow_alpha = (-dur_s / self.slow_half_life_s).exp();

        self.fast_estimate_bps =
            fast_alpha * self.fast_estimate_bps + (1.0 - fast_alpha) * bps;
        self.fast_weight_sum = fast_alpha * self.fast_weight_sum + (1.0 - fast_alpha);

        self.slow_estimate_bps =
            slow_alpha * self.slow_estimate_bps + (1.0 - slow_alpha) * bps;
        self.slow_weight_sum = slow_alpha * self.slow_weight_sum + (1.0 - slow_alpha);

        if self.recent_bps.len() >= 12 {
            self.recent_bps.pop_front();
        }
        self.recent_bps.push_back(bps);
        self.sample_count = self.sample_count.saturating_add(1);
    }

    /// Returns the conservative dual-EWMA throughput estimate in bps (`min(fast, slow)`).
    #[must_use]
    pub fn conservative_bps(&self) -> Option<f64> {
        if self.sample_count == 0 || self.fast_weight_sum <= 0.0 || self.slow_weight_sum <= 0.0 {
            return None;
        }
        let fast = self.fast_estimate_bps / self.fast_weight_sum;
        let slow = self.slow_estimate_bps / self.slow_weight_sum;
        Some(fast.min(slow))
    }

    /// Computes coefficient of variation (stddev / mean) across recent samples (`0.0` if stable).
    #[must_use]
    pub fn oscillation_index(&self) -> f64 {
        if self.recent_bps.len() < 3 {
            return 0.0;
        }
        let n = self.recent_bps.len() as f64;
        let mean = self.recent_bps.iter().sum::<f64>() / n;
        if mean <= 0.0 {
            return 0.0;
        }
        let var = self
            .recent_bps
            .iter()
            .map(|&v| {
                let d = v - mean;
                d * d
            })
            .sum::<f64>()
            / n;
        (var.sqrt() / mean).clamp(0.0, 2.0)
    }

    /// Returns the number of accepted samples.
    #[must_use]
    pub const fn sample_count(&self) -> u64 {
        self.sample_count
    }
}

/// Root cause of a playback rebuffer stall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RebufferCause {
    NetworkUnderrun,
    SegmentTimeout,
    DecoderStall,
    QuotaEvictionGap,
    SeekMiss,
}

/// Recorded rebuffer stall event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebufferIncident {
    pub timestamp_ms: u64,
    pub duration_ms: u64,
    pub rung_id: String,
    pub buffer_level_us: i64,
    pub cause: RebufferCause,
}

/// Sliding-window rebuffer monitor detecting frequent cellular stalls and triggering hysteresis.
#[derive(Debug, Clone)]
pub struct RebufferIncidentMonitor {
    window_ms: u64,
    incidents: VecDeque<RebufferIncident>,
    total_incidents: u64,
    total_stall_ms: u64,
}

impl Default for RebufferIncidentMonitor {
    fn default() -> Self {
        Self::new(60_000)
    }
}

impl RebufferIncidentMonitor {
    /// Creates a rebuffer incident monitor with sliding window `window_ms`.
    #[must_use]
    pub fn new(window_ms: u64) -> Self {
        Self {
            window_ms: window_ms.max(5_000),
            incidents: VecDeque::new(),
            total_incidents: 0,
            total_stall_ms: 0,
        }
    }

    /// Records a rebuffer stall and prunes stale entries outside the sliding window.
    pub fn record_incident(&mut self, incident: RebufferIncident) {
        let now = incident.timestamp_ms;
        self.total_incidents = self.total_incidents.saturating_add(1);
        self.total_stall_ms = self.total_stall_ms.saturating_add(incident.duration_ms);
        self.incidents.push_back(incident);
        self.prune_before(now);
    }

    /// Removes incidents older than `now_ms - window_ms`.
    pub fn prune_before(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(self.window_ms);
        while let Some(front) = self.incidents.front() {
            if front.timestamp_ms < cutoff {
                self.incidents.pop_front();
            } else {
                break;
            }
        }
    }

    /// Returns the number of incidents inside the active sliding window at `now_ms`.
    #[must_use]
    pub fn recent_count_at(&self, now_ms: u64) -> usize {
        let cutoff = now_ms.saturating_sub(self.window_ms);
        self.incidents
            .iter()
            .filter(|i| i.timestamp_ms >= cutoff)
            .count()
    }

    /// Returns cumulative stall duration inside the active sliding window at `now_ms`.
    #[must_use]
    pub fn recent_stall_ms_at(&self, now_ms: u64) -> u64 {
        let cutoff = now_ms.saturating_sub(self.window_ms);
        self.incidents
            .iter()
            .filter(|i| i.timestamp_ms >= cutoff)
            .map(|i| i.duration_ms)
            .fold(0u64, u64::saturating_add)
    }

    /// Returns total lifetime stall count.
    #[must_use]
    pub const fn total_incidents(&self) -> u64 {
        self.total_incidents
    }

    /// Returns total lifetime stall milliseconds.
    #[must_use]
    pub const fn total_stall_ms(&self) -> u64 {
        self.total_stall_ms
    }
}

/// Configuration for `AbrRecoveryController`.
#[derive(Debug, Clone, PartialEq)]
pub struct AbrRecoveryConfig {
    /// Conservative bandwidth utilization factor (e.g. `0.75`).
    pub safety_factor: f64,
    /// Required headroom multiplier before upgrading (e.g. `1.35` = 35% above target rung).
    pub upgrade_hysteresis_factor: f64,
    /// Minimum dwell time in milliseconds before permitting an upward quality switch.
    pub min_upgrade_dwell_ms: u64,
    /// Extra dwell penalty applied after a downgrade/stall before allowing an upgrade.
    pub post_stall_upgrade_cooldown_ms: u64,
    /// Minimum buffer level in microseconds required before upgrading quality.
    pub min_upgrade_buffer_us: i64,
    /// Buffer threshold below which emergency immediate downgrade activates.
    pub panic_buffer_us: i64,
    /// Number of rungs to drop immediately on a stall if possible.
    pub stall_drop_rungs: usize,
    /// Number of recent stalls in window that trigger audio-only emergency fallback.
    pub audio_only_stall_threshold: usize,
    /// Time in audio-only emergency before probing video recovery.
    pub audio_only_recovery_dwell_ms: u64,
    /// Whether 10-bit HDR profiles are permitted on the current device.
    pub allow_10bit_hdr: bool,
}

impl Default for AbrRecoveryConfig {
    fn default() -> Self {
        Self {
            safety_factor: 0.75,
            upgrade_hysteresis_factor: 1.35,
            min_upgrade_dwell_ms: 12_000,
            post_stall_upgrade_cooldown_ms: 20_000,
            min_upgrade_buffer_us: 10_000_000,
            panic_buffer_us: 2_500_000,
            stall_drop_rungs: 2,
            audio_only_stall_threshold: 3,
            audio_only_recovery_dwell_ms: 25_000,
            allow_10bit_hdr: true,
        }
    }
}

/// Decision produced by `AbrRecoveryController`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbrSwitchDecision {
    Hold {
        rung_id: String,
        reason: String,
    },
    Downgrade {
        from_id: String,
        to_id: String,
        reason: String,
        immediate: bool,
    },
    Upgrade {
        from_id: String,
        to_id: String,
        reason: String,
    },
    EnterAudioOnlyFallback {
        from_id: String,
        to_id: String,
        reason: String,
    },
    ExitAudioOnlyFallback {
        from_id: String,
        to_id: String,
        reason: String,
    },
}

/// ABR controller combining immediate stall drops, conservative upgrade hysteresis,
/// cellular oscillation damping, 10-bit profile filtering, and audio-only emergency fallback.
#[derive(Debug, Clone)]
pub struct AbrRecoveryController {
    config: AbrRecoveryConfig,
    rungs: Vec<AbrRungSpec>,
    active_idx: usize,
    ewma: ThroughputEwmaTracker,
    incidents: RebufferIncidentMonitor,
    blacklisted_ids: HashSet<String>,
    last_switch_ms: u64,
    last_downgrade_or_stall_ms: Option<u64>,
    audio_only_entered_ms: Option<u64>,
    total_upgrades: u64,
    total_downgrades: u64,
    audio_only_entries: u64,
}

impl AbrRecoveryController {
    /// Creates an ABR recovery controller with rungs sorted ascending by bitrate.
    pub fn new(mut rungs: Vec<AbrRungSpec>, config: AbrRecoveryConfig) -> ResilienceResult<Self> {
        if rungs.is_empty() {
            return Err(StreamingResilienceError::NoViableAbrRung);
        }
        rungs.sort_by_key(|r| (r.bitrate_bps, r.height, r.width));

        // Start conservatively on a middle/lower viable video rung rather than 4K max.
        let initial_idx = rungs
            .iter()
            .position(|r| !r.is_audio_only && (config.allow_10bit_hdr || !r.hdr_10bit))
            .unwrap_or(0);

        Ok(Self {
            config,
            rungs,
            active_idx: initial_idx,
            ewma: ThroughputEwmaTracker::default(),
            incidents: RebufferIncidentMonitor::default(),
            blacklisted_ids: HashSet::new(),
            last_switch_ms: 0,
            last_downgrade_or_stall_ms: None,
            audio_only_entered_ms: None,
            total_upgrades: 0,
            total_downgrades: 0,
            audio_only_entries: 0,
        })
    }

    /// Returns the currently active ABR rung specification.
    #[must_use]
    pub fn active_rung(&self) -> &AbrRungSpec {
        &self.rungs[self.active_idx]
    }

    /// Returns all sorted rungs.
    #[must_use]
    pub fn rungs(&self) -> &[AbrRungSpec] {
        &self.rungs
    }

    /// Returns whether the controller is currently in audio-only emergency fallback.
    #[must_use]
    pub const fn is_audio_only_emergency(&self) -> bool {
        self.audio_only_entered_ms.is_some()
    }

    /// Returns the throughput EWMA tracker.
    #[must_use]
    pub const fn ewma(&self) -> &ThroughputEwmaTracker {
        &self.ewma
    }

    /// Returns the rebuffer incident monitor.
    #[must_use]
    pub const fn incidents(&self) -> &RebufferIncidentMonitor {
        &self.incidents
    }

    /// Returns total upgrade and downgrade counts `(upgrades, downgrades, audio_only_entries)`.
    #[must_use]
    pub const fn switch_counts(&self) -> (u64, u64, u64) {
        (
            self.total_upgrades,
            self.total_downgrades,
            self.audio_only_entries,
        )
    }

    /// Feeds a network throughput measurement.
    pub fn record_download_sample(&mut self, sample: ThroughputSample) {
        self.ewma.add_sample(sample);
    }

    /// Blacklists a specific rung ID (e.g., after a decoder crash on a 4K or 10-bit profile)
    /// and immediately steps down if it was active.
    pub fn blacklist_rung(&mut self, rung_id: &str, now_ms: u64) -> Option<AbrSwitchDecision> {
        self.blacklisted_ids.insert(rung_id.to_string());
        if self.rungs[self.active_idx].id == rung_id {
            let from_id = rung_id.to_string();
            if let Some(new_idx) = self.find_lower_viable_idx(self.active_idx, true) {
                self.active_idx = new_idx;
                self.last_switch_ms = now_ms;
                self.last_downgrade_or_stall_ms = Some(now_ms);
                self.total_downgrades = self.total_downgrades.saturating_add(1);
                return Some(AbrSwitchDecision::Downgrade {
                    from_id,
                    to_id: self.rungs[new_idx].id.clone(),
                    reason: "active rung blacklisted".to_string(),
                    immediate: true,
                });
            }
        }
        None
    }

    /// Sets whether 10-bit HDR rungs are allowed (e.g. disabled after `UNSUPPORTED_PROFILE_10BIT`).
    pub fn set_allow_10bit_hdr(&mut self, allow: bool, now_ms: u64) -> Option<AbrSwitchDecision> {
        self.config.allow_10bit_hdr = allow;
        if !allow && self.rungs[self.active_idx].hdr_10bit {
            let from_id = self.rungs[self.active_idx].id.clone();
            if let Some(new_idx) = self.find_best_viable_idx_below_bps(
                self.rungs[self.active_idx].bitrate_bps,
                true,
            ) {
                self.active_idx = new_idx;
                self.last_switch_ms = now_ms;
                self.last_downgrade_or_stall_ms = Some(now_ms);
                self.total_downgrades = self.total_downgrades.saturating_add(1);
                return Some(AbrSwitchDecision::Downgrade {
                    from_id,
                    to_id: self.rungs[new_idx].id.clone(),
                    reason: "filtered 10-bit HDR rung".to_string(),
                    immediate: true,
                });
            }
        }
        None
    }

    fn is_rung_eligible(&self, rung: &AbrRungSpec, allow_audio_only: bool) -> bool {
        if self.blacklisted_ids.contains(&rung.id) {
            return false;
        }
        if !self.config.allow_10bit_hdr && rung.hdr_10bit {
            return false;
        }
        if !allow_audio_only && rung.is_audio_only {
            return false;
        }
        true
    }

    fn find_lower_viable_idx(&self, from_idx: usize, allow_audio_only: bool) -> Option<usize> {
        (0..from_idx)
            .rev()
            .find(|&i| self.is_rung_eligible(&self.rungs[i], allow_audio_only))
    }

    fn find_best_viable_idx_below_bps(
        &self,
        max_bps: u64,
        allow_audio_only: bool,
    ) -> Option<usize> {
        self.rungs
            .iter()
            .enumerate()
            .rev()
            .find(|(_, r)| r.bitrate_bps <= max_bps && self.is_rung_eligible(r, allow_audio_only))
            .map(|(i, _)| i)
    }

    fn find_audio_only_idx(&self) -> Option<usize> {
        self.rungs
            .iter()
            .enumerate()
            .filter(|(_, r)| r.is_audio_only && !self.blacklisted_ids.contains(&r.id))
            .max_by_key(|(_, r)| r.bitrate_bps)
            .map(|(i, _)| i)
    }

    /// Handles an observed rebuffer stall, immediately downgrading bitrate or entering
    /// audio-only emergency mode when repeated stalls occur.
    pub fn on_rebuffer_stall(
        &mut self,
        duration_ms: u64,
        buffer_level_us: i64,
        cause: RebufferCause,
        now_ms: u64,
    ) -> AbrSwitchDecision {
        let from_id = self.rungs[self.active_idx].id.clone();
        self.incidents.record_incident(RebufferIncident {
            timestamp_ms: now_ms,
            duration_ms,
            rung_id: from_id.clone(),
            buffer_level_us,
            cause,
        });
        self.last_downgrade_or_stall_ms = Some(now_ms);

        let recent_stalls = self.incidents.recent_count_at(now_ms);
        if recent_stalls >= self.config.audio_only_stall_threshold
            && let Some(audio_idx) = self.find_audio_only_idx()
            && self.active_idx != audio_idx
        {
            self.active_idx = audio_idx;
            self.last_switch_ms = now_ms;
            self.audio_only_entered_ms = Some(now_ms);
            self.audio_only_entries = self.audio_only_entries.saturating_add(1);
            self.total_downgrades = self.total_downgrades.saturating_add(1);
            return AbrSwitchDecision::EnterAudioOnlyFallback {
                from_id,
                to_id: self.rungs[audio_idx].id.clone(),
                reason: format!(
                    "entered audio-only fallback after {recent_stalls} stalls in window"
                ),
            };
        }

        // Drop by configured stall_drop_rungs (or to lowest sustainable video rung).
        let mut target_idx = self.active_idx;
        for _ in 0..self.config.stall_drop_rungs.max(1) {
            if let Some(lower) = self.find_lower_viable_idx(target_idx, false) {
                target_idx = lower;
            } else {
                break;
            }
        }

        if target_idx < self.active_idx {
            self.active_idx = target_idx;
            self.last_switch_ms = now_ms;
            self.total_downgrades = self.total_downgrades.saturating_add(1);
            return AbrSwitchDecision::Downgrade {
                from_id,
                to_id: self.rungs[target_idx].id.clone(),
                reason: format!("immediate stall drop ({cause:?}, buffer={buffer_level_us}us)"),
                immediate: true,
            };
        }

        AbrSwitchDecision::Hold {
            rung_id: from_id,
            reason: "already at lowest viable rung during stall".to_string(),
        }
    }

    /// Evaluates the next ABR rung before fetching the next segment, enforcing anti-ping-pong hysteresis.
    pub fn evaluate_next_segment(&mut self, buffer_level_us: i64, now_ms: u64) -> AbrSwitchDecision {
        let current_rung = &self.rungs[self.active_idx];
        let from_id = current_rung.id.clone();

        // Check audio-only emergency exit eligibility.
        if let Some(entered_ms) = self.audio_only_entered_ms {
            let dwell = now_ms.saturating_sub(entered_ms);
            let recent_stalls = self.incidents.recent_count_at(now_ms);
            if dwell >= self.config.audio_only_recovery_dwell_ms
                && recent_stalls < self.config.audio_only_stall_threshold
                && buffer_level_us >= self.config.min_upgrade_buffer_us
                && let Some(est_bps) = self.ewma.conservative_bps()
            {
                let lowest_video = self
                    .rungs
                    .iter()
                    .enumerate()
                    .find(|(_, r)| !r.is_audio_only && self.is_rung_eligible(r, false))
                    .map(|(i, _)| i);
                if let Some(vid_idx) = lowest_video {
                    let needed = (self.rungs[vid_idx].bitrate_bps as f64)
                        * self.config.upgrade_hysteresis_factor;
                    if est_bps >= needed {
                        self.active_idx = vid_idx;
                        self.audio_only_entered_ms = None;
                        self.last_switch_ms = now_ms;
                        self.total_upgrades = self.total_upgrades.saturating_add(1);
                        return AbrSwitchDecision::ExitAudioOnlyFallback {
                            from_id,
                            to_id: self.rungs[vid_idx].id.clone(),
                            reason: "bandwidth and buffer recovered from audio-only emergency"
                                .to_string(),
                        };
                    }
                }
            }
            return AbrSwitchDecision::Hold {
                rung_id: from_id,
                reason: "staying in audio-only emergency dwell".to_string(),
            };
        }

        let Some(est_bps) = self.ewma.conservative_bps() else {
            return AbrSwitchDecision::Hold {
                rung_id: from_id,
                reason: "awaiting initial throughput samples".to_string(),
            };
        };

        let safe_bw = est_bps * self.config.safety_factor;
        let oscillation = self.ewma.oscillation_index();
        // Amplify upgrade hysteresis on oscillating cellular connections (e.g. 1.35 -> up to ~1.95).
        let effective_hysteresis = self.config.upgrade_hysteresis_factor + oscillation * 0.45;

        // 1. Panic buffer or insufficient bandwidth -> fast downgrade.
        if buffer_level_us <= self.config.panic_buffer_us
            || (current_rung.bitrate_bps as f64) > safe_bw
        {
            let target_bps = if buffer_level_us <= self.config.panic_buffer_us {
                (safe_bw * 0.70) as u64
            } else {
                safe_bw as u64
            };
            if let Some(lower_idx) = self.find_best_viable_idx_below_bps(target_bps, false)
                && lower_idx < self.active_idx
            {
                self.active_idx = lower_idx;
                self.last_switch_ms = now_ms;
                self.last_downgrade_or_stall_ms = Some(now_ms);
                self.total_downgrades = self.total_downgrades.saturating_add(1);
                return AbrSwitchDecision::Downgrade {
                    from_id,
                    to_id: self.rungs[lower_idx].id.clone(),
                    reason: format!(
                        "bw={est_bps:.0}bps safe={safe_bw:.0}bps buffer={buffer_level_us}us"
                    ),
                    immediate: buffer_level_us <= self.config.panic_buffer_us,
                };
            }
            if let Some(lower_idx) = self.find_lower_viable_idx(self.active_idx, false)
                && buffer_level_us <= self.config.panic_buffer_us
            {
                self.active_idx = lower_idx;
                self.last_switch_ms = now_ms;
                self.last_downgrade_or_stall_ms = Some(now_ms);
                self.total_downgrades = self.total_downgrades.saturating_add(1);
                return AbrSwitchDecision::Downgrade {
                    from_id,
                    to_id: self.rungs[lower_idx].id.clone(),
                    reason: "panic buffer floor downgrade".to_string(),
                    immediate: true,
                };
            }
            return AbrSwitchDecision::Hold {
                rung_id: from_id,
                reason: "already at lowest viable video rung".to_string(),
            };
        }

        // 2. Conservative upgrade evaluation with dwell, post-stall cooldown, and buffer floor.
        let dwell_ok = now_ms.saturating_sub(self.last_switch_ms) >= self.config.min_upgrade_dwell_ms;
        let cooldown_ok = self.last_downgrade_or_stall_ms.is_none_or(|t| {
            now_ms.saturating_sub(t) >= self.config.post_stall_upgrade_cooldown_ms
        });
        let buffer_ok = buffer_level_us >= self.config.min_upgrade_buffer_us;

        if dwell_ok && cooldown_ok && buffer_ok {
            // Step up at most one viable rung at a time to avoid 240p -> 4K overshoots.
            let next_video = ((self.active_idx + 1)..self.rungs.len())
                .find(|&i| self.is_rung_eligible(&self.rungs[i], false));
            if let Some(next_idx) = next_video {
                let candidate = &self.rungs[next_idx];
                let required_bps = (candidate.bitrate_bps as f64) * effective_hysteresis;
                if est_bps >= required_bps && buffer_level_us >= candidate.min_buffer_us {
                    self.active_idx = next_idx;
                    self.last_switch_ms = now_ms;
                    self.total_upgrades = self.total_upgrades.saturating_add(1);
                    return AbrSwitchDecision::Upgrade {
                        from_id,
                        to_id: candidate.id.clone(),
                        reason: format!(
                            "hysteresis satisfied ({est_bps:.0} >= {required_bps:.0}, osc={oscillation:.2})"
                        ),
                    };
                }
            }
        }

        AbrSwitchDecision::Hold {
            rung_id: from_id,
            reason: "holding quality within hysteresis band".to_string(),
        }
    }
}

/// A single Random Access Point (IDR keyframe) indexed for seek snapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyframeIndexEntry {
    pub pts_us: i64,
    pub dts_us: i64,
    pub byte_offset: u64,
    pub byte_size: u32,
    pub segment_seq: u64,
}

/// Strategy for snapping a user seek timestamp onto a keyframe boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekSnapMode {
    /// Always snap to the latest keyframe at or before `target_us` (exact frame decode start).
    PreviousKeyframe,
    /// Snap to the closest keyframe (preferring previous on ties).
    NearestKeyframe,
    /// Prefer forward keyframe if within `max_forward_us`, otherwise fall back to previous.
    PreferForwardWithin { max_forward_us: i64 },
}

/// Sorted GOP keyframe index enabling O(log N) seek snapping so seeks never land mid-GOP.
#[derive(Debug, Clone, Default)]
pub struct GopSeekIndex {
    entries: Vec<KeyframeIndexEntry>,
}

impl GopSeekIndex {
    /// Creates an empty GOP keyframe index.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a keyframe entry maintaining `pts_us` sorted order (deduplicating identical `pts_us`).
    pub fn insert(&mut self, entry: KeyframeIndexEntry) {
        match self.entries.binary_search_by_key(&entry.pts_us, |e| e.pts_us) {
            Ok(idx) => {
                self.entries[idx] = entry;
            }
            Err(idx) => {
                self.entries.insert(idx, entry);
            }
        }
    }

    /// Removes entries strictly before `min_pts_us` (e.g. synchronized with MSE back-buffer eviction).
    pub fn prune_before(&mut self, min_pts_us: i64) -> usize {
        let cut = self.entries.partition_point(|e| e.pts_us < min_pts_us);
        if cut > 0 {
            self.entries.drain(0..cut);
        }
        cut
    }

    /// Snaps `target_us` to a keyframe entry using `mode`.
    #[must_use]
    pub fn snap_seek(&self, target_us: i64, mode: SeekSnapMode) -> Option<KeyframeIndexEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let pos = self.entries.partition_point(|e| e.pts_us <= target_us);
        let prev = pos.checked_sub(1).map(|i| self.entries[i]);
        let next = self.entries.get(pos).copied();

        match mode {
            SeekSnapMode::PreviousKeyframe => prev.or(next),
            SeekSnapMode::NearestKeyframe => match (prev, next) {
                (Some(p), Some(n)) => {
                    let dist_p = target_us.abs_diff(p.pts_us);
                    let dist_n = target_us.abs_diff(n.pts_us);
                    if dist_p <= dist_n { Some(p) } else { Some(n) }
                }
                (Some(p), None) => Some(p),
                (None, Some(n)) => Some(n),
                (None, None) => None,
            },
            SeekSnapMode::PreferForwardWithin { max_forward_us } => {
                if let Some(n) = next
                    && n.pts_us.saturating_sub(target_us) <= max_forward_us.max(0)
                {
                    return Some(n);
                }
                prev.or(next)
            }
        }
    }

    /// Returns all indexed keyframes.
    #[must_use]
    pub fn entries(&self) -> &[KeyframeIndexEntry] {
        &self.entries
    }

    /// Returns the number of indexed keyframes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true if the index is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ============================================================================
// Section 4: Corrupt ISO-BMFF / fMP4 & WebM Box/NAL Sanitizing Scanner
// ============================================================================

/// Size encoding kind of an ISO-BMFF box header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizeKind {
    Standard32(u32),
    Extended64(u64),
    ToEofZero,
}

/// Parsed ISO-BMFF box header with explicit bounds and corruption flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fmp4BoxHeader {
    pub fourcc: [u8; 4],
    pub offset: usize,
    pub header_size: usize,
    pub declared_size: u64,
    pub payload_offset: usize,
    pub payload_size: usize,
    pub size_kind: BoxSizeKind,
    pub is_truncated: bool,
    pub is_oversized: bool,
}

impl Fmp4BoxHeader {
    /// Returns the FourCC as an ASCII lossy string (replacing non-printable bytes with `.`).
    #[must_use]
    pub fn fourcc_ascii(&self) -> String {
        self.fourcc
            .iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '.'
                }
            })
            .collect()
    }

    /// Returns true if this box is a container box that may hold child boxes.
    #[must_use]
    pub fn is_container_box(&self) -> bool {
        matches!(
            &self.fourcc,
            b"moov"
                | b"trak"
                | b"mdia"
                | b"minf"
                | b"stbl"
                | b"mvex"
                | b"moof"
                | b"traf"
                | b"edts"
                | b"dinf"
                | b"sinf"
                | b"schi"
                | b"udta"
        )
    }
}

/// Parsed WebM / Matroska EBML element header with explicit bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebmEbmlElement {
    pub id: u64,
    pub id_len: usize,
    pub data_size: Option<u64>,
    pub size_len: usize,
    pub offset: usize,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub is_unknown_size: bool,
    pub is_truncated: bool,
}

/// Parsed WebM `SimpleBlock` or `Block` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebmSimpleBlockHeader {
    pub track_number: u64,
    pub relative_timecode: i16,
    pub keyframe: bool,
    pub invisible: bool,
    pub lacing: u8,
    pub discardable: bool,
    pub header_len: usize,
}

/// Container or bitstream format scanned by `ContainerSanitizer` / `H264NalSanitizer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SanitizedFormat {
    Fmp4,
    WebM,
    H264AnnexB,
    H264Avcc,
}

impl SanitizedFormat {
    /// Returns a canonical lowercase format name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fmp4 => "fmp4",
            Self::WebM => "webm",
            Self::H264AnnexB => "h264_annex_b",
            Self::H264Avcc => "h264_avcc",
        }
    }
}

/// Specific anomaly detected while scanning untrusted container or NAL payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerAnomalyKind {
    TruncatedBoxHeader,
    InvalidBoxSize { declared: u64, min_header: usize },
    OversizedBox { declared: u64, available: usize },
    MaxNestingDepthExceeded { depth: usize },
    MalformedTrunSampleCount { declared: u32, max_possible: usize },
    NegativeCtsOffset { track_id: u32, sample_index: usize, raw_i32: i32 },
    TruncatedMdatPayload { declared: usize, available: usize },
    CorruptEbmlVint,
    OversizedEbmlElement { id: u64, declared: u64, available: usize },
    TruncatedWebmBlock,
    InvalidWebmLacing { lacing_mode: u8 },
    MalformedNalLengthPrefix { declared_len: u32, remaining: usize },
    EmptyNalUnit,
    ForbiddenZeroBitSet { nal_type: u8 },
    InvalidSpsPpsLength { kind: &'static str, len: usize },
    OomAllocationGuardTriggered { requested: u64, cap: usize },
}

/// Detailed anomaly record produced by the container/NAL sanitizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerAnomaly {
    pub offset: usize,
    pub kind: ContainerAnomalyKind,
    pub severity: ResilienceSeverity,
    pub detail: String,
}

/// Contiguous byte range `[start, end)` classified as valid or skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidByteSpan {
    pub start: usize,
    pub end: usize,
    pub label: String,
}

impl ValidByteSpan {
    /// Length in bytes (`end - start`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Returns true if span covers zero bytes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.start >= self.end
    }
}

/// Summary report returned by container and NAL sanitizing scanners.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedChunkReport {
    pub format: SanitizedFormat,
    pub input_len: usize,
    pub valid_spans: Vec<ValidByteSpan>,
    pub skipped_spans: Vec<ValidByteSpan>,
    pub anomalies: Vec<ContainerAnomaly>,
    pub boxes_inspected: usize,
    pub samples_inspected: usize,
    pub nal_units_inspected: usize,
    pub negative_cts_fixed: usize,
    pub recoverable: bool,
}

impl SanitizedChunkReport {
    /// Returns true if no anomalies were detected.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.anomalies.is_empty()
    }

    /// Returns total valid bytes across `valid_spans`.
    #[must_use]
    pub fn valid_bytes(&self) -> usize {
        self.valid_spans
            .iter()
            .map(ValidByteSpan::len)
            .fold(0usize, usize::saturating_add)
    }

    /// Returns ratio of valid bytes to `input_len` in `0.0..=1.0`.
    #[must_use]
    pub fn healthy_byte_ratio(&self) -> f64 {
        if self.input_len == 0 {
            return 1.0;
        }
        (self.valid_bytes() as f64 / self.input_len as f64).clamp(0.0, 1.0)
    }
}

/// Sanitized H.264 NAL unit metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SanitizedNalUnit {
    pub offset: usize,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub nal_type: u8,
    pub nal_ref_idc: u8,
    pub forbidden_zero_bit: bool,
    pub is_idr: bool,
    pub is_sps: bool,
    pub is_pps: bool,
}

/// Bounds-checked H.264 Annex-B / AVCC NAL unit and decoder config sanitizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264NalSanitizer {
    /// Maximum permitted bytes for a single NAL unit (guards against `u32` OOM traps).
    pub max_nal_bytes: usize,
    /// Maximum permitted length for SPS/PPS NAL units.
    pub max_sps_pps_bytes: usize,
    /// Whether NAL units with `forbidden_zero_bit == 1` are dropped during clean extraction.
    pub drop_forbidden_zero_bit: bool,
}

impl Default for H264NalSanitizer {
    fn default() -> Self {
        Self {
            max_nal_bytes: 4 * 1024 * 1024,
            max_sps_pps_bytes: 4096,
            drop_forbidden_zero_bit: true,
        }
    }
}

impl H264NalSanitizer {
    /// Scans an Annex-B H.264 byte stream (`0x000001` or `0x00000001` start codes).
    #[must_use]
    pub fn scan_annex_b(&self, data: &[u8]) -> (Vec<SanitizedNalUnit>, Vec<ContainerAnomaly>) {
        let mut units = Vec::new();
        let mut anomalies = Vec::new();
        let start_positions = find_annex_b_start_codes(data);
        if start_positions.is_empty() {
            if !data.is_empty() {
                anomalies.push(ContainerAnomaly {
                    offset: 0,
                    kind: ContainerAnomalyKind::MalformedNalLengthPrefix {
                        declared_len: data.len() as u32,
                        remaining: data.len(),
                    },
                    severity: ResilienceSeverity::Degraded,
                    detail: "no Annex-B start code found in non-empty buffer".to_string(),
                });
            }
            return (units, anomalies);
        }

        if start_positions[0].0 > 0 {
            anomalies.push(ContainerAnomaly {
                offset: 0,
                kind: ContainerAnomalyKind::EmptyNalUnit,
                severity: ResilienceSeverity::Warning,
                detail: format!(
                    "skipping {} leading junk bytes before first Annex-B start code",
                    start_positions[0].0
                ),
            });
        }

        for idx in 0..start_positions.len() {
            let (sc_offset, sc_len) = start_positions[idx];
            let payload_offset = sc_offset + sc_len;
            let payload_end = start_positions
                .get(idx + 1)
                .map_or(data.len(), |&(next_sc, _)| next_sc);
            let payload_len = payload_end.saturating_sub(payload_offset);

            self.inspect_single_nal(
                data,
                sc_offset,
                payload_offset,
                payload_len,
                &mut units,
                &mut anomalies,
            );
        }

        (units, anomalies)
    }

    /// Scans length-prefixed AVCC H.264 sample payloads (`length_size` must be `1`, `2`, or `4`).
    #[must_use]
    pub fn scan_avcc_samples(
        &self,
        data: &[u8],
        length_size: u8,
    ) -> (Vec<SanitizedNalUnit>, Vec<ContainerAnomaly>) {
        let mut units = Vec::new();
        let mut anomalies = Vec::new();

        if !matches!(length_size, 1 | 2 | 4) {
            anomalies.push(ContainerAnomaly {
                offset: 0,
                kind: ContainerAnomalyKind::MalformedNalLengthPrefix {
                    declared_len: u32::from(length_size),
                    remaining: data.len(),
                },
                severity: ResilienceSeverity::Critical,
                detail: format!("invalid AVCC NAL length_size={length_size}"),
            });
            return (units, anomalies);
        }

        let prefix_len = usize::from(length_size);
        let mut cursor = 0usize;
        while cursor < data.len() {
            let remaining_hdr = data.len() - cursor;
            if remaining_hdr < prefix_len {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::MalformedNalLengthPrefix {
                        declared_len: 0,
                        remaining: remaining_hdr,
                    },
                    severity: ResilienceSeverity::Degraded,
                    detail: format!(
                        "truncated {prefix_len}-byte AVCC length prefix at offset {cursor}"
                    ),
                });
                break;
            }

            let nal_len: u32 = match length_size {
                1 => u32::from(data[cursor]),
                2 => u32::from(u16::from_be_bytes([data[cursor], data[cursor + 1]])),
                4 => u32::from_be_bytes([
                    data[cursor],
                    data[cursor + 1],
                    data[cursor + 2],
                    data[cursor + 3],
                ]),
                _ => 0,
            };

            let payload_offset = cursor + prefix_len;
            let remaining_payload = data.len() - payload_offset;

            if nal_len == 0 {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::EmptyNalUnit,
                    severity: ResilienceSeverity::Warning,
                    detail: format!("zero-length AVCC NAL unit at offset {cursor}"),
                });
                cursor = payload_offset;
                continue;
            }

            if (nal_len as usize) > self.max_nal_bytes {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::OomAllocationGuardTriggered {
                        requested: u64::from(nal_len),
                        cap: self.max_nal_bytes,
                    },
                    severity: ResilienceSeverity::Critical,
                    detail: format!(
                        "AVCC NAL declared {nal_len} bytes exceeding max_nal_bytes {}",
                        self.max_nal_bytes
                    ),
                });
                break;
            }

            if (nal_len as usize) > remaining_payload {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::MalformedNalLengthPrefix {
                        declared_len: nal_len,
                        remaining: remaining_payload,
                    },
                    severity: ResilienceSeverity::Degraded,
                    detail: format!(
                        "truncated AVCC NAL at {cursor}: declared {nal_len} > remaining {remaining_payload}"
                    ),
                });
                break;
            }

            let len_usize = nal_len as usize;
            self.inspect_single_nal(
                data,
                cursor,
                payload_offset,
                len_usize,
                &mut units,
                &mut anomalies,
            );
            cursor = payload_offset + len_usize;
        }

        (units, anomalies)
    }

    fn inspect_single_nal(
        &self,
        data: &[u8],
        nal_offset: usize,
        payload_offset: usize,
        payload_len: usize,
        units: &mut Vec<SanitizedNalUnit>,
        anomalies: &mut Vec<ContainerAnomaly>,
    ) {
        if payload_len == 0 || payload_offset >= data.len() {
            anomalies.push(ContainerAnomaly {
                offset: nal_offset,
                kind: ContainerAnomalyKind::EmptyNalUnit,
                severity: ResilienceSeverity::Warning,
                detail: format!("empty NAL unit at offset {nal_offset}"),
            });
            return;
        }
        if payload_len > self.max_nal_bytes {
            anomalies.push(ContainerAnomaly {
                offset: nal_offset,
                kind: ContainerAnomalyKind::OomAllocationGuardTriggered {
                    requested: payload_len as u64,
                    cap: self.max_nal_bytes,
                },
                severity: ResilienceSeverity::Critical,
                detail: format!(
                    "NAL unit at {nal_offset} length {payload_len} exceeds cap {}",
                    self.max_nal_bytes
                ),
            });
            return;
        }

        let header = data[payload_offset];
        let forbidden_zero_bit = (header & 0x80) != 0;
        let nal_ref_idc = (header >> 5) & 0x03;
        let nal_type = header & 0x1F;
        let is_idr = nal_type == 5;
        let is_sps = nal_type == 7;
        let is_pps = nal_type == 8;

        if forbidden_zero_bit {
            anomalies.push(ContainerAnomaly {
                offset: payload_offset,
                kind: ContainerAnomalyKind::ForbiddenZeroBitSet { nal_type },
                severity: ResilienceSeverity::Warning,
                detail: format!(
                    "H.264 NAL forbidden_zero_bit=1 at {payload_offset} (type={nal_type})"
                ),
            });
        }

        if (is_sps || is_pps) && payload_len > self.max_sps_pps_bytes {
            anomalies.push(ContainerAnomaly {
                offset: payload_offset,
                kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                    kind: if is_sps { "SPS" } else { "PPS" },
                    len: payload_len,
                },
                severity: ResilienceSeverity::Degraded,
                detail: format!(
                    "oversized {} NAL ({payload_len} > {})",
                    if is_sps { "SPS" } else { "PPS" },
                    self.max_sps_pps_bytes
                ),
            });
            return;
        }

        units.push(SanitizedNalUnit {
            offset: nal_offset,
            payload_offset,
            payload_len,
            nal_type,
            nal_ref_idc,
            forbidden_zero_bit,
            is_idr,
            is_sps,
            is_pps,
        });
    }

    /// Validates an `AVCDecoderConfigurationRecord` (`avcC`) without allocating declared SPS/PPS sizes.
    #[must_use]
    pub fn validate_avcc_decoder_config(&self, record: &[u8]) -> Vec<ContainerAnomaly> {
        let mut anomalies = Vec::new();
        if record.len() < 7 {
            anomalies.push(ContainerAnomaly {
                offset: 0,
                kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                    kind: "avcC",
                    len: record.len(),
                },
                severity: ResilienceSeverity::Critical,
                detail: format!("AVCDecoderConfigurationRecord too short ({} < 7)", record.len()),
            });
            return anomalies;
        }
        if record[0] != 1 {
            anomalies.push(ContainerAnomaly {
                offset: 0,
                kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                    kind: "avcC_version",
                    len: usize::from(record[0]),
                },
                severity: ResilienceSeverity::Degraded,
                detail: format!("unexpected avcC configurationVersion {}", record[0]),
            });
        }
        let len_size_minus_one = record[4] & 0x03;
        if len_size_minus_one == 2 {
            anomalies.push(ContainerAnomaly {
                offset: 4,
                kind: ContainerAnomalyKind::MalformedNalLengthPrefix {
                    declared_len: 3,
                    remaining: record.len() - 4,
                },
                severity: ResilienceSeverity::Degraded,
                detail: "invalid AVCC lengthSizeMinusOne=2 (3-byte NAL prefix unsupported)".to_string(),
            });
        }

        let num_sps = usize::from(record[5] & 0x1F);
        let mut cursor = 6usize;
        for idx in 0..num_sps {
            if cursor + 2 > record.len() {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                        kind: "SPS_header",
                        len: record.len() - cursor,
                    },
                    severity: ResilienceSeverity::Critical,
                    detail: format!("truncated SPS #{idx} length header"),
                });
                return anomalies;
            }
            let sps_len = usize::from(u16::from_be_bytes([record[cursor], record[cursor + 1]]));
            cursor += 2;
            if sps_len == 0 || sps_len > self.max_sps_pps_bytes || cursor + sps_len > record.len() {
                anomalies.push(ContainerAnomaly {
                    offset: cursor - 2,
                    kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                        kind: "SPS",
                        len: sps_len,
                    },
                    severity: ResilienceSeverity::Critical,
                    detail: format!(
                        "malformed SPS #{idx} length {sps_len} (remaining {})",
                        record.len().saturating_sub(cursor)
                    ),
                });
                return anomalies;
            }
            cursor += sps_len;
        }

        if cursor >= record.len() {
            anomalies.push(ContainerAnomaly {
                offset: cursor,
                kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                    kind: "PPS_count",
                    len: 0,
                },
                severity: ResilienceSeverity::Critical,
                detail: "missing numOfPictureParameterSets byte in avcC".to_string(),
            });
            return anomalies;
        }

        let num_pps = usize::from(record[cursor]);
        cursor += 1;
        for idx in 0..num_pps {
            if cursor + 2 > record.len() {
                anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                        kind: "PPS_header",
                        len: record.len() - cursor,
                    },
                    severity: ResilienceSeverity::Critical,
                    detail: format!("truncated PPS #{idx} length header"),
                });
                return anomalies;
            }
            let pps_len = usize::from(u16::from_be_bytes([record[cursor], record[cursor + 1]]));
            cursor += 2;
            if pps_len == 0 || pps_len > self.max_sps_pps_bytes || cursor + pps_len > record.len() {
                anomalies.push(ContainerAnomaly {
                    offset: cursor - 2,
                    kind: ContainerAnomalyKind::InvalidSpsPpsLength {
                        kind: "PPS",
                        len: pps_len,
                    },
                    severity: ResilienceSeverity::Critical,
                    detail: format!(
                        "malformed PPS #{idx} length {pps_len} (remaining {})",
                        record.len().saturating_sub(cursor)
                    ),
                });
                return anomalies;
            }
            cursor += pps_len;
        }

        anomalies
    }

    /// Scans Annex-B data and extracts only clean, valid NAL units with 4-byte start codes.
    #[must_use]
    pub fn extract_clean_annex_b(&self, data: &[u8]) -> (Vec<u8>, SanitizedChunkReport) {
        let (units, anomalies) = self.scan_annex_b(data);
        let mut clean = Vec::with_capacity(data.len().min(self.max_nal_bytes));
        let mut valid_spans = Vec::new();
        let mut skipped_spans = Vec::new();

        for unit in &units {
            if self.drop_forbidden_zero_bit && unit.forbidden_zero_bit {
                skipped_spans.push(ValidByteSpan {
                    start: unit.offset,
                    end: unit.payload_offset + unit.payload_len,
                    label: format!("nal_type_{}_forbidden_bit", unit.nal_type),
                });
                continue;
            }
            clean.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            clean.extend_from_slice(&data[unit.payload_offset..unit.payload_offset + unit.payload_len]);
            valid_spans.push(ValidByteSpan {
                start: unit.offset,
                end: unit.payload_offset + unit.payload_len,
                label: format!("nal_type_{}", unit.nal_type),
            });
        }

        let recoverable = !valid_spans.is_empty();
        let report = SanitizedChunkReport {
            format: SanitizedFormat::H264AnnexB,
            input_len: data.len(),
            valid_spans,
            skipped_spans,
            anomalies,
            boxes_inspected: 0,
            samples_inspected: 0,
            nal_units_inspected: units.len(),
            negative_cts_fixed: 0,
            recoverable,
        };
        (clean, report)
    }
}

fn find_annex_b_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut positions = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 4 <= data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                positions.push((i, 4));
                i += 4;
                continue;
            }
            if data[i + 2] == 0x01 {
                positions.push((i, 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    positions
}

/// Pure-Rust bounds-checked scanner & sanitizer for untrusted ISO-BMFF/fMP4 and WebM chunks.
///
/// Prevents integer overflows, OOM `Vec::with_capacity(declared_size)` panics, truncated box
/// reads, negative `trun` composition time offsets, and corrupt WebM EBML VINTs/SimpleBlocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerSanitizer {
    pub max_box_depth: usize,
    pub max_trun_samples_per_box: u32,
    pub max_allocation_guard_bytes: usize,
    pub clamp_negative_cts_to_zero: bool,
    pub nal_sanitizer: H264NalSanitizer,
}

impl Default for ContainerSanitizer {
    fn default() -> Self {
        Self {
            max_box_depth: DEFAULT_MAX_CONTAINER_DEPTH,
            max_trun_samples_per_box: 250_000,
            max_allocation_guard_bytes: DEFAULT_MAX_CONTAINER_ALLOC_BYTES,
            clamp_negative_cts_to_zero: true,
            nal_sanitizer: H264NalSanitizer::default(),
        }
    }
}

struct Fmp4ScanState<'a> {
    report: &'a mut SanitizedChunkReport,
    cts_patch_offsets: Option<&'a mut Vec<usize>>,
}

impl ContainerSanitizer {
    /// Parses a single ISO-BMFF box header at `offset` within `data`, never panicking or allocating.
    pub fn parse_fmp4_box_header(
        &self,
        data: &[u8],
        offset: usize,
    ) -> Result<Fmp4BoxHeader, ContainerAnomaly> {
        let remaining = data.len().saturating_sub(offset);
        if remaining < 8 {
            return Err(ContainerAnomaly {
                offset,
                kind: ContainerAnomalyKind::TruncatedBoxHeader,
                severity: ResilienceSeverity::Degraded,
                detail: format!("only {remaining} bytes left for ISO-BMFF box header at {offset}"),
            });
        }

        let size32 = u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]);
        let fourcc = [
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ];

        let (header_size, declared_size, size_kind) = match size32 {
            0 => (8usize, remaining as u64, BoxSizeKind::ToEofZero),
            1 => {
                if remaining < 16 {
                    return Err(ContainerAnomaly {
                        offset,
                        kind: ContainerAnomalyKind::TruncatedBoxHeader,
                        severity: ResilienceSeverity::Degraded,
                        detail: format!(
                            "extended 64-bit box header truncated at {offset} (remaining {remaining})"
                        ),
                    });
                }
                let ext_size = u64::from_be_bytes([
                    data[offset + 8],
                    data[offset + 9],
                    data[offset + 10],
                    data[offset + 11],
                    data[offset + 12],
                    data[offset + 13],
                    data[offset + 14],
                    data[offset + 15],
                ]);
                (16usize, ext_size, BoxSizeKind::Extended64(ext_size))
            }
            n => (8usize, u64::from(n), BoxSizeKind::Standard32(n)),
        };

        if declared_size < (header_size as u64) {
            return Err(ContainerAnomaly {
                offset,
                kind: ContainerAnomalyKind::InvalidBoxSize {
                    declared: declared_size,
                    min_header: header_size,
                },
                severity: ResilienceSeverity::Critical,
                detail: format!(
                    "box '{}' at {offset} declared size {declared_size} < header {header_size}",
                    String::from_utf8_lossy(&fourcc)
                ),
            });
        }

        let payload_offset = offset + header_size;
        let max_payload = data.len() - payload_offset;
        let wanted_payload = declared_size - (header_size as u64);
        let is_oversized = wanted_payload > (max_payload as u64);
        let payload_size = if is_oversized {
            max_payload
        } else {
            wanted_payload as usize
        };

        Ok(Fmp4BoxHeader {
            fourcc,
            offset,
            header_size,
            declared_size,
            payload_offset,
            payload_size,
            size_kind,
            is_truncated: is_oversized,
            is_oversized,
        })
    }

    /// Scans an untrusted ISO-BMFF / fMP4 byte chunk without panicking or OOM-allocating.
    #[must_use]
    pub fn scan_fmp4(&self, data: &[u8]) -> SanitizedChunkReport {
        let mut report = SanitizedChunkReport {
            format: SanitizedFormat::Fmp4,
            input_len: data.len(),
            valid_spans: Vec::new(),
            skipped_spans: Vec::new(),
            anomalies: Vec::new(),
            boxes_inspected: 0,
            samples_inspected: 0,
            nal_units_inspected: 0,
            negative_cts_fixed: 0,
            recoverable: false,
        };

        let mut state = Fmp4ScanState {
            report: &mut report,
            cts_patch_offsets: None,
        };
        self.scan_fmp4_range(data, 0, data.len(), 0, None, &mut state);
        report.recoverable = !report.valid_spans.is_empty();
        report
    }

    /// Produces a sanitized copy of an fMP4 chunk:
    /// - Drops truncated trailing or corrupt boxes cleanly.
    /// - Clamps negative `trun` v1 composition-time offsets to `0` when configured.
    #[must_use]
    pub fn sanitize_fmp4_copy(&self, data: &[u8]) -> (Vec<u8>, SanitizedChunkReport) {
        let mut out = data.to_vec();
        let mut report = SanitizedChunkReport {
            format: SanitizedFormat::Fmp4,
            input_len: data.len(),
            valid_spans: Vec::new(),
            skipped_spans: Vec::new(),
            anomalies: Vec::new(),
            boxes_inspected: 0,
            samples_inspected: 0,
            nal_units_inspected: 0,
            negative_cts_fixed: 0,
            recoverable: false,
        };

        let mut cts_patch_offsets = Vec::new();
        {
            let mut state = Fmp4ScanState {
                report: &mut report,
                cts_patch_offsets: Some(&mut cts_patch_offsets),
            };
            self.scan_fmp4_range(data, 0, data.len(), 0, None, &mut state);
        }

        if self.clamp_negative_cts_to_zero {
            for patch_off in cts_patch_offsets {
                if patch_off + 4 <= out.len() {
                    out[patch_off..patch_off + 4].copy_from_slice(&0i32.to_be_bytes());
                    report.negative_cts_fixed = report.negative_cts_fixed.saturating_add(1);
                }
            }
        }

        // Rebuild contiguous output using only valid top-level spans when skipped spans exist.
        if !report.skipped_spans.is_empty() {
            let mut filtered = Vec::with_capacity(out.len().min(self.max_allocation_guard_bytes));
            for span in &report.valid_spans {
                if span.end <= out.len() && span.start < span.end {
                    filtered.extend_from_slice(&out[span.start..span.end]);
                }
            }
            out = filtered;
        }

        report.recoverable = !report.valid_spans.is_empty();
        (out, report)
    }

    fn scan_fmp4_range(
        &self,
        data: &[u8],
        start: usize,
        end: usize,
        depth: usize,
        current_track_id: Option<u32>,
        state: &mut Fmp4ScanState<'_>,
    ) {
        if depth > self.max_box_depth {
            state.report.anomalies.push(ContainerAnomaly {
                offset: start,
                kind: ContainerAnomalyKind::MaxNestingDepthExceeded { depth },
                severity: ResilienceSeverity::Critical,
                detail: format!("ISO-BMFF box depth {depth} exceeded max {}", self.max_box_depth),
            });
            return;
        }

        let mut cursor = start;
        let mut active_track = current_track_id;

        while cursor < end {
            let slice_end = end.min(data.len());
            if cursor >= slice_end {
                break;
            }
            let header = match self.parse_fmp4_box_header(&data[..slice_end], cursor) {
                Ok(h) => h,
                Err(anom) => {
                    state.report.anomalies.push(anom);
                    state.report.skipped_spans.push(ValidByteSpan {
                        start: cursor,
                        end: slice_end,
                        label: "corrupt_box_tail".to_string(),
                    });
                    break;
                }
            };

            state.report.boxes_inspected = state.report.boxes_inspected.saturating_add(1);
            let box_end = header.payload_offset + header.payload_size;

            if header.is_oversized {
                let kind = if &header.fourcc == b"mdat" {
                    ContainerAnomalyKind::TruncatedMdatPayload {
                        declared: header.declared_size.saturating_sub(header.header_size as u64) as usize,
                        available: header.payload_size,
                    }
                } else {
                    ContainerAnomalyKind::OversizedBox {
                        declared: header.declared_size,
                        available: slice_end - cursor,
                    }
                };
                state.report.anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind,
                    severity: ResilienceSeverity::Degraded,
                    detail: format!(
                        "box '{}' at {cursor} declared {} bytes but only {} bytes remain",
                        header.fourcc_ascii(),
                        header.declared_size,
                        slice_end - cursor
                    ),
                });
                if depth == 0 {
                    state.report.skipped_spans.push(ValidByteSpan {
                        start: cursor,
                        end: slice_end,
                        label: format!("oversized_{}", header.fourcc_ascii()),
                    });
                }
                break;
            }

            if &header.fourcc == b"tfhd" && header.payload_size >= 8 {
                let off = header.payload_offset;
                active_track = Some(u32::from_be_bytes([
                    data[off + 4],
                    data[off + 5],
                    data[off + 6],
                    data[off + 7],
                ]));
            } else if &header.fourcc == b"trun" {
                self.inspect_trun_box(
                    data,
                    header.payload_offset,
                    box_end,
                    active_track.unwrap_or(0),
                    state.report,
                    state.cts_patch_offsets.as_deref_mut(),
                );
            } else if header.is_container_box() {
                self.scan_fmp4_range(
                    data,
                    header.payload_offset,
                    box_end,
                    depth + 1,
                    active_track,
                    state,
                );
            }

            if depth == 0 {
                state.report.valid_spans.push(ValidByteSpan {
                    start: cursor,
                    end: box_end,
                    label: header.fourcc_ascii(),
                });
            }

            cursor = box_end;
        }
    }

    fn inspect_trun_box(
        &self,
        data: &[u8],
        payload_start: usize,
        payload_end: usize,
        track_id: u32,
        report: &mut SanitizedChunkReport,
        mut cts_patch_offsets: Option<&mut Vec<usize>>,
    ) {
        let len = payload_end.saturating_sub(payload_start);
        if len < 8 {
            report.anomalies.push(ContainerAnomaly {
                offset: payload_start,
                kind: ContainerAnomalyKind::TruncatedBoxHeader,
                severity: ResilienceSeverity::Degraded,
                detail: format!("trun payload too short ({len} < 8 bytes)"),
            });
            return;
        }

        let version = data[payload_start];
        let flags = u32::from_be_bytes([
            0,
            data[payload_start + 1],
            data[payload_start + 2],
            data[payload_start + 3],
        ]);
        let sample_count = u32::from_be_bytes([
            data[payload_start + 4],
            data[payload_start + 5],
            data[payload_start + 6],
            data[payload_start + 7],
        ]);

        let mut cursor = payload_start + 8;
        // data_offset_present (0x0001) & first_sample_flags_present (0x0004)
        if (flags & 0x0001) != 0 {
            if cursor + 4 > payload_end {
                report.anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::TruncatedBoxHeader,
                    severity: ResilienceSeverity::Degraded,
                    detail: "trun truncated at data_offset".to_string(),
                });
                return;
            }
            cursor += 4;
        }
        if (flags & 0x0004) != 0 {
            if cursor + 4 > payload_end {
                report.anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::TruncatedBoxHeader,
                    severity: ResilienceSeverity::Degraded,
                    detail: "trun truncated at first_sample_flags".to_string(),
                });
                return;
            }
            cursor += 4;
        }

        let has_dur = (flags & 0x0100) != 0;
        let has_size = (flags & 0x0200) != 0;
        let has_flags = (flags & 0x0400) != 0;
        let has_cts = (flags & 0x0800) != 0;

        let per_sample_bytes = (usize::from(has_dur)
            + usize::from(has_size)
            + usize::from(has_flags)
            + usize::from(has_cts))
            * 4;

        let remaining = payload_end.saturating_sub(cursor);
        let max_possible = remaining
            .checked_div(per_sample_bytes)
            .unwrap_or(sample_count as usize);

        if sample_count > self.max_trun_samples_per_box {
            report.anomalies.push(ContainerAnomaly {
                offset: payload_start + 4,
                kind: ContainerAnomalyKind::OomAllocationGuardTriggered {
                    requested: u64::from(sample_count),
                    cap: self.max_trun_samples_per_box as usize,
                },
                severity: ResilienceSeverity::Critical,
                detail: format!(
                    "trun sample_count {sample_count} exceeds OOM guard {}",
                    self.max_trun_samples_per_box
                ),
            });
            return;
        }

        if per_sample_bytes > 0 && (sample_count as usize) > max_possible {
            report.anomalies.push(ContainerAnomaly {
                offset: payload_start + 4,
                kind: ContainerAnomalyKind::MalformedTrunSampleCount {
                    declared: sample_count,
                    max_possible,
                },
                severity: ResilienceSeverity::Degraded,
                detail: format!(
                    "trun declared {sample_count} samples ({per_sample_bytes}B each) but only {max_possible} fit in {remaining}B"
                ),
            });
        }

        let safe_samples = (sample_count as usize).min(max_possible);
        for sample_idx in 0..safe_samples {
            report.samples_inspected = report.samples_inspected.saturating_add(1);
            if has_dur {
                cursor += 4;
            }
            if has_size {
                cursor += 4;
            }
            if has_flags {
                cursor += 4;
            }
            if has_cts {
                if cursor + 4 > payload_end {
                    break;
                }
                let raw_i32 = i32::from_be_bytes([
                    data[cursor],
                    data[cursor + 1],
                    data[cursor + 2],
                    data[cursor + 3],
                ]);
                if version >= 1 && raw_i32 < 0 {
                    report.anomalies.push(ContainerAnomaly {
                        offset: cursor,
                        kind: ContainerAnomalyKind::NegativeCtsOffset {
                            track_id,
                            sample_index: sample_idx,
                            raw_i32,
                        },
                        severity: ResilienceSeverity::Warning,
                        detail: format!(
                            "negative trun v1 CTS offset {raw_i32} on track {track_id} sample {sample_idx}"
                        ),
                    });
                    if let Some(patches) = cts_patch_offsets.as_deref_mut() {
                        patches.push(cursor);
                    }
                }
                cursor += 4;
            }
        }
    }

    /// Parses an EBML variable-size integer (VINT) from `data`.
    /// Returns `(value, byte_len, is_unknown_all_ones)`.
    #[must_use]
    pub fn parse_ebml_vint(data: &[u8], mask_marker: bool) -> Option<(u64, usize, bool)> {
        let first = *data.first()?;
        if first == 0 {
            return None;
        }
        let leading_zeros = first.leading_zeros() as usize;
        let len = leading_zeros + 1;
        if len > 8 || data.len() < len {
            return None;
        }

        let marker_mask = 1u8 << (7 - leading_zeros);
        let mut val = if mask_marker {
            u64::from(first & !marker_mask)
        } else {
            u64::from(first)
        };
        for &b in &data[1..len] {
            val = (val << 8) | u64::from(b);
        }

        let value_bits = len * 7;
        let all_ones = if value_bits >= 64 {
            u64::MAX
        } else {
            (1u64 << value_bits) - 1
        };
        let is_unknown = mask_marker && val == all_ones;
        Some((val, len, is_unknown))
    }

    /// Parses an EBML element header at `offset` within `data`.
    pub fn parse_ebml_element(
        &self,
        data: &[u8],
        offset: usize,
    ) -> Result<WebmEbmlElement, ContainerAnomaly> {
        let slice = data.get(offset..).unwrap_or(&[]);
        let Some((id, id_len, _)) = Self::parse_ebml_vint(slice, false) else {
            return Err(ContainerAnomaly {
                offset,
                kind: ContainerAnomalyKind::CorruptEbmlVint,
                severity: ResilienceSeverity::Degraded,
                detail: format!("invalid EBML element ID VINT at offset {offset}"),
            });
        };

        let size_slice = slice.get(id_len..).unwrap_or(&[]);
        let Some((raw_size, size_len, is_unknown)) = Self::parse_ebml_vint(size_slice, true) else {
            return Err(ContainerAnomaly {
                offset: offset + id_len,
                kind: ContainerAnomalyKind::CorruptEbmlVint,
                severity: ResilienceSeverity::Degraded,
                detail: format!("invalid EBML element size VINT at offset {}", offset + id_len),
            });
        };

        let payload_offset = offset + id_len + size_len;
        let remaining = data.len().saturating_sub(payload_offset);

        if is_unknown {
            return Ok(WebmEbmlElement {
                id,
                id_len,
                data_size: None,
                size_len,
                offset,
                payload_offset,
                payload_len: remaining,
                is_unknown_size: true,
                is_truncated: false,
            });
        }

        let is_truncated = raw_size > (remaining as u64);
        let payload_len = if is_truncated {
            remaining
        } else {
            raw_size as usize
        };

        Ok(WebmEbmlElement {
            id,
            id_len,
            data_size: Some(raw_size),
            size_len,
            offset,
            payload_offset,
            payload_len,
            is_unknown_size: false,
            is_truncated,
        })
    }

    /// Parses a WebM `SimpleBlock` or `Block` header and checks lacing bounds safely.
    pub fn parse_webm_block_header(
        payload: &[u8],
    ) -> Result<WebmSimpleBlockHeader, ContainerAnomaly> {
        let Some((track_number, track_len, _)) = Self::parse_ebml_vint(payload, true) else {
            return Err(ContainerAnomaly {
                offset: 0,
                kind: ContainerAnomalyKind::TruncatedWebmBlock,
                severity: ResilienceSeverity::Degraded,
                detail: "truncated WebM block track number VINT".to_string(),
            });
        };

        if payload.len() < track_len + 3 {
            return Err(ContainerAnomaly {
                offset: track_len,
                kind: ContainerAnomalyKind::TruncatedWebmBlock,
                severity: ResilienceSeverity::Degraded,
                detail: format!(
                    "truncated WebM block header (len {} < {})",
                    payload.len(),
                    track_len + 3
                ),
            });
        }

        let relative_timecode =
            i16::from_be_bytes([payload[track_len], payload[track_len + 1]]);
        let flags = payload[track_len + 2];
        let keyframe = (flags & 0x80) != 0;
        let invisible = (flags & 0x08) != 0;
        let lacing = (flags >> 1) & 0x03;
        let discardable = (flags & 0x01) != 0;

        let mut header_len = track_len + 3;

        // Validate lacing headers when present (1=Xiph, 2=Fixed, 3=EBML).
        if lacing != 0 {
            if header_len >= payload.len() {
                return Err(ContainerAnomaly {
                    offset: header_len,
                    kind: ContainerAnomalyKind::InvalidWebmLacing { lacing_mode: lacing },
                    severity: ResilienceSeverity::Degraded,
                    detail: "missing WebM lacing frame count byte".to_string(),
                });
            }
            let num_frames = usize::from(payload[header_len]) + 1;
            header_len += 1;

            match lacing {
                1 => {
                    // Xiph lacing: num_frames - 1 coded sizes, each terminated by byte < 255.
                    let mut total_coded = 0usize;
                    for _ in 0..(num_frames - 1) {
                        let mut frame_size = 0usize;
                        loop {
                            if header_len >= payload.len() {
                                return Err(ContainerAnomaly {
                                    offset: header_len,
                                    kind: ContainerAnomalyKind::InvalidWebmLacing {
                                        lacing_mode: lacing,
                                    },
                                    severity: ResilienceSeverity::Degraded,
                                    detail: "truncated Xiph lacing size".to_string(),
                                });
                            }
                            let b = payload[header_len];
                            header_len += 1;
                            frame_size = frame_size.saturating_add(usize::from(b));
                            if b < 255 {
                                break;
                            }
                        }
                        total_coded = total_coded.saturating_add(frame_size);
                    }
                    if header_len + total_coded > payload.len() {
                        return Err(ContainerAnomaly {
                            offset: header_len,
                            kind: ContainerAnomalyKind::InvalidWebmLacing {
                                lacing_mode: lacing,
                            },
                            severity: ResilienceSeverity::Degraded,
                            detail: "Xiph laced frame sizes exceed WebM block payload".to_string(),
                        });
                    }
                }
                2 => {
                    // Fixed-size lacing: remaining bytes must divide evenly by num_frames.
                    let rem = payload.len().saturating_sub(header_len);
                    if rem == 0 || rem % num_frames != 0 {
                        return Err(ContainerAnomaly {
                            offset: header_len,
                            kind: ContainerAnomalyKind::InvalidWebmLacing {
                                lacing_mode: lacing,
                            },
                            severity: ResilienceSeverity::Degraded,
                            detail: format!(
                                "fixed WebM lacing remainder {rem} not divisible by {num_frames} frames"
                            ),
                        });
                    }
                }
                3 => {
                    // EBML lacing: first size unsigned VINT, subsequent sizes signed-delta VINTs.
                    let Some((first_sz, vlen, _)) = Self::parse_ebml_vint(&payload[header_len..], true)
                    else {
                        return Err(ContainerAnomaly {
                            offset: header_len,
                            kind: ContainerAnomalyKind::InvalidWebmLacing {
                                lacing_mode: lacing,
                            },
                            severity: ResilienceSeverity::Degraded,
                            detail: "corrupt EBML lacing initial size VINT".to_string(),
                        });
                    };
                    header_len += vlen;
                    let mut prev_sz = first_sz as i64;
                    let mut total_coded = usize::try_from(first_sz).unwrap_or(usize::MAX);
                    for _ in 1..(num_frames - 1) {
                        let Some((raw_delta, dlen, _)) =
                            Self::parse_ebml_vint(&payload[header_len..], true)
                        else {
                            return Err(ContainerAnomaly {
                                offset: header_len,
                                kind: ContainerAnomalyKind::InvalidWebmLacing {
                                    lacing_mode: lacing,
                                },
                                severity: ResilienceSeverity::Degraded,
                                detail: "corrupt EBML lacing delta VINT".to_string(),
                            });
                        };
                        header_len += dlen;
                        let bias = (1i64 << (dlen * 7 - 1)) - 1;
                        let delta = (raw_delta as i64) - bias;
                        prev_sz += delta;
                        if prev_sz < 0 {
                            return Err(ContainerAnomaly {
                                offset: header_len,
                                kind: ContainerAnomalyKind::InvalidWebmLacing {
                                    lacing_mode: lacing,
                                },
                                severity: ResilienceSeverity::Degraded,
                                detail: "negative EBML laced frame size".to_string(),
                            });
                        }
                        total_coded =
                            total_coded.saturating_add(usize::try_from(prev_sz).unwrap_or(usize::MAX));
                    }
                    if header_len.saturating_add(total_coded) > payload.len() {
                        return Err(ContainerAnomaly {
                            offset: header_len,
                            kind: ContainerAnomalyKind::InvalidWebmLacing {
                                lacing_mode: lacing,
                            },
                            severity: ResilienceSeverity::Degraded,
                            detail: "EBML laced frame sizes exceed WebM block payload".to_string(),
                        });
                    }
                }
                _ => {}
            }
        }

        Ok(WebmSimpleBlockHeader {
            track_number,
            relative_timecode,
            keyframe,
            invisible,
            lacing,
            discardable,
            header_len,
        })
    }

    /// Scans an untrusted WebM / EBML byte chunk without panicking or OOM-allocating.
    #[must_use]
    pub fn scan_webm(&self, data: &[u8]) -> SanitizedChunkReport {
        let mut report = SanitizedChunkReport {
            format: SanitizedFormat::WebM,
            input_len: data.len(),
            valid_spans: Vec::new(),
            skipped_spans: Vec::new(),
            anomalies: Vec::new(),
            boxes_inspected: 0,
            samples_inspected: 0,
            nal_units_inspected: 0,
            negative_cts_fixed: 0,
            recoverable: false,
        };

        self.scan_webm_range(data, 0, data.len(), 0, &mut report);
        report.recoverable = !report.valid_spans.is_empty();
        report
    }

    fn scan_webm_range(
        &self,
        data: &[u8],
        start: usize,
        end: usize,
        depth: usize,
        report: &mut SanitizedChunkReport,
    ) {
        if depth > self.max_box_depth {
            report.anomalies.push(ContainerAnomaly {
                offset: start,
                kind: ContainerAnomalyKind::MaxNestingDepthExceeded { depth },
                severity: ResilienceSeverity::Critical,
                detail: format!("EBML depth {depth} exceeded max {}", self.max_box_depth),
            });
            return;
        }

        let slice_end = end.min(data.len());
        let mut cursor = start;
        while cursor < slice_end {
            let elem = match self.parse_ebml_element(&data[..slice_end], cursor) {
                Ok(e) => e,
                Err(anom) => {
                    report.anomalies.push(anom);
                    if depth == 0 {
                        report.skipped_spans.push(ValidByteSpan {
                            start: cursor,
                            end: slice_end,
                            label: "corrupt_ebml_tail".to_string(),
                        });
                    }
                    break;
                }
            };

            report.boxes_inspected = report.boxes_inspected.saturating_add(1);
            let elem_end = elem.payload_offset + elem.payload_len;

            if elem.is_truncated {
                report.anomalies.push(ContainerAnomaly {
                    offset: cursor,
                    kind: ContainerAnomalyKind::OversizedEbmlElement {
                        id: elem.id,
                        declared: elem.data_size.unwrap_or(0),
                        available: elem.payload_len,
                    },
                    severity: ResilienceSeverity::Degraded,
                    detail: format!(
                        "EBML element 0x{:X} declared {}B but only {}B remain",
                        elem.id,
                        elem.data_size.unwrap_or(0),
                        elem.payload_len
                    ),
                });
                if depth == 0 {
                    report.skipped_spans.push(ValidByteSpan {
                        start: cursor,
                        end: slice_end,
                        label: format!("oversized_ebml_0x{:X}", elem.id),
                    });
                }
                break;
            }

            // Recurse into master container elements (Segment=0x18538067, Cluster=0x1F43B675, BlockGroup=0xA0).
            if matches!(elem.id, 0x1853_8067 | 0x1F43_B675 | 0xA0) {
                self.scan_webm_range(data, elem.payload_offset, elem_end, depth + 1, report);
            } else if matches!(elem.id, 0xA3 | 0xA1) {
                // SimpleBlock (0xA3) or Block (0xA1)
                let block_slice = &data[elem.payload_offset..elem_end];
                match Self::parse_webm_block_header(block_slice) {
                    Ok(_) => {
                        report.samples_inspected = report.samples_inspected.saturating_add(1);
                    }
                    Err(mut anom) => {
                        anom.offset += elem.payload_offset;
                        report.anomalies.push(anom);
                    }
                }
            }

            if depth == 0 {
                report.valid_spans.push(ValidByteSpan {
                    start: cursor,
                    end: elem_end,
                    label: format!("ebml_0x{:X}", elem.id),
                });
            }

            cursor = elem_end;
        }
    }
}

// ============================================================================
// Section 5: Decoder Fallback, JSON Diagnostics & Session Coordinator
// ============================================================================

/// Canonical classification of mobile ExoPlayer / MediaCodec / MSE / CDN playback failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaybackErrorClass {
    HardwareCodecInitFail,
    UnsupportedProfile10Bit,
    DrmLicenseTimeout,
    MseQuotaExceeded,
    HlsPlaylistStale,
    HttpRefererBlocked,
    CorruptContainerChunk,
    NetworkSegmentExhausted,
    AudioSinkError,
    UnknownFatal,
}

impl PlaybackErrorClass {
    /// Returns the canonical diagnostic code matching mobile player telemetry.
    #[must_use]
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::HardwareCodecInitFail => "HARDWARE_CODEC_INIT_FAIL",
            Self::UnsupportedProfile10Bit => "UNSUPPORTED_PROFILE_10BIT",
            Self::DrmLicenseTimeout => "DRM_LICENSE_TIMEOUT",
            Self::MseQuotaExceeded => "MSE_QUOTA_EXCEEDED",
            Self::HlsPlaylistStale => "HLS_PLAYLIST_STALE",
            Self::HttpRefererBlocked => "HTTP_REFERER_BLOCKED",
            Self::CorruptContainerChunk => "CORRUPT_CONTAINER_CHUNK",
            Self::NetworkSegmentExhausted => "NETWORK_SEGMENT_EXHAUSTED",
            Self::AudioSinkError => "AUDIO_SINK_ERROR",
            Self::UnknownFatal => "UNKNOWN_FATAL",
        }
    }

    /// Classifies an error from optional HTTP status code and ExoPlayer/MediaCodec message text.
    #[must_use]
    pub fn classify(http_status: Option<u16>, message: &str) -> Self {
        let lower = message.to_ascii_lowercase();

        if lower.contains("referer") || lower.contains("hotlink") {
            return Self::HttpRefererBlocked;
        }
        if let Some(status) = http_status {
            if status == 403 && (lower.contains("denied") || lower.contains("forbidden")) {
                return Self::HttpRefererBlocked;
            }
            if status == 410 || (status == 404 && lower.contains("playlist")) {
                return Self::HlsPlaylistStale;
            }
        }
        if lower.contains("10-bit")
            || lower.contains("10bit")
            || lower.contains("main10")
            || lower.contains("high10")
            || lower.contains("hdr10")
            || lower.contains("p010")
        {
            return Self::UnsupportedProfile10Bit;
        }
        if lower.contains("mediacodec")
            || lower.contains("codec init")
            || lower.contains("configure failed")
            || lower.contains("omx.")
            || lower.contains("c2.")
            || lower.contains("decoder initialization failed")
        {
            return Self::HardwareCodecInitFail;
        }
        if lower.contains("drm")
            || lower.contains("widevine")
            || lower.contains("license")
            || lower.contains("mediadrm")
        {
            return Self::DrmLicenseTimeout;
        }
        if lower.contains("quotaexceeded")
            || lower.contains("quota exceeded")
            || lower.contains("sourcebuffer full")
        {
            return Self::MseQuotaExceeded;
        }
        if lower.contains("playlist stale")
            || lower.contains("extm3u")
            || lower.contains("behind live window")
            || lower.contains("stuck playlist")
        {
            return Self::HlsPlaylistStale;
        }
        if lower.contains("corrupt")
            || lower.contains("malformed")
            || lower.contains("moof")
            || lower.contains("trun")
            || lower.contains("ebml")
            || lower.contains("nal")
            || lower.contains("invalid container")
        {
            return Self::CorruptContainerChunk;
        }
        if lower.contains("audiosink") || lower.contains("audiotrack") {
            return Self::AudioSinkError;
        }
        if lower.contains("timeout")
            || lower.contains("reset by peer")
            || lower.contains("unreachable")
            || lower.contains("http 5")
        {
            return Self::NetworkSegmentExhausted;
        }

        Self::UnknownFatal
    }
}

/// Active media decoder implementation tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecoderImplementation {
    HardwareMediaCodec,
    SoftwareMediaCodec,
    PlatformAudioOnly,
    WebCodecsFallback,
}

impl DecoderImplementation {
    /// Returns a canonical string label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HardwareMediaCodec => "hardware_mediacodec",
            Self::SoftwareMediaCodec => "software_mediacodec",
            Self::PlatformAudioOnly => "audio_only",
            Self::WebCodecsFallback => "webcodecs_fallback",
        }
    }
}

/// Context passed into `MediaDecoderFallbackPlanner::plan_recovery`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackErrorContext {
    pub url: String,
    pub codec: Option<String>,
    pub http_status: Option<u16>,
    pub playhead_us: i64,
    pub needed_mse_bytes: usize,
    pub is_10bit: bool,
    pub detail: String,
}

/// Deterministic recovery action produced by `MediaDecoderFallbackPlanner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    SwitchToSoftwareDecoder {
        codec: String,
        reason: String,
    },
    DowngradeAbrAndFilter10Bit {
        codec: String,
        reason: String,
    },
    RetryWithoutReferer {
        url: String,
        host: String,
        reason: String,
    },
    EvictMseAndReappend {
        target_free_bytes: usize,
        playhead_us: i64,
    },
    RefreshManifestAndResync {
        reason: String,
    },
    RetryDrmLicense {
        attempt: u32,
        backoff_ms: u64,
    },
    DropCorruptChunkAndSeekNextKeyframe {
        next_keyframe_us: Option<i64>,
        reason: String,
    },
    FailoverMirror {
        reason: String,
    },
    FallbackToAudioOnly {
        reason: String,
    },
    FatalAbort {
        code: &'static str,
        message: String,
    },
}

/// Planner managing deterministic decoder fallback, Referer stripping (matching `VideoPlayerDialog`),
/// 10-bit HDR exclusion, DRM retries, and recovery budgets.
#[derive(Debug, Clone)]
pub struct MediaDecoderFallbackPlanner {
    active_decoder: DecoderImplementation,
    referer_stripped_hosts: HashSet<String>,
    ten_bit_disabled: bool,
    hw_init_failures: u32,
    sw_init_failures: u32,
    drm_retries: u32,
    max_drm_retries: u32,
    corrupt_chunk_drops: u32,
    max_corrupt_chunk_drops: u32,
    mse_quota_recoveries: u32,
    max_mse_quota_recoveries: u32,
    playlist_refresh_recoveries: u32,
    max_playlist_refresh_recoveries: u32,
    total_recoveries_attempted: u64,
}

impl Default for MediaDecoderFallbackPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaDecoderFallbackPlanner {
    /// Creates a fallback planner starting on hardware MediaCodec.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active_decoder: DecoderImplementation::HardwareMediaCodec,
            referer_stripped_hosts: HashSet::new(),
            ten_bit_disabled: false,
            hw_init_failures: 0,
            sw_init_failures: 0,
            drm_retries: 0,
            max_drm_retries: 3,
            corrupt_chunk_drops: 0,
            max_corrupt_chunk_drops: 5,
            mse_quota_recoveries: 0,
            max_mse_quota_recoveries: 4,
            playlist_refresh_recoveries: 0,
            max_playlist_refresh_recoveries: 4,
            total_recoveries_attempted: 0,
        }
    }

    /// Returns the currently selected decoder implementation.
    #[must_use]
    pub const fn active_decoder(&self) -> DecoderImplementation {
        self.active_decoder
    }

    /// Returns true if 10-bit HDR profiles have been disabled for this session.
    #[must_use]
    pub const fn is_10bit_disabled(&self) -> bool {
        self.ten_bit_disabled
    }

    /// Returns true if requests to `url`'s host should omit the `Referer` header.
    #[must_use]
    pub fn should_drop_referer_for_url(&self, url: &str) -> bool {
        extract_host_lower(url).is_some_and(|h| self.referer_stripped_hosts.contains(&h))
    }

    /// Returns total recovery actions planned.
    #[must_use]
    pub const fn total_recoveries_attempted(&self) -> u64 {
        self.total_recoveries_attempted
    }

    /// Resets per-source transient failure counters when loading a new media URL.
    pub fn reset_for_new_source(&mut self) {
        self.active_decoder = DecoderImplementation::HardwareMediaCodec;
        self.hw_init_failures = 0;
        self.sw_init_failures = 0;
        self.drm_retries = 0;
        self.corrupt_chunk_drops = 0;
        self.mse_quota_recoveries = 0;
        self.playlist_refresh_recoveries = 0;
    }

    /// Plans a deterministic recovery action for `err_class` given `ctx` and optional `next_keyframe_us`.
    pub fn plan_recovery(
        &mut self,
        err_class: PlaybackErrorClass,
        ctx: &PlaybackErrorContext,
        next_keyframe_us: Option<i64>,
    ) -> RecoveryAction {
        let codec = ctx
            .codec
            .clone()
            .unwrap_or_else(|| "avc1.4d401f".to_string());

        match err_class {
            PlaybackErrorClass::HardwareCodecInitFail => {
                if self.active_decoder == DecoderImplementation::HardwareMediaCodec {
                    self.hw_init_failures = self.hw_init_failures.saturating_add(1);
                    self.active_decoder = DecoderImplementation::SoftwareMediaCodec;
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::SwitchToSoftwareDecoder {
                        codec,
                        reason: format!(
                            "hardware decoder init failed ({}); falling back to software",
                            ctx.detail
                        ),
                    };
                }
                if self.active_decoder == DecoderImplementation::SoftwareMediaCodec {
                    self.sw_init_failures = self.sw_init_failures.saturating_add(1);
                    if self.sw_init_failures == 1 {
                        self.active_decoder = DecoderImplementation::WebCodecsFallback;
                        self.total_recoveries_attempted =
                            self.total_recoveries_attempted.saturating_add(1);
                        return RecoveryAction::DowngradeAbrAndFilter10Bit {
                            codec,
                            reason: "software codec init failed; downgrading ABR & trying WebCodecs"
                                .to_string(),
                        };
                    }
                    self.active_decoder = DecoderImplementation::PlatformAudioOnly;
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::FallbackToAudioOnly {
                        reason: "all video decoders failed to initialize".to_string(),
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: format!("no decoder fallback remaining: {}", ctx.detail),
                }
            }

            PlaybackErrorClass::UnsupportedProfile10Bit => {
                if !self.ten_bit_disabled {
                    self.ten_bit_disabled = true;
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::DowngradeAbrAndFilter10Bit {
                        codec,
                        reason: "10-bit HDR profile unsupported on device; filtering to 8-bit SDR"
                            .to_string(),
                    };
                }
                if self.active_decoder == DecoderImplementation::HardwareMediaCodec {
                    self.active_decoder = DecoderImplementation::SoftwareMediaCodec;
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::SwitchToSoftwareDecoder {
                        codec,
                        reason: "10-bit fallback to software decoder".to_string(),
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: format!("unsupported 10-bit stream with no SDR fallback: {}", ctx.detail),
                }
            }

            PlaybackErrorClass::HttpRefererBlocked => {
                if let Some(host) = extract_host_lower(&ctx.url)
                    && !self.referer_stripped_hosts.contains(&host)
                {
                    self.referer_stripped_hosts.insert(host.clone());
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::RetryWithoutReferer {
                        url: ctx.url.clone(),
                        host,
                        reason: "CDN rejected browser Referer (403/hotlink); retrying without Referer"
                            .to_string(),
                    };
                }
                self.total_recoveries_attempted =
                    self.total_recoveries_attempted.saturating_add(1);
                RecoveryAction::FailoverMirror {
                    reason: "Referer already stripped for host; failing over mirror".to_string(),
                }
            }

            PlaybackErrorClass::DrmLicenseTimeout => {
                if self.drm_retries < self.max_drm_retries {
                    self.drm_retries = self.drm_retries.saturating_add(1);
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    let backoff_ms = 500u64.saturating_mul(1u64 << (self.drm_retries - 1));
                    return RecoveryAction::RetryDrmLicense {
                        attempt: self.drm_retries,
                        backoff_ms: backoff_ms.min(5_000),
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: format!("DRM license acquisition failed after {} retries", self.drm_retries),
                }
            }

            PlaybackErrorClass::MseQuotaExceeded => {
                if self.mse_quota_recoveries < self.max_mse_quota_recoveries {
                    self.mse_quota_recoveries = self.mse_quota_recoveries.saturating_add(1);
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::EvictMseAndReappend {
                        target_free_bytes: ctx.needed_mse_bytes.max(1024 * 1024),
                        playhead_us: ctx.playhead_us,
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: "MSE quota recovery budget exhausted".to_string(),
                }
            }

            PlaybackErrorClass::HlsPlaylistStale => {
                if self.playlist_refresh_recoveries < self.max_playlist_refresh_recoveries {
                    self.playlist_refresh_recoveries =
                        self.playlist_refresh_recoveries.saturating_add(1);
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::RefreshManifestAndResync {
                        reason: format!("playlist stale ({})", ctx.detail),
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: "HLS/DASH playlist remained stale after refreshes".to_string(),
                }
            }

            PlaybackErrorClass::CorruptContainerChunk => {
                if self.corrupt_chunk_drops < self.max_corrupt_chunk_drops {
                    self.corrupt_chunk_drops = self.corrupt_chunk_drops.saturating_add(1);
                    self.total_recoveries_attempted =
                        self.total_recoveries_attempted.saturating_add(1);
                    return RecoveryAction::DropCorruptChunkAndSeekNextKeyframe {
                        next_keyframe_us,
                        reason: format!("dropped corrupt container chunk: {}", ctx.detail),
                    };
                }
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: format!(
                        "too many consecutive corrupt container chunks ({})",
                        self.corrupt_chunk_drops
                    ),
                }
            }

            PlaybackErrorClass::NetworkSegmentExhausted => {
                self.total_recoveries_attempted =
                    self.total_recoveries_attempted.saturating_add(1);
                if self.active_decoder != DecoderImplementation::PlatformAudioOnly {
                    RecoveryAction::FailoverMirror {
                        reason: format!("network segment exhausted: {}", ctx.detail),
                    }
                } else {
                    RecoveryAction::FatalAbort {
                        code: err_class.as_code(),
                        message: ctx.detail.clone(),
                    }
                }
            }

            PlaybackErrorClass::AudioSinkError => {
                RecoveryAction::FatalAbort {
                    code: err_class.as_code(),
                    message: format!("unrecoverable platform audio sink failure: {}", ctx.detail),
                }
            }

            PlaybackErrorClass::UnknownFatal => RecoveryAction::FatalAbort {
                code: err_class.as_code(),
                message: ctx.detail.clone(),
            },
        }
    }
}

fn extract_host_lower(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    parsed.host().map(str::to_ascii_lowercase)
}

/// Overall health state of a streaming playback session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamingHealthStatus {
    Healthy,
    Recovering,
    Degraded,
    Critical,
    Failed,
}

impl StreamingHealthStatus {
    /// Returns a canonical lowercase status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Recovering => "recovering",
            Self::Degraded => "degraded",
            Self::Critical => "critical",
            Self::Failed => "failed",
        }
    }
}

/// Aggregated diagnostic health snapshot across MSE, CDN mirrors, ABR, container scanner, and decoder.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamingHealthReport {
    pub session_id: String,
    pub timestamp_ms: u64,
    pub status: StreamingHealthStatus,
    pub resilience_score: u8,
    pub active_decoder: DecoderImplementation,
    pub active_abr_rung_id: String,
    pub active_abr_bitrate_bps: u64,
    pub estimated_throughput_bps: Option<f64>,
    pub in_audio_only_emergency: bool,
    pub ten_bit_disabled: bool,
    pub mse_used_bytes: usize,
    pub mse_quota_bytes: usize,
    pub mse_evicted_bytes: u64,
    pub mse_evicted_gops: u64,
    pub mse_quota_rejections: u64,
    pub healthy_mirrors: usize,
    pub total_mirrors: usize,
    pub total_rebuffer_count: u64,
    pub total_rebuffer_ms: u64,
    pub container_anomalies_detected: u64,
    pub negative_cts_fixed: u64,
    pub recoveries_attempted: u64,
    pub fatal_error_code: Option<String>,
    pub recent_events: Vec<DiagnosticEvent>,
}

/// Safe RFC-8259 JSON formatter for `StreamingHealthReport` and diagnostic payloads.
///
/// Guarantees valid UTF-8 JSON with complete control-character escaping (`\u00XX`),
/// backslash/quote escaping, and finite numeric formatting (converting `NaN`/`Inf` to `null`).
pub struct StreamingHealthJson;

impl StreamingHealthJson {
    /// Escapes a string value according to RFC 8259 (without surrounding quotes).
    #[must_use]
    pub fn escape_json_str(input: &str) -> String {
        let mut out = String::with_capacity(input.len() + 8);
        for ch in input.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{0008}' => out.push_str("\\b"),
                '\u{000C}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    use std::fmt::Write;
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out
    }

    /// Formats an optional finite `f64` as JSON number or `null`.
    #[must_use]
    pub fn format_optional_f64(val: Option<f64>) -> String {
        match val {
            Some(v) if v.is_finite() => format!("{v:.2}"),
            _ => "null".to_string(),
        }
    }

    /// Serializes `report` into compact RFC-8259 JSON.
    #[must_use]
    pub fn to_json_string(report: &StreamingHealthReport) -> String {
        Self::serialize_with_indent(report, false)
    }

    /// Serializes `report` into human-readable indented RFC-8259 JSON.
    #[must_use]
    pub fn to_pretty_json_string(report: &StreamingHealthReport) -> String {
        Self::serialize_with_indent(report, true)
    }

    fn serialize_with_indent(report: &StreamingHealthReport, pretty: bool) -> String {
        use std::fmt::Write;
        let mut out = String::with_capacity(1024);
        let nl = if pretty { "\n" } else { "" };
        let sp = if pretty { " " } else { "" };
        let ind = if pretty { "  " } else { "" };

        let _ = write!(out, "{{{nl}");
        let _ = write!(
            out,
            "{ind}\"session_id\":{sp}\"{}\",{nl}",
            Self::escape_json_str(&report.session_id)
        );
        let _ = write!(out, "{ind}\"timestamp_ms\":{sp}{},{nl}", report.timestamp_ms);
        let _ = write!(
            out,
            "{ind}\"status\":{sp}\"{}\",{nl}",
            report.status.as_str()
        );
        let _ = write!(
            out,
            "{ind}\"resilience_score\":{sp}{},{nl}",
            report.resilience_score
        );
        let _ = write!(
            out,
            "{ind}\"active_decoder\":{sp}\"{}\",{nl}",
            report.active_decoder.as_str()
        );
        let _ = write!(
            out,
            "{ind}\"active_abr_rung_id\":{sp}\"{}\",{nl}",
            Self::escape_json_str(&report.active_abr_rung_id)
        );
        let _ = write!(
            out,
            "{ind}\"active_abr_bitrate_bps\":{sp}{},{nl}",
            report.active_abr_bitrate_bps
        );
        let _ = write!(
            out,
            "{ind}\"estimated_throughput_bps\":{sp}{},{nl}",
            Self::format_optional_f64(report.estimated_throughput_bps)
        );
        let _ = write!(
            out,
            "{ind}\"in_audio_only_emergency\":{sp}{},{nl}",
            report.in_audio_only_emergency
        );
        let _ = write!(
            out,
            "{ind}\"ten_bit_disabled\":{sp}{},{nl}",
            report.ten_bit_disabled
        );
        let _ = write!(
            out,
            "{ind}\"mse\":{sp}{{\"used_bytes\":{sp}{},\"quota_bytes\":{sp}{},\"evicted_bytes\":{sp}{},\"evicted_gops\":{sp}{},\"quota_rejections\":{sp}{}}},{nl}",
            report.mse_used_bytes,
            report.mse_quota_bytes,
            report.mse_evicted_bytes,
            report.mse_evicted_gops,
            report.mse_quota_rejections
        );
        let _ = write!(
            out,
            "{ind}\"mirrors\":{sp}{{\"healthy\":{sp}{},\"total\":{sp}{}}},{nl}",
            report.healthy_mirrors, report.total_mirrors
        );
        let _ = write!(
            out,
            "{ind}\"rebuffers\":{sp}{{\"count\":{sp}{},\"total_ms\":{sp}{}}},{nl}",
            report.total_rebuffer_count, report.total_rebuffer_ms
        );
        let _ = write!(
            out,
            "{ind}\"container\":{sp}{{\"anomalies_detected\":{sp}{},\"negative_cts_fixed\":{sp}{}}},{nl}",
            report.container_anomalies_detected, report.negative_cts_fixed
        );
        let _ = write!(
            out,
            "{ind}\"recoveries_attempted\":{sp}{},{nl}",
            report.recoveries_attempted
        );
        match &report.fatal_error_code {
            Some(code) => {
                let _ = write!(
                    out,
                    "{ind}\"fatal_error_code\":{sp}\"{}\",{nl}",
                    Self::escape_json_str(code)
                );
            }
            None => {
                let _ = write!(out, "{ind}\"fatal_error_code\":{sp}null,{nl}");
            }
        }

        let _ = write!(out, "{ind}\"recent_events\":{sp}[");
        for (idx, ev) in report.recent_events.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"ts\":{},\"component\":\"{}\",\"code\":\"{}\",\"severity\":\"{}\",\"message\":\"{}\"}}",
                ev.timestamp_ms,
                Self::escape_json_str(&ev.component),
                Self::escape_json_str(&ev.code),
                ev.severity.as_str(),
                Self::escape_json_str(&ev.message)
            );
        }
        let _ = write!(out, "]{nl}}}");
        out
    }
}

/// Container format tag used by `StreamingSessionCoordinator::ingest_container_chunk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormatKind {
    Fmp4,
    WebM,
    H264AnnexB,
}

/// Result of ingesting and sanitizing an untrusted media chunk in a coordinated session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkIngestResult {
    pub sanitized_bytes: Vec<u8>,
    pub report: SanitizedChunkReport,
    pub eviction_plan: Option<CodedFrameEvictionPlan>,
}

/// Full configuration bundle for `StreamingSessionCoordinator`.
#[derive(Debug, Clone)]
pub struct StreamingSessionConfig {
    pub bounds_validator: MseStreamBoundsValidator,
    pub quota_config: MseQuotaConfig,
    pub fetch_policy: SegmentFetchPolicy,
    pub abr_config: AbrRecoveryConfig,
    pub sanitizer: ContainerSanitizer,
    pub diagnostic_capacity: usize,
}

impl Default for StreamingSessionConfig {
    fn default() -> Self {
        Self {
            bounds_validator: MseStreamBoundsValidator::default(),
            quota_config: MseQuotaConfig::mobile_48mib(),
            fetch_policy: SegmentFetchPolicy::mobile_default(),
            abr_config: AbrRecoveryConfig::default(),
            sanitizer: ContainerSanitizer::default(),
            diagnostic_capacity: 128,
        }
    }
}

/// End-to-end coordinator integrating MSE bounds/quota, CDN retry/failover, ABR hysteresis,
/// corrupt container scanning, GOP seek snapping, decoder fallback, and JSON diagnostics.
#[derive(Debug, Clone)]
pub struct StreamingSessionCoordinator {
    session_id: String,
    bounds_validator: MseStreamBoundsValidator,
    switch_registry: MseSwitchStateRegistry,
    quota_governor: MseSourceQuotaGovernor,
    fetch_policy: SegmentFetchPolicy,
    mirror_pool: MirrorEndpointPool,
    manifest_stall: ManifestStallDetector,
    abr_controller: AbrRecoveryController,
    gop_index: GopSeekIndex,
    sanitizer: ContainerSanitizer,
    fallback_planner: MediaDecoderFallbackPlanner,
    diagnostics: DiagnosticRingBuffer,
    container_anomalies_total: u64,
    negative_cts_fixed_total: u64,
    fatal_error_code: Option<String>,
    last_timestamp_ms: u64,
}

impl StreamingSessionCoordinator {
    /// Builds a coordinated streaming session from mirrors, ABR ladder, and configuration.
    pub fn new(
        session_id: impl Into<String>,
        mirrors: Vec<MirrorEndpoint>,
        rungs: Vec<AbrRungSpec>,
        config: StreamingSessionConfig,
    ) -> ResilienceResult<Self> {
        config.fetch_policy.validate()?;
        let quota_governor = MseSourceQuotaGovernor::new(config.quota_config)?;
        let mirror_pool = MirrorEndpointPool::new(mirrors, 3, 2_000, 30_000)?;
        let abr_controller = AbrRecoveryController::new(rungs, config.abr_config)?;

        Ok(Self {
            session_id: session_id.into(),
            bounds_validator: config.bounds_validator,
            switch_registry: MseSwitchStateRegistry::new(),
            quota_governor,
            fetch_policy: config.fetch_policy,
            mirror_pool,
            manifest_stall: ManifestStallDetector::default(),
            abr_controller,
            gop_index: GopSeekIndex::new(),
            sanitizer: config.sanitizer,
            fallback_planner: MediaDecoderFallbackPlanner::new(),
            diagnostics: DiagnosticRingBuffer::new(config.diagnostic_capacity),
            container_anomalies_total: 0,
            negative_cts_fixed_total: 0,
            fatal_error_code: None,
            last_timestamp_ms: 0,
        })
    }

    /// Creates a mobile-tuned streaming session coordinator with standard 360p/720p ABR rungs
    /// and a 48 MiB MSE SourceBuffer quota governor.
    #[must_use]
    pub fn mobile_default() -> Self {
        let config = StreamingSessionConfig::default();
        let mirror = MirrorEndpoint {
            id: "primary".to_string(),
            base_url: "https://localhost".to_string(),
            priority: 1,
            health_score: 1.0,
            ewma_latency_ms: 50.0,
            ewma_throughput_bps: 5_000_000.0,
            consecutive_failures: 0,
            total_requests: 0,
            total_failures: 0,
            circuit: MirrorCircuitState::Closed,
        };
        let rungs = vec![
            AbrRungSpec::video("360p", 800_000, 640, 360, 30.0, "avc1.42e01e", false),
            AbrRungSpec::video("720p", 2_500_000, 1280, 720, 30.0, "avc1.4d401f", false),
        ];
        Self::new("nirvana-mobile", vec![mirror], rungs, config).unwrap_or_else(|_| Self {
            session_id: "nirvana-mobile".to_string(),
            bounds_validator: MseStreamBoundsValidator::default(),
            switch_registry: MseSwitchStateRegistry::new(),
            quota_governor: MseSourceQuotaGovernor::mobile_default(),
            fetch_policy: SegmentFetchPolicy::mobile_default(),
            mirror_pool: MirrorEndpointPool {
                mirrors: Vec::new(),
                open_threshold: 3,
                base_cooldown_ms: 2_000,
                max_cooldown_ms: 30_000,
            },
            manifest_stall: ManifestStallDetector::default(),
            abr_controller: AbrRecoveryController {
                config: AbrRecoveryConfig::default(),
                rungs: vec![AbrRungSpec::audio_only("audio", 128_000, "mp4a.40.2")],
                active_idx: 0,
                ewma: ThroughputEwmaTracker::default(),
                incidents: RebufferIncidentMonitor::new(30_000),
                blacklisted_ids: HashSet::new(),
                last_switch_ms: 0,
                last_downgrade_or_stall_ms: None,
                audio_only_entered_ms: None,
                total_upgrades: 0,
                total_downgrades: 0,
                audio_only_entries: 0,
            },
            gop_index: GopSeekIndex::new(),
            sanitizer: ContainerSanitizer::default(),
            fallback_planner: MediaDecoderFallbackPlanner::new(),
            diagnostics: DiagnosticRingBuffer::new(128),
            container_anomalies_total: 0,
            negative_cts_fixed_total: 0,
            fatal_error_code: None,
            last_timestamp_ms: 0,
        })
    }

    /// Validates and registers a reader handle for `nativeOpenReader`.
    pub fn open_mse_reader(
        &mut self,
        reader_id: u64,
        raw_source_id: i64,
        raw_track: i32,
        raw_time_secs: f64,
    ) -> ResilienceResult<MseReaderOpenParams> {
        let params = self
            .bounds_validator
            .clamp_open_params(raw_source_id, raw_track, raw_time_secs)?;
        self.switch_registry.register_reader(reader_id);
        Ok(params)
    }

    /// Validates a `nativeRead` buffer span without panicking on negative/overflowing arguments.
    pub fn validate_mse_read(
        &self,
        raw_reader_id: i64,
        buf_capacity: usize,
        offset: i64,
        requested_len: i64,
    ) -> ResilienceResult<MseReadRequest> {
        self.bounds_validator
            .validate_read_request(raw_reader_id, buf_capacity, offset, requested_len)
    }

    /// Records a per-reader init-segment switch timestamp.
    pub fn record_reader_switch(
        &mut self,
        reader_id: u64,
        switch_time_secs: f64,
        old_codec: Option<String>,
        new_codec: Option<String>,
    ) -> ResilienceResult<u64> {
        self.switch_registry
            .record_switch(reader_id, switch_time_secs, old_codec, new_codec)
    }

    /// Consumes a pending switch timestamp for `reader_id`.
    pub fn consume_reader_switch(&mut self, reader_id: u64) -> ResilienceResult<Option<f64>> {
        self.switch_registry.consume_switch_time(reader_id)
    }

    /// Sanitizes an untrusted container chunk, logs anomalies, and returns clean bytes + report.
    pub fn sanitize_container_chunk(
        &mut self,
        format: ContainerFormatKind,
        data: &[u8],
        now_ms: u64,
    ) -> (Vec<u8>, SanitizedChunkReport) {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
        let (clean, report) = match format {
            ContainerFormatKind::Fmp4 => self.sanitizer.sanitize_fmp4_copy(data),
            ContainerFormatKind::WebM => {
                let rep = self.sanitizer.scan_webm(data);
                let mut filtered = Vec::new();
                if rep.skipped_spans.is_empty() {
                    filtered.extend_from_slice(data);
                } else {
                    for span in &rep.valid_spans {
                        if span.end <= data.len() && span.start < span.end {
                            filtered.extend_from_slice(&data[span.start..span.end]);
                        }
                    }
                }
                (filtered, rep)
            }
            ContainerFormatKind::H264AnnexB => self.sanitizer.nal_sanitizer.extract_clean_annex_b(data),
        };

        if !report.anomalies.is_empty() {
            self.container_anomalies_total = self
                .container_anomalies_total
                .saturating_add(report.anomalies.len() as u64);
            self.negative_cts_fixed_total = self
                .negative_cts_fixed_total
                .saturating_add(report.negative_cts_fixed as u64);
            self.diagnostics.push(
                DiagnosticEvent::new(
                    now_ms,
                    "container_sanitizer",
                    "CONTAINER_ANOMALIES",
                    if report.recoverable {
                        ResilienceSeverity::Warning
                    } else {
                        ResilienceSeverity::Critical
                    },
                    format!(
                        "detected {} anomalies in {} chunk ({}B)",
                        report.anomalies.len(),
                        report.format.as_str(),
                        data.len()
                    ),
                )
                .with_attr("negative_cts_fixed", report.negative_cts_fixed.to_string()),
            );
        }

        (clean, report)
    }

    /// Appends a frame into the MSE quota governor and optionally indexes its keyframe for seek snapping.
    pub fn append_coded_frame(
        &mut self,
        frame: CodedFrameRecord,
        playhead_us: i64,
        segment_seq: u64,
        byte_offset: u64,
        now_ms: u64,
    ) -> ResilienceResult<CodedFrameEvictionPlan> {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
        let is_kf = frame.is_keyframe;
        let pts_us = frame.pts_us;
        let dts_us = frame.dts_us;
        let byte_size = frame.byte_size as u32;

        let plan = self.quota_governor.append_frame(frame, playhead_us)?;
        if is_kf {
            self.gop_index.insert(KeyframeIndexEntry {
                pts_us,
                dts_us,
                byte_offset,
                byte_size,
                segment_seq,
            });
        }
        if !plan.evictions.is_empty() {
            if let Some(first_kept) = self.quota_governor.gop_summaries().first() {
                self.gop_index.prune_before(first_kept.start_pts_us);
            }
            self.diagnostics.push(
                DiagnosticEvent::new(
                    now_ms,
                    "mse_quota_governor",
                    "GOP_EVICTION",
                    ResilienceSeverity::Info,
                    format!(
                        "evicted {} GOPs ({} bytes) around playhead {}us",
                        plan.evictions.len(),
                        plan.total_bytes_to_free,
                        playhead_us
                    ),
                ),
            );
        }
        Ok(plan)
    }

    /// Creates a `SegmentRetryStateMachine` initialized on the best currently healthy mirror.
    pub fn start_segment_fetch(
        &mut self,
        segment_seq: u64,
        segment_uri: impl Into<String>,
        now_ms: u64,
        seed: u64,
    ) -> ResilienceResult<(SegmentRetryStateMachine, String)> {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
        let uri = segment_uri.into();
        let mirror = self.mirror_pool.select_best_mirror(now_ms, None)?;
        let full_url = self.mirror_pool.rewrite_segment_url(&mirror.id, &uri)?;
        let sm = SegmentRetryStateMachine::new(
            segment_seq,
            uri,
            mirror.id,
            now_ms,
            seed,
            self.fetch_policy.clone(),
        );
        Ok((sm, full_url))
    }

    /// Records a segment download completion and updates ABR throughput estimation.
    pub fn record_segment_download_success(
        &mut self,
        sm: &mut SegmentRetryStateMachine,
        bytes: usize,
        duration_ms: u64,
        buffer_level_us: i64,
        now_ms: u64,
    ) -> AbrSwitchDecision {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
        sm.on_success(&mut self.mirror_pool, duration_ms, bytes);
        self.abr_controller.record_download_sample(ThroughputSample {
            bytes,
            duration_ms,
            timestamp_ms: now_ms,
            from_cache: false,
        });
        self.abr_controller.evaluate_next_segment(buffer_level_us, now_ms)
    }

    /// Handles a playback error through classification, fallback planning, and ABR synchronization.
    pub fn handle_playback_error(
        &mut self,
        ctx: &PlaybackErrorContext,
        now_ms: u64,
    ) -> RecoveryAction {
        self.last_timestamp_ms = self.last_timestamp_ms.max(now_ms);
        let err_class = PlaybackErrorClass::classify(ctx.http_status, &ctx.detail);
        let next_kf = self
            .gop_index
            .snap_seek(
                ctx.playhead_us.saturating_add(1),
                SeekSnapMode::PreferForwardWithin {
                    max_forward_us: 10_000_000,
                },
            )
            .map(|k| k.pts_us);

        let action = self.fallback_planner.plan_recovery(err_class, ctx, next_kf);

        match &action {
            RecoveryAction::DowngradeAbrAndFilter10Bit { .. } => {
                let _ = self.abr_controller.set_allow_10bit_hdr(false, now_ms);
            }
            RecoveryAction::EvictMseAndReappend {
                target_free_bytes,
                playhead_us,
            } => {
                let plan = self
                    .quota_governor
                    .plan_eviction(*playhead_us, *target_free_bytes);
                let _ = self.quota_governor.apply_eviction_plan(&plan);
            }
            RecoveryAction::FallbackToAudioOnly { .. } => {
                let _ = self.abr_controller.on_rebuffer_stall(
                    1_000,
                    ctx.playhead_us,
                    RebufferCause::DecoderStall,
                    now_ms,
                );
            }
            RecoveryAction::FatalAbort { code, .. } => {
                self.fatal_error_code = Some((*code).to_string());
            }
            _ => {}
        }

        let severity = match action {
            RecoveryAction::FatalAbort { .. } => ResilienceSeverity::Critical,
            RecoveryAction::FallbackToAudioOnly { .. }
            | RecoveryAction::SwitchToSoftwareDecoder { .. } => ResilienceSeverity::Degraded,
            _ => ResilienceSeverity::Warning,
        };

        self.diagnostics.push(DiagnosticEvent::new(
            now_ms,
            "fallback_planner",
            err_class.as_code(),
            severity,
            ctx.detail.clone(),
        ));

        action
    }

    /// Evaluates a live manifest poll for staleness and DVR sliding-window drift.
    pub fn poll_live_edge_drift(
        &mut self,
        snapshot: ManifestPollSnapshot,
        playhead_us: i64,
    ) -> LiveDriftAction {
        self.last_timestamp_ms = self.last_timestamp_ms.max(snapshot.polled_at_ms);
        self.manifest_stall.record_poll(snapshot, playhead_us)
    }

    /// Snaps an arbitrary seek timestamp onto a GOP keyframe boundary safely.
    pub fn snap_seek_target(
        &self,
        raw_target_secs: f64,
        duration_secs: Option<f64>,
        mode: SeekSnapMode,
    ) -> ResilienceResult<i64> {
        let ranges = self.quota_governor.buffered_ranges_us();
        let clamped_us = self
            .bounds_validator
            .validate_seek_target_us(raw_target_secs, duration_secs, &ranges)?;
        Ok(self
            .gop_index
            .snap_seek(clamped_us, mode)
            .map_or(clamped_us, |e| e.pts_us))
    }

    /// Returns mutable access to the underlying `MirrorEndpointPool`.
    #[must_use]
    pub fn mirror_pool_mut(&mut self) -> &mut MirrorEndpointPool {
        &mut self.mirror_pool
    }

    /// Returns mutable access to the underlying `AbrRecoveryController`.
    #[must_use]
    pub fn abr_controller_mut(&mut self) -> &mut AbrRecoveryController {
        &mut self.abr_controller
    }

    /// Returns immutable access to the `MediaDecoderFallbackPlanner`.
    #[must_use]
    pub const fn fallback_planner(&self) -> &MediaDecoderFallbackPlanner {
        &self.fallback_planner
    }

    /// Builds a comprehensive `StreamingHealthReport` snapshot.
    #[must_use]
    pub fn health_report(&self) -> StreamingHealthReport {
        let mse = self.quota_governor.metrics();
        let healthy_mirrors = self
            .mirror_pool
            .available_mirror_count(self.last_timestamp_ms);
        let total_mirrors = self.mirror_pool.mirrors().len();
        let rebuffers = self.abr_controller.incidents();
        let active_rung = self.abr_controller.active_rung();

        let status = if self.fatal_error_code.is_some() {
            StreamingHealthStatus::Failed
        } else if healthy_mirrors == 0 || mse.quota_rejections > 0 {
            StreamingHealthStatus::Critical
        } else if self.abr_controller.is_audio_only_emergency()
            || self.fallback_planner.active_decoder() != DecoderImplementation::HardwareMediaCodec
        {
            StreamingHealthStatus::Degraded
        } else if self.fallback_planner.total_recoveries_attempted() > 0
            || rebuffers.total_incidents() > 0
        {
            StreamingHealthStatus::Recovering
        } else {
            StreamingHealthStatus::Healthy
        };

        let mut score: i32 = 100;
        score -= (rebuffers.total_incidents().min(10) as i32) * 5;
        score -= (self.fallback_planner.total_recoveries_attempted().min(10) as i32) * 4;
        score -= (mse.quota_rejections.min(5) as i32) * 10;
        if self.abr_controller.is_audio_only_emergency() {
            score -= 20;
        }
        if healthy_mirrors < total_mirrors {
            score -= 10;
        }
        if self.fatal_error_code.is_some() {
            score = 0;
        }

        StreamingHealthReport {
            session_id: self.session_id.clone(),
            timestamp_ms: self.last_timestamp_ms,
            status,
            resilience_score: score.clamp(0, 100) as u8,
            active_decoder: self.fallback_planner.active_decoder(),
            active_abr_rung_id: active_rung.id.clone(),
            active_abr_bitrate_bps: active_rung.bitrate_bps,
            estimated_throughput_bps: self.abr_controller.ewma().conservative_bps(),
            in_audio_only_emergency: self.abr_controller.is_audio_only_emergency(),
            ten_bit_disabled: self.fallback_planner.is_10bit_disabled(),
            mse_used_bytes: mse.current_used_bytes,
            mse_quota_bytes: self.quota_governor.config().quota_bytes,
            mse_evicted_bytes: mse.total_evicted_bytes,
            mse_evicted_gops: mse.total_evicted_gops,
            mse_quota_rejections: mse.quota_rejections,
            healthy_mirrors,
            total_mirrors,
            total_rebuffer_count: rebuffers.total_incidents(),
            total_rebuffer_ms: rebuffers.total_stall_ms(),
            container_anomalies_detected: self.container_anomalies_total,
            negative_cts_fixed: self.negative_cts_fixed_total,
            recoveries_attempted: self.fallback_planner.total_recoveries_attempted(),
            fatal_error_code: self.fatal_error_code.clone(),
            recent_events: self.diagnostics.events().iter().cloned().collect(),
        }
    }

    /// Formats the current session health snapshot as safe RFC-8259 JSON.
    #[must_use]
    pub fn health_json(&self) -> String {
        StreamingHealthJson::to_json_string(&self.health_report())
    }
}
