//! Unified Cross-Crate Platform Services Hub (`PlatformServicesHub`).
//!
//! Orchestrates all nine production browser-platform subsystems into a single,
//! thread-safe, profile-scoped runtime for `nirvana_android`:
//!
//! 1. **Privacy Shield + MV3 DNR Pipeline** (`nirvana_adblock::privacy_shield` +
//!    `nirvana_ipc::extensions_mv3`): unified network interception combining MV3
//!    `declarativeNetRequest` (block / redirect / upgrade-scheme / header modification)
//!    with Privacy Shield (`$removeparam`, CNAME uncloaking, `$redirect=` surrogates,
//!    `$csp=` injection, cosmetic filtering, Faraday anti-fingerprinting profiles,
//!    and bounce-tracking defense), plus MV3 content-script injection planning.
//! 2. **Encrypted Vault + Omnibox FTS5 + CRDT Sync Coordinator**
//!    (`nirvana_storage::vault_fts_history`): XChaCha20-Poly1305 encrypted credential
//!    vault with auto-lock and live RFC 6238 TOTP generation, sub-millisecond BM25F +
//!    frecency omnibox autocomplete over bookmarks and history, and HLC-ordered
//!    LWW-Element-Set CRDT cross-device sync with delta export/import and tombstone
//!    compaction.
//! 3. **In-Browser Multi-Page PDF Viewer Session Manager**
//!    (`nirvana_pdf::pdf_reader_renderer`): ISO 32000-1 PDF parsing, bounded LRU
//!    RGBA8 page rasterization cache, zoom/rotation viewport control, full-document
//!    text search with bounding boxes, and outline/link navigation.
//! 4. **WebRTC + WebCodecs Media Call Session Coordinator**
//!    (`nirvana_net::webrtc_transport` + `nirvana_media::av_codecs_pipeline`):
//!    SDP offer/answer negotiation, ICE candidate exchange, STUN binding probes,
//!    RTP -> `AdaptiveJitterBuffer` -> `VideoDecoder` media pipeline, and master-audio
//!    `AvSyncClock` lip-sync telemetry.
//! 5. **Rich-Text Editor + HTML5 Form Validation Coordinator**
//!    (`nirvana_dom::rich_edit_selection` + `nirvana_html::forms_custom_elements`):
//!    `RichEditor` transaction/selection/undo management with `beforeinput` policy
//!    enforcement, HTML5 constraint validation, Declarative Shadow DOM slot
//!    recomputation, and multipart/form-data + urlencoded submission dispatch.
//! 6. **GPU Atlas + VRAM Pressure & Telemetry Health Monitor**
//!    (`nirvana_gpu::texture_atlas_glyphs`): 4-pool `GpuGlyphCache` + RGBA8
//!    `MultiPageAtlasManager` VRAM budgeting, render-graph compilation, automatic
//!    fragmentation compaction, cross-subsystem memory-pressure reclamation, and
//!    deterministic JSON health diagnostics.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use nirvana_adblock::privacy_shield::{
    BouncePurgeSummary, CnameResolutionResult, CnameResolver, FingerprintTier,
    NavigatorSpoofProfile, PageCosmeticBundle, ParsedUrlView, PrivacyShieldCoordinator,
    RawNavigatorSnapshot, ResourceTypeMask, ShieldTelemetry, SubresourceShieldOutcome,
    SurrogateResource,
};
use nirvana_dom::rich_edit_selection::{
    BeforeInputPayload, EditCommand, EditorError, RichEditor, SelectionSnapshot,
};
use nirvana_dom::{DomTree, NodeId};
use nirvana_gpu::texture_atlas_glyphs::{
    AtlasError, AtlasManagerConfig, AtlasPixelFormat, AtlasRegion, AtlasSize, CachedGlyph,
    CompiledRenderGraph, FrameIndex, GlyphAtlasKey, GlyphCacheConfig, GlyphCacheStats,
    GlyphFormat, GlyphRasterInput, GpuAtlasFrameOrchestrator,
};
use nirvana_html::forms_custom_elements::{
    CustomElementRegistry, FormDataSet, FormSubmissionError, FormValidationResult, FormValidator,
    InputConstraintSpec, SlotAssignmentEngine, SubmitterInfo, ValidationReport,
};
use nirvana_ipc::extensions_mv3::{
    ContentScriptInjectionPlan, DnrEvaluationResult, DnrMatchFeedback, DnrRequestContext,
    DnrTerminalDecision, ExtensionId, FrameNavigationContext, Mv3Error, Mv3ExtensionRuntime,
    RequestMethod, ResourceType as Mv3ResourceType, RuntimeTelemetry as Mv3RuntimeTelemetry,
};
use nirvana_media::av_codecs_pipeline::{
    AdaptiveJitterBuffer, AvSyncClock, AvSyncConfig, AvSyncStats, EncodedChunkType,
    EncodedVideoChunk, JitterBufferConfig, JitterStats, MediaCodecError, PlayoutAction,
    RtpPacket as MediaRtpPacket, SyncDecision, VideoDecoder, VideoDecoderConfig,
    VideoDecoderStats, VideoFrame,
};
use nirvana_net::webrtc_transport::{
    DtlsFingerprint, DtlsRole, IceCandidate, IceConfig, IceConnectionState, IceRole,
    NominationMode, RtpPacket as NetRtpPacket, SdpParser, SdpSession, StunMessage, WebRtcError,
    WebRtcTransport,
};
use nirvana_pdf::pdf_reader_renderer::{
    ExtractedTextSpan, PdfDocument, PdfDocumentInfo, PdfLinkInfo, PdfOutlineItem, PdfPageRenderer,
    PdfReadError, PdfRgba, PdfTextExtractor, RenderOptions, RenderedPage, TextSearchMatch,
};
use nirvana_storage::vault_fts_history::{
    BookmarkCrdtSync, BookmarkId, BookmarkNodeKind, BookmarkTree, Csprng, EncryptedVault,
    FtsHistoryIndex, FtsQueryError, FullSyncDelta, HlcTimestamp, IndexStats,
    OmniboxSuggestion, PasswordEntry, SearchHit, SuggestionSource, SyncBookmarkRecord,
    SyncHistoryRecord, SyncReplicaId, SyncSummary, TotpConfig, TotpGenerator, VaultAuditReport,
    VaultBlob, VaultCredential, VaultEntryId, VaultEntryKind, VaultError, VaultKdfMode,
    VaultPolicy, VaultState, VisitType, normalize_url_for_index,
};

// ============================================================================
// Section 1: Core Identifiers, Errors, Configuration & Canonical Helpers
// ============================================================================

/// Strongly-typed identifier for a browser profile instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileId(pub u64);

impl fmt::Display for ProfileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "profile-{}", self.0)
    }
}

/// Strongly-typed identifier for an in-browser PDF viewer session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PdfSessionId(pub u64);

impl fmt::Display for PdfSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pdf-{}", self.0)
    }
}

/// Strongly-typed identifier for an active WebRTC media call session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallSessionId(pub u64);

impl fmt::Display for CallSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "call-{}", self.0)
    }
}

/// Strongly-typed identifier for a rich-text editor & form session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EditorSessionId(pub u64);

impl fmt::Display for EditorSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "editor-{}", self.0)
    }
}

/// Unified error type returned by `PlatformServicesHub` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformHubError {
    /// Invalid configuration or argument supplied by the caller.
    InvalidArgument(String),
    /// Internal `RwLock` was poisoned by a panic on another thread.
    LockPoisoned(&'static str),
    /// Manifest V3 extension runtime error.
    Mv3(String),
    /// Encrypted credential vault error.
    Vault(String),
    /// Vault has not been initialized yet for this profile.
    VaultNotInitialized,
    /// FTS5 omnibox or history query error.
    FtsQuery(String),
    /// PDF parsing, rendering, or session error.
    Pdf(String),
    /// Requested PDF session does not exist.
    PdfSessionNotFound(PdfSessionId),
    /// WebRTC signaling, ICE, STUN, DTLS, or SRTP transport error.
    WebRtc(String),
    /// WebCodecs decoder, jitter buffer, or A/V sync error.
    MediaCodec(String),
    /// Requested WebRTC call session does not exist.
    CallSessionNotFound(CallSessionId),
    /// Rich-text editing command or selection error.
    Editor(String),
    /// HTML5 form validation or submission error.
    FormSubmission(String),
    /// Requested editor session does not exist.
    EditorSessionNotFound(EditorSessionId),
    /// GPU texture atlas or render-graph error.
    GpuAtlas(String),
    /// Resource quota or concurrency limit exceeded.
    QuotaExceeded(String),
}

impl fmt::Display for PlatformHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => write!(f, "invalid argument: {msg}"),
            Self::LockPoisoned(sub) => write!(f, "subsystem lock poisoned: {sub}"),
            Self::Mv3(msg) => write!(f, "MV3 extension error: {msg}"),
            Self::Vault(msg) => write!(f, "vault error: {msg}"),
            Self::VaultNotInitialized => write!(f, "encrypted vault has not been initialized"),
            Self::FtsQuery(msg) => write!(f, "FTS5 query error: {msg}"),
            Self::Pdf(msg) => write!(f, "PDF viewer error: {msg}"),
            Self::PdfSessionNotFound(id) => write!(f, "PDF session not found: {id}"),
            Self::WebRtc(msg) => write!(f, "WebRTC error: {msg}"),
            Self::MediaCodec(msg) => write!(f, "media codec error: {msg}"),
            Self::CallSessionNotFound(id) => write!(f, "WebRTC call session not found: {id}"),
            Self::Editor(msg) => write!(f, "rich editor error: {msg}"),
            Self::FormSubmission(msg) => write!(f, "form submission error: {msg}"),
            Self::EditorSessionNotFound(id) => write!(f, "editor session not found: {id}"),
            Self::GpuAtlas(msg) => write!(f, "GPU atlas error: {msg}"),
            Self::QuotaExceeded(msg) => write!(f, "quota exceeded: {msg}"),
        }
    }
}

impl std::error::Error for PlatformHubError {}

impl From<Mv3Error> for PlatformHubError {
    fn from(err: Mv3Error) -> Self {
        Self::Mv3(err.to_string())
    }
}

impl From<VaultError> for PlatformHubError {
    fn from(err: VaultError) -> Self {
        Self::Vault(err.to_string())
    }
}

impl From<FtsQueryError> for PlatformHubError {
    fn from(err: FtsQueryError) -> Self {
        Self::FtsQuery(err.to_string())
    }
}

impl From<PdfReadError> for PlatformHubError {
    fn from(err: PdfReadError) -> Self {
        Self::Pdf(err.to_string())
    }
}

impl From<WebRtcError> for PlatformHubError {
    fn from(err: WebRtcError) -> Self {
        Self::WebRtc(err.to_string())
    }
}

impl From<MediaCodecError> for PlatformHubError {
    fn from(err: MediaCodecError) -> Self {
        Self::MediaCodec(err.to_string())
    }
}

impl From<EditorError> for PlatformHubError {
    fn from(err: EditorError) -> Self {
        Self::Editor(err.to_string())
    }
}

impl From<FormSubmissionError> for PlatformHubError {
    fn from(err: FormSubmissionError) -> Self {
        Self::FormSubmission(err.to_string())
    }
}

impl From<AtlasError> for PlatformHubError {
    fn from(err: AtlasError) -> Self {
        Self::GpuAtlas(err.to_string())
    }
}

/// Convenience result alias for `PlatformServicesHub` operations.
pub type PlatformHubResult<T> = Result<T, PlatformHubError>;

/// Unified network resource kind bridging Privacy Shield `ResourceTypeMask`
/// and Chrome MV3 `declarativeNetRequest` `ResourceType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    MainFrame,
    SubFrame,
    Stylesheet,
    Script,
    Image,
    Font,
    Object,
    XmlHttpRequest,
    Ping,
    CspReport,
    Media,
    WebSocket,
    Other,
}

impl ResourceKind {
    /// Converts to the Privacy Shield bitmask representation.
    #[must_use]
    pub const fn to_shield_mask(self) -> ResourceTypeMask {
        let bits = match self {
            Self::MainFrame => ResourceTypeMask::DOCUMENT,
            Self::SubFrame => ResourceTypeMask::SUBDOCUMENT,
            Self::Stylesheet => ResourceTypeMask::STYLESHEET,
            Self::Script => ResourceTypeMask::SCRIPT,
            Self::Image => ResourceTypeMask::IMAGE,
            Self::Font => ResourceTypeMask::FONT,
            Self::Object => ResourceTypeMask::OBJECT,
            Self::XmlHttpRequest => ResourceTypeMask::XMLHTTPREQUEST,
            Self::Ping => ResourceTypeMask::PING,
            Self::CspReport => ResourceTypeMask::CSP_REPORT,
            Self::Media => ResourceTypeMask::MEDIA,
            Self::WebSocket => ResourceTypeMask::WEBSOCKET,
            Self::Other => ResourceTypeMask::OTHER,
        };
        ResourceTypeMask(bits)
    }

    /// Converts to the MV3 `declarativeNetRequest` `ResourceType`.
    #[must_use]
    pub const fn to_mv3_type(self) -> Mv3ResourceType {
        match self {
            Self::MainFrame => Mv3ResourceType::MainFrame,
            Self::SubFrame => Mv3ResourceType::SubFrame,
            Self::Stylesheet => Mv3ResourceType::Stylesheet,
            Self::Script => Mv3ResourceType::Script,
            Self::Image => Mv3ResourceType::Image,
            Self::Font => Mv3ResourceType::Font,
            Self::Object => Mv3ResourceType::Object,
            Self::XmlHttpRequest => Mv3ResourceType::XmlHttpRequest,
            Self::Ping => Mv3ResourceType::Ping,
            Self::CspReport => Mv3ResourceType::CspReport,
            Self::Media => Mv3ResourceType::Media,
            Self::WebSocket => Mv3ResourceType::WebSocket,
            Self::Other => Mv3ResourceType::Other,
        }
    }

    /// Returns true if this resource kind represents a top-level or embedded document.
    #[must_use]
    pub const fn is_document(self) -> bool {
        matches!(self, Self::MainFrame | Self::SubFrame)
    }

    /// Canonical lowercase label for telemetry and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MainFrame => "main_frame",
            Self::SubFrame => "sub_frame",
            Self::Stylesheet => "stylesheet",
            Self::Script => "script",
            Self::Image => "image",
            Self::Font => "font",
            Self::Object => "object",
            Self::XmlHttpRequest => "xmlhttprequest",
            Self::Ping => "ping",
            Self::CspReport => "csp_report",
            Self::Media => "media",
            Self::WebSocket => "websocket",
            Self::Other => "other",
        }
    }
}

/// Unified HTTP method bridging into MV3 `declarativeNetRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Delete,
    Head,
    Options,
    Patch,
    Connect,
}

impl HttpMethod {
    /// Converts to the MV3 `RequestMethod` enum.
    #[must_use]
    pub const fn to_mv3_method(self) -> RequestMethod {
        match self {
            Self::Get => RequestMethod::Get,
            Self::Post => RequestMethod::Post,
            Self::Put => RequestMethod::Put,
            Self::Delete => RequestMethod::Delete,
            Self::Head => RequestMethod::Head,
            Self::Options => RequestMethod::Options,
            Self::Patch => RequestMethod::Patch,
            Self::Connect => RequestMethod::Connect,
        }
    }

    /// Uppercase HTTP verb string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
            Self::Patch => "PATCH",
            Self::Connect => "CONNECT",
        }
    }
}

/// Canonical normalized origin representation (`scheme://host[:non_default_port]`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OriginKey {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    canonical: String,
}

impl OriginKey {
    /// Parses a URL or origin string into a canonical `OriginKey`.
    #[must_use]
    pub fn from_url(url: &str) -> Self {
        let parsed = ParsedUrlView::parse(url);
        let scheme = if parsed.scheme.is_empty() {
            "https".to_string()
        } else {
            parsed.scheme.to_ascii_lowercase()
        };
        let host = parsed.host.to_ascii_lowercase();
        let port = parsed.port.filter(|&p| {
            !((scheme == "http" && p == 80) || (scheme == "https" && p == 443))
        });
        let canonical = match port {
            Some(p) if !host.is_empty() => format!("{scheme}://{host}:{p}"),
            _ if !host.is_empty() => format!("{scheme}://{host}"),
            _ => format!("{scheme}://opaque"),
        };
        Self {
            scheme,
            host,
            port,
            canonical,
        }
    }

    /// Returns the canonical origin string (`scheme://host[:port]`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Returns true if the origin uses a secure transport scheme (`https` or `wss`).
    #[must_use]
    pub fn is_secure_scheme(&self) -> bool {
        self.scheme == "https" || self.scheme == "wss"
    }
}

impl fmt::Display for OriginKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

/// Bounded ring buffer for recent audit and telemetry events.
#[derive(Debug, Clone)]
pub struct AuditRingBuffer<T> {
    capacity: usize,
    items: VecDeque<T>,
    total_recorded: u64,
    total_dropped: u64,
}

impl<T> AuditRingBuffer<T> {
    /// Creates a new ring buffer capped at `capacity` entries.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            items: VecDeque::with_capacity(cap.min(1024)),
            total_recorded: 0,
            total_dropped: 0,
        }
    }

    /// Appends an entry, evicting the oldest entry if at capacity.
    pub fn push(&mut self, item: T) {
        if self.items.len() >= self.capacity {
            let _ = self.items.pop_front();
            self.total_dropped = self.total_dropped.saturating_add(1);
        }
        self.items.push_back(item);
        self.total_recorded = self.total_recorded.saturating_add(1);
    }

    /// Trims the ring buffer to retain at most `max_retained` newest entries.
    /// Returns the number of entries evicted.
    pub fn trim_to(&mut self, max_retained: usize) -> usize {
        if self.items.len() <= max_retained {
            return 0;
        }
        let to_drop = self.items.len() - max_retained;
        for _ in 0..to_drop {
            let _ = self.items.pop_front();
        }
        self.total_dropped = self.total_dropped.saturating_add(to_drop as u64);
        to_drop
    }

    /// Clears all buffered items.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Returns the current number of retained items.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Returns true if no items are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Total items ever pushed since creation.
    #[must_use]
    pub const fn total_recorded(&self) -> u64 {
        self.total_recorded
    }

    /// Total items dropped due to ring eviction or pressure trimming.
    #[must_use]
    pub const fn total_dropped(&self) -> u64 {
        self.total_dropped
    }

    /// Iterates over retained items from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter()
    }

    /// Returns the most recently pushed item.
    #[must_use]
    pub fn latest(&self) -> Option<&T> {
        self.items.back()
    }
}

/// Complete profile-level configuration for constructing a `PlatformServicesHub`.
#[derive(Debug, Clone)]
pub struct BrowserProfileConfig {
    /// Profile identifier.
    pub profile_id: ProfileId,
    /// Human-readable profile name (e.g. `"Default"`, `"Work"`, `"Incognito"`).
    pub profile_name: String,
    /// Whether this profile is ephemeral / private browsing (disables history persistence).
    pub incognito: bool,
    /// Stable 64-bit CRDT replica ID for cross-device sync.
    pub sync_replica_id: SyncReplicaId,
    /// Default Faraday anti-fingerprinting tier.
    pub default_fingerprint_tier: FingerprintTier,
    /// Ephemeral 128-bit Faraday session salt.
    pub faraday_session_salt: [u8; 16],
    /// Security policy for the encrypted credential vault.
    pub vault_policy: VaultPolicy,
    /// Maximum number of omnibox suggestions returned per query.
    pub default_omnibox_limit: usize,
    /// Maximum number of recent network interception audit records retained.
    pub network_audit_capacity: usize,
    /// Global byte budget for cached rasterized PDF pages across all open PDF sessions.
    pub pdf_cache_budget_bytes: usize,
    /// Maximum number of simultaneously open PDF viewer sessions.
    pub max_pdf_sessions: usize,
    /// Maximum number of simultaneously active WebRTC call sessions.
    pub max_webrtc_calls: usize,
    /// Default jitter buffer config for WebRTC audio tracks.
    pub webrtc_audio_jitter_config: JitterBufferConfig,
    /// Default jitter buffer config for WebRTC video tracks.
    pub webrtc_video_jitter_config: JitterBufferConfig,
    /// Default A/V lip-sync configuration.
    pub av_sync_config: AvSyncConfig,
    /// Maximum number of simultaneously active rich-text editor sessions.
    pub max_editor_sessions: usize,
    /// GPU glyph cache configuration.
    pub glyph_cache_config: GlyphCacheConfig,
    /// GPU RGBA8 icon/image atlas configuration.
    pub image_atlas_config: AtlasManagerConfig,
    /// Memory pressure policy thresholds.
    pub memory_pressure_policy: MemoryPressurePolicy,
}

impl Default for BrowserProfileConfig {
    fn default() -> Self {
        Self {
            profile_id: ProfileId(1),
            profile_name: "Default".to_string(),
            incognito: false,
            sync_replica_id: SyncReplicaId(1),
            default_fingerprint_tier: FingerprintTier::Standard,
            faraday_session_salt: [
                0x4E, 0x69, 0x72, 0x76, 0x61, 0x6E, 0x61, 0x48, 0x75, 0x62, 0x53, 0x61, 0x6C,
                0x74, 0x30, 0x31,
            ],
            vault_policy: VaultPolicy {
                kdf_mode: VaultKdfMode::Pbkdf2Sha256 { iterations: 2_000 },
                auto_lock_timeout_ms: 15 * 60 * 1000,
                max_failed_unlocks: 5,
                lockout_backoff_ms: 30_000,
            },
            default_omnibox_limit: 12,
            network_audit_capacity: 2048,
            pdf_cache_budget_bytes: 64 * 1024 * 1024,
            max_pdf_sessions: 32,
            max_webrtc_calls: 8,
            webrtc_audio_jitter_config: JitterBufferConfig {
                clock_rate_hz: 48_000,
                min_delay_ms: 20.0,
                max_delay_ms: 300.0,
                max_packets: 256,
                enable_fec_signaling: true,
                max_reorder_wait_packets: 8,
            },
            webrtc_video_jitter_config: JitterBufferConfig {
                clock_rate_hz: 90_000,
                min_delay_ms: 30.0,
                max_delay_ms: 500.0,
                max_packets: 512,
                enable_fec_signaling: true,
                max_reorder_wait_packets: 16,
            },
            av_sync_config: AvSyncConfig::default(),
            max_editor_sessions: 64,
            glyph_cache_config: GlyphCacheConfig::default(),
            image_atlas_config: AtlasManagerConfig::standard_2048(
                AtlasPixelFormat::ColorRgba8,
                32 * 1024 * 1024,
            ),
            memory_pressure_policy: MemoryPressurePolicy::default(),
        }
    }
}

impl BrowserProfileConfig {
    /// Creates a hardened profile configuration with strict anti-fingerprinting
    /// and tighter resource budgets suitable for mobile devices.
    #[must_use]
    pub fn mobile_strict(profile_id: ProfileId, name: impl Into<String>) -> Self {
        Self {
            profile_id,
            profile_name: name.into(),
            default_fingerprint_tier: FingerprintTier::Strict,
            pdf_cache_budget_bytes: 24 * 1024 * 1024,
            max_pdf_sessions: 12,
            max_webrtc_calls: 4,
            image_atlas_config: AtlasManagerConfig::standard_2048(
                AtlasPixelFormat::ColorRgba8,
                16 * 1024 * 1024,
            ),
            ..Self::default()
        }
    }

    /// Creates an incognito profile configuration that disables history persistence.
    #[must_use]
    pub fn incognito(profile_id: ProfileId) -> Self {
        let mut cfg = Self::mobile_strict(profile_id, "Incognito");
        cfg.incognito = true;
        cfg.vault_policy.auto_lock_timeout_ms = 5 * 60 * 1000;
        cfg
    }

    /// Validates configuration invariants before initializing subsystems.
    pub fn validate(&self) -> PlatformHubResult<()> {
        if self.profile_name.trim().is_empty() {
            return Err(PlatformHubError::InvalidArgument(
                "profile_name cannot be empty".to_string(),
            ));
        }
        if self.default_omnibox_limit == 0 {
            return Err(PlatformHubError::InvalidArgument(
                "default_omnibox_limit must be >= 1".to_string(),
            ));
        }
        if self.pdf_cache_budget_bytes < 64 * 1024 {
            return Err(PlatformHubError::InvalidArgument(
                "pdf_cache_budget_bytes must be >= 64 KiB".to_string(),
            ));
        }
        if self.max_pdf_sessions == 0 || self.max_webrtc_calls == 0 || self.max_editor_sessions == 0
        {
            return Err(PlatformHubError::InvalidArgument(
                "session limits must be >= 1".to_string(),
            ));
        }
        Ok(())
    }
}

/// Helper for acquiring read locks with uniform error reporting.
fn read_lock<'a, T>(
    lock: &'a RwLock<T>,
    name: &'static str,
) -> PlatformHubResult<RwLockReadGuard<'a, T>> {
    lock.read().map_err(|_| PlatformHubError::LockPoisoned(name))
}

/// Helper for acquiring write locks with uniform error reporting.
fn write_lock<'a, T>(
    lock: &'a RwLock<T>,
    name: &'static str,
) -> PlatformHubResult<RwLockWriteGuard<'a, T>> {
    lock.write()
        .map_err(|_| PlatformHubError::LockPoisoned(name))
}

/// Masks a secret password for safe UI display without exposing plaintext.
#[must_use]
pub fn mask_secret_preview(secret: &str) -> String {
    let char_count = secret.chars().count();
    if char_count == 0 {
        return String::new();
    }
    let dots = char_count.clamp(4, 16);
    "•".repeat(dots)
}

/// Escapes a string as a JSON string literal (RFC 8259) without external crates.
fn push_json_escaped(out: &mut String, raw: &str) {
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                out.push_str(&format!("\\u{code:04x}"));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Formats an `f64` safely for JSON output (replacing NaN/Inf with `0.0`).
fn format_json_f64(val: f64) -> String {
    if val.is_finite() {
        format!("{val:.4}")
    } else {
        "0.0".to_string()
    }
}

// ============================================================================
// Section 2: Unified Privacy Shield + MV3 DNR + Content-Script Pipeline
// ============================================================================

/// DNS CNAME resolver used by `NetworkInterceptionPipeline` for CNAME uncloaking.
///
/// Supports both exact alias mappings (`metrics.shop.example -> tracker.cdn.net`)
/// and suffix wildcard mappings (`*.track.example -> cloak.analytics.net`), with
/// per-record TTL seconds.
#[derive(Debug, Clone, Default)]
pub struct StaticCnameResolver {
    exact_records: HashMap<String, (String, u64)>,
    suffix_records: Vec<(String, String, u64)>,
}

impl StaticCnameResolver {
    /// Creates an empty CNAME resolver table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an exact alias-to-canonical-target CNAME mapping with TTL in seconds.
    pub fn insert_exact(
        &mut self,
        alias: impl Into<String>,
        canonical_target: impl Into<String>,
        ttl_secs: u64,
    ) {
        let key = alias.into().trim().trim_end_matches('.').to_ascii_lowercase();
        let target = canonical_target
            .into()
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !key.is_empty() && !target.is_empty() {
            self.exact_records.insert(key, (target, ttl_secs.max(1)));
        }
    }

    /// Inserts a suffix rule matching any subdomain ending with `.suffix`.
    pub fn insert_suffix(
        &mut self,
        suffix: impl Into<String>,
        canonical_target: impl Into<String>,
        ttl_secs: u64,
    ) {
        let norm_suffix = suffix
            .into()
            .trim()
            .trim_start_matches("*.")
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let target = canonical_target
            .into()
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !norm_suffix.is_empty() && !target.is_empty() {
            self.suffix_records
                .push((norm_suffix, target, ttl_secs.max(1)));
        }
    }

    /// Removes an exact CNAME mapping if present.
    pub fn remove_exact(&mut self, alias: &str) -> bool {
        let key = alias.trim().trim_end_matches('.').to_ascii_lowercase();
        self.exact_records.remove(&key).is_some()
    }

    /// Returns total exact + suffix CNAME entries registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.exact_records.len() + self.suffix_records.len()
    }

    /// Returns true if no CNAME entries are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.exact_records.is_empty() && self.suffix_records.is_empty()
    }

    /// Clears all CNAME entries.
    pub fn clear(&mut self) {
        self.exact_records.clear();
        self.suffix_records.clear();
    }
}

impl CnameResolver for StaticCnameResolver {
    fn lookup_cname(&self, host: &str) -> Option<(String, u64)> {
        let norm = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if let Some(hit) = self.exact_records.get(&norm) {
            return Some(hit.clone());
        }
        for (suffix, target, ttl) in &self.suffix_records {
            if norm == *suffix
                || (norm.len() > suffix.len()
                    && norm.ends_with(suffix.as_str())
                    && norm.as_bytes()[norm.len() - suffix.len() - 1] == b'.')
            {
                return Some((target.clone(), *ttl));
            }
        }
        None
    }
}

/// Per-domain Privacy Shield override policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainShieldOverride {
    /// Inherit global Privacy Shield behavior.
    Default,
    /// Bypass Privacy Shield network/cosmetic blocking for this first-party host
    /// (MV3 DNR rules still execute per Chrome MV3 semantics).
    ShieldsDown,
    /// Enforce strict anti-fingerprinting and aggressive tracker stripping.
    Strict,
}

/// Input descriptor for subresource or document request interception.
#[derive(Debug, Clone)]
pub struct SubresourceRequest {
    pub request_id: u64,
    pub tab_id: u64,
    pub frame_id: u64,
    pub parent_frame_id: Option<u64>,
    pub ancestor_frame_ids: Vec<u64>,
    pub url: String,
    pub document_url: Option<String>,
    pub first_party_host: String,
    pub resource_kind: ResourceKind,
    pub method: HttpMethod,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub timestamp_ms: u64,
}

impl SubresourceRequest {
    /// Constructs a GET subresource request with automatic first-party host extraction.
    #[must_use]
    pub fn new(
        request_id: u64,
        tab_id: u64,
        frame_id: u64,
        url: impl Into<String>,
        first_party_host: impl Into<String>,
        resource_kind: ResourceKind,
        timestamp_ms: u64,
    ) -> Self {
        Self {
            request_id,
            tab_id,
            frame_id,
            parent_frame_id: None,
            ancestor_frame_ids: Vec::new(),
            url: url.into(),
            document_url: None,
            first_party_host: first_party_host.into(),
            resource_kind,
            method: HttpMethod::Get,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
            timestamp_ms,
        }
    }

    /// Attaches the initiating document URL.
    #[must_use]
    pub fn with_document_url(mut self, doc_url: impl Into<String>) -> Self {
        let s = doc_url.into();
        if self.first_party_host.is_empty() {
            let parsed = ParsedUrlView::parse(&s);
            self.first_party_host = parsed.host;
        }
        self.document_url = Some(s);
        self
    }

    /// Attaches the parent frame and ancestor frame chain.
    #[must_use]
    pub fn with_frame_ancestors(mut self, parent_frame_id: u64, ancestors: Vec<u64>) -> Self {
        self.parent_frame_id = Some(parent_frame_id);
        self.ancestor_frame_ids = ancestors;
        self
    }

    /// Sets the HTTP method.
    #[must_use]
    pub fn with_method(mut self, method: HttpMethod) -> Self {
        self.method = method;
        self
    }

    /// Sets initial request headers.
    #[must_use]
    pub fn with_request_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.request_headers = headers;
        self
    }

    /// Sets initial response headers.
    #[must_use]
    pub fn with_response_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.response_headers = headers;
        self
    }

    /// Builds the corresponding `DnrRequestContext` for MV3 evaluation using `effective_url`.
    fn to_dnr_context(&self, effective_url: &str) -> DnrRequestContext {
        let mut ctx = DnrRequestContext::new(
            self.request_id,
            self.tab_id,
            self.frame_id,
            effective_url,
            self.resource_kind.to_mv3_type(),
        )
        .with_method(self.method.to_mv3_method())
        .with_request_headers(self.request_headers.clone())
        .with_response_headers(self.response_headers.clone());
        ctx.timestamp_ms = self.timestamp_ms;

        if let Some(ref doc) = self.document_url {
            ctx = ctx.with_initiator(doc.clone());
        } else if !self.first_party_host.is_empty() {
            ctx = ctx.with_initiator(format!("https://{}/", self.first_party_host));
        }

        if let Some(parent) = self.parent_frame_id {
            ctx = ctx.with_frame_ancestors(parent, self.ancestor_frame_ids.clone());
        }
        ctx
    }
}

/// Terminal disposition of a unified MV3 DNR + Privacy Shield interception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterceptionAction {
    /// Request is allowed to proceed (possibly with sanitized URL or modified headers).
    Allow,
    /// Request was blocked by an MV3 `declarativeNetRequest` rule.
    BlockByDnr {
        extension_id: ExtensionId,
        rule_id: u32,
    },
    /// Request was redirected by an MV3 `declarativeNetRequest` rule.
    RedirectByDnr {
        extension_id: ExtensionId,
        rule_id: u32,
        target_url: String,
    },
    /// Request scheme was upgraded to HTTPS by an MV3 `declarativeNetRequest` rule.
    UpgradeSchemeByDnr {
        extension_id: ExtensionId,
        rule_id: u32,
        target_url: String,
    },
    /// Request was blocked by Privacy Shield (network filter or CNAME uncloaker).
    BlockByShield {
        matched_rule: Option<String>,
        cname_cloaked: bool,
    },
    /// Request was neutralized and replaced with an inline Privacy Shield `$redirect=` surrogate.
    ServeSurrogate {
        surrogate_name: String,
        mime_type: String,
        matched_rule: Option<String>,
    },
}

impl InterceptionAction {
    /// Returns true if the upstream network fetch should not be dispatched.
    #[must_use]
    pub fn is_blocked(&self) -> bool {
        matches!(
            self,
            Self::BlockByDnr { .. } | Self::BlockByShield { .. } | Self::ServeSurrogate { .. }
        )
    }

    /// Short telemetry label for this action.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::BlockByDnr { .. } => "block_dnr",
            Self::RedirectByDnr { .. } => "redirect_dnr",
            Self::UpgradeSchemeByDnr { .. } => "upgrade_scheme_dnr",
            Self::BlockByShield { .. } => "block_shield",
            Self::ServeSurrogate { .. } => "serve_surrogate",
        }
    }
}

/// Complete result of evaluating a subresource request through both MV3 DNR
/// and Privacy Shield.
#[derive(Debug, Clone)]
pub struct SubresourceInterceptionResult {
    pub request_id: u64,
    pub original_url: String,
    pub final_url: String,
    pub action: InterceptionAction,
    pub stripped_tracking_params: Vec<String>,
    pub modified_request_headers: Vec<(String, String)>,
    pub modified_response_headers: Vec<(String, String)>,
    pub surrogate: Option<SurrogateResource>,
    pub cname_result: Option<CnameResolutionResult>,
    pub dnr_matched_rules: Vec<DnrMatchFeedback>,
    pub shield_matched_rule: Option<String>,
    pub csp_directives: Vec<String>,
    pub shields_bypassed: bool,
    pub evaluation_time_ns: u64,
}

impl SubresourceInterceptionResult {
    /// Returns true if the URL was modified by either DNR redirect/upgrade or `$removeparam`.
    #[must_use]
    pub fn url_was_rewritten(&self) -> bool {
        self.original_url != self.final_url
    }
}

/// Summary of the deterministic Faraday anti-fingerprinting profile derived for an origin.
#[derive(Debug, Clone)]
pub struct FaradayProfileSummary {
    pub origin: String,
    pub effective_tier: FingerprintTier,
    pub navigator_profile: NavigatorSpoofProfile,
    pub webgl_vendor_spoofed: String,
    pub webgl_renderer_spoofed: String,
    pub webgl_max_texture_size: u32,
    pub canvas_noise_active: bool,
    pub webaudio_noise_active: bool,
    pub baseline_fonts_allowed: usize,
}

/// Complete navigation verdict produced for main-frame and subframe navigations.
#[derive(Debug, Clone)]
pub struct NavigationDecision {
    pub tab_id: u64,
    pub frame_id: u64,
    pub is_main_frame: bool,
    pub original_url: String,
    pub final_url: String,
    pub allowed: bool,
    pub action: InterceptionAction,
    pub upgraded_to_https: bool,
    pub stripped_params: Vec<String>,
    pub injected_csp: Vec<String>,
    pub modified_request_headers: Vec<(String, String)>,
    pub modified_response_headers: Vec<(String, String)>,
    pub cosmetic_bundle: PageCosmeticBundle,
    pub content_script_plan: ContentScriptInjectionPlan,
    pub faraday_profile: FaradayProfileSummary,
    pub dnr_matched_rules: Vec<DnrMatchFeedback>,
    pub evaluation_time_ns: u64,
}

/// Compact audit entry stored in `NetworkInterceptionPipeline`'s ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkAuditRecord {
    pub request_id: u64,
    pub tab_id: u64,
    pub frame_id: u64,
    pub timestamp_ms: u64,
    pub resource_kind: ResourceKind,
    pub original_url: String,
    pub final_url: String,
    pub action_label: &'static str,
    pub stripped_param_count: usize,
    pub dnr_match_count: usize,
    pub cname_cloaked: bool,
}

/// Combined telemetry counters for `NetworkInterceptionPipeline`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPipelineStats {
    pub total_requests: u64,
    pub total_navigations: u64,
    pub blocked_by_dnr: u64,
    pub redirected_by_dnr: u64,
    pub upgraded_by_dnr: u64,
    pub blocked_by_shield: u64,
    pub surrogates_served: u64,
    pub total_params_stripped: u64,
    pub shield_telemetry: ShieldTelemetry,
    pub mv3_telemetry: Mv3RuntimeTelemetry,
    pub audit_retained: usize,
    pub audit_dropped: u64,
}

/// Unified network interception coordinator integrating `PrivacyShieldCoordinator`,
/// `Mv3ExtensionRuntime`, DNS CNAME uncloaking, per-domain shield overrides,
/// and bounded audit logging.
#[derive(Debug)]
pub struct NetworkInterceptionPipeline {
    pub shield: PrivacyShieldCoordinator,
    pub mv3: Mv3ExtensionRuntime,
    pub cname_resolver: StaticCnameResolver,
    domain_overrides: HashMap<String, DomainShieldOverride>,
    audit_log: AuditRingBuffer<NetworkAuditRecord>,
    total_requests: u64,
    total_navigations: u64,
    blocked_by_dnr: u64,
    redirected_by_dnr: u64,
    upgraded_by_dnr: u64,
    blocked_by_shield: u64,
    surrogates_served: u64,
    total_params_stripped: u64,
    raw_gpu_vendor: String,
    raw_gpu_renderer: String,
    raw_gpu_max_texture: u32,
}

impl NetworkInterceptionPipeline {
    /// Creates a new `NetworkInterceptionPipeline` configured from `BrowserProfileConfig`.
    #[must_use]
    pub fn new(config: &BrowserProfileConfig) -> Self {
        let mut shield = PrivacyShieldCoordinator::new();
        shield.fingerprint_defense =
            nirvana_adblock::privacy_shield::FingerprintDefense::new(config.faraday_session_salt);
        shield
            .fingerprint_defense
            .set_default_tier(config.default_fingerprint_tier);

        Self {
            shield,
            mv3: Mv3ExtensionRuntime::new(),
            cname_resolver: StaticCnameResolver::new(),
            domain_overrides: HashMap::new(),
            audit_log: AuditRingBuffer::new(config.network_audit_capacity),
            total_requests: 0,
            total_navigations: 0,
            blocked_by_dnr: 0,
            redirected_by_dnr: 0,
            upgraded_by_dnr: 0,
            blocked_by_shield: 0,
            surrogates_served: 0,
            total_params_stripped: 0,
            raw_gpu_vendor: "Qualcomm".to_string(),
            raw_gpu_renderer: "Adreno (TM) 740".to_string(),
            raw_gpu_max_texture: 16384,
        }
    }

    /// Configures host hardware GPU strings used as input to Faraday WebGL spoofing.
    pub fn set_raw_gpu_identity(
        &mut self,
        vendor: impl Into<String>,
        renderer: impl Into<String>,
        max_texture_size: u32,
    ) {
        self.raw_gpu_vendor = vendor.into();
        self.raw_gpu_renderer = renderer.into();
        self.raw_gpu_max_texture = max_texture_size.max(1024);
    }

    /// Configures host hardware navigator snapshot used as input to Faraday spoofing.
    pub fn set_raw_navigator_snapshot(&mut self, snapshot: RawNavigatorSnapshot) {
        self.shield.fingerprint_defense.set_raw_navigator(snapshot);
    }

    /// Loads an EasyList / uBO / AdGuard filter list into Privacy Shield.
    /// Returns `(network_rules_loaded, cosmetic_rules_loaded)`.
    pub fn load_filter_list(&mut self, list_text: &str) -> (usize, usize) {
        self.shield.load_mixed_filter_list(list_text)
    }

    /// Installs an MV3 extension from raw manifest JSON.
    pub fn install_mv3_extension_json(
        &mut self,
        manifest_json: &str,
        now_ms: u64,
    ) -> PlatformHubResult<ExtensionId> {
        Ok(self.mv3.install_from_json(manifest_json, now_ms)?)
    }

    /// Sets a per-domain Privacy Shield override (also synchronizes Faraday tier
    /// for both the bare host and its `https://` / `http://` origins).
    pub fn set_domain_override(&mut self, host: &str, mode: DomainShieldOverride) {
        let norm = host.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        let https_origin = format!("https://{norm}");
        let http_origin = format!("http://{norm}");
        match mode {
            DomainShieldOverride::Default => {
                self.domain_overrides.remove(&norm);
                let default_tier = self.shield.fingerprint_defense.effective_tier("");
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&norm, default_tier);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&https_origin, default_tier);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&http_origin, default_tier);
            }
            DomainShieldOverride::ShieldsDown => {
                self.domain_overrides.insert(norm.clone(), mode);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&norm, FingerprintTier::Off);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&https_origin, FingerprintTier::Off);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&http_origin, FingerprintTier::Off);
            }
            DomainShieldOverride::Strict => {
                self.domain_overrides.insert(norm.clone(), mode);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&norm, FingerprintTier::Strict);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&https_origin, FingerprintTier::Strict);
                self.shield
                    .fingerprint_defense
                    .set_origin_tier(&http_origin, FingerprintTier::Strict);
            }
        }
    }

    /// Returns the effective `DomainShieldOverride` for `host`.
    #[must_use]
    pub fn domain_override(&self, host: &str) -> DomainShieldOverride {
        let norm = host.trim().to_ascii_lowercase();
        self.domain_overrides
            .get(&norm)
            .copied()
            .unwrap_or(DomainShieldOverride::Default)
    }

    /// Evaluates a subresource request through the full pipeline:
    /// 1. Privacy Shield URL parameter stripping + network rules + `$redirect=` surrogates + CNAME uncloaking
    ///    (unless `ShieldsDown` is configured for `first_party_host`).
    /// 2. MV3 `declarativeNetRequest` evaluation (block / redirect / upgradeScheme / modifyHeaders).
    /// 3. Precedence reconciliation: MV3 explicit block/redirect/upgrade takes effect on non-blocked
    ///    requests, while Privacy Shield blocks/surrogates protect against trackers even when no
    ///    extension rule fires; MV3 header modifications always compose onto allowed/rewritten requests.
    pub fn intercept_subresource(
        &mut self,
        req: &SubresourceRequest,
    ) -> PlatformHubResult<SubresourceInterceptionResult> {
        let started = Instant::now();
        self.total_requests = self.total_requests.saturating_add(1);

        let override_mode = self.domain_override(&req.first_party_host);
        let shields_bypassed = override_mode == DomainShieldOverride::ShieldsDown;

        // Stage 1: Privacy Shield evaluation (URL tracker stripping, network rules, surrogates, CNAME, CSP).
        let shield_outcome: Option<SubresourceShieldOutcome> = if shields_bypassed {
            None
        } else {
            let resolver_opt = if self.cname_resolver.is_empty() {
                None
            } else {
                Some(&self.cname_resolver)
            };
            Some(self.shield.evaluate_subresource(
                &req.url,
                &req.first_party_host,
                req.resource_kind.to_shield_mask(),
                resolver_opt,
                req.timestamp_ms,
            ))
        };

        let mut working_url = shield_outcome
            .as_ref()
            .map_or_else(|| req.url.clone(), |o| o.sanitized_url.clone());
        let stripped_params = shield_outcome
            .as_ref()
            .map_or_else(Vec::new, |o| o.stripped_params.clone());
        self.total_params_stripped = self
            .total_params_stripped
            .saturating_add(stripped_params.len() as u64);

        // Stage 2: MV3 declarativeNetRequest evaluation on the sanitized URL.
        let dnr_ctx = req.to_dnr_context(&working_url);
        let dnr_eval: DnrEvaluationResult = self.mv3.evaluate_network_request(&dnr_ctx)?;

        let mut action = InterceptionAction::Allow;
        let mut surrogate: Option<SurrogateResource> = None;

        // Stage 3: Reconcile MV3 DNR terminal decision with Privacy Shield outcome.
        match dnr_eval.decision {
            DnrTerminalDecision::Block {
                extension_id,
                rule_id,
            } => {
                self.blocked_by_dnr = self.blocked_by_dnr.saturating_add(1);
                action = InterceptionAction::BlockByDnr {
                    extension_id,
                    rule_id,
                };
            }
            DnrTerminalDecision::Redirect {
                extension_id,
                rule_id,
                target_url,
            } => {
                self.redirected_by_dnr = self.redirected_by_dnr.saturating_add(1);
                working_url = target_url.clone();
                action = InterceptionAction::RedirectByDnr {
                    extension_id,
                    rule_id,
                    target_url,
                };
            }
            DnrTerminalDecision::UpgradeScheme {
                extension_id,
                rule_id,
                target_url,
            } => {
                self.upgraded_by_dnr = self.upgraded_by_dnr.saturating_add(1);
                working_url = target_url.clone();
                action = InterceptionAction::UpgradeSchemeByDnr {
                    extension_id,
                    rule_id,
                    target_url,
                };
            }
            DnrTerminalDecision::Allow => {}
        }

        // If DNR did not block, apply Privacy Shield block or surrogate neutralization.
        let cname_result = shield_outcome.as_ref().and_then(|o| o.cname_result.clone());
        let shield_matched_rule = shield_outcome.as_ref().and_then(|o| o.matched_rule.clone());
        let csp_directives = shield_outcome
            .as_ref()
            .map_or_else(Vec::new, |o| o.csp_directives.clone());

        if !matches!(action, InterceptionAction::BlockByDnr { .. })
            && let Some(ref outcome) = shield_outcome
            && outcome.blocked
        {
            if let Some(ref sur) = outcome.surrogate {
                self.surrogates_served = self.surrogates_served.saturating_add(1);
                surrogate = Some(sur.clone());
                action = InterceptionAction::ServeSurrogate {
                    surrogate_name: sur.canonical_name.clone(),
                    mime_type: sur.mime_type.clone(),
                    matched_rule: outcome.matched_rule.clone(),
                };
            } else {
                self.blocked_by_shield = self.blocked_by_shield.saturating_add(1);
                let cname_cloaked = outcome
                    .cname_result
                    .as_ref()
                    .is_some_and(|c| c.is_cloaked_third_party);
                action = InterceptionAction::BlockByShield {
                    matched_rule: outcome.matched_rule.clone(),
                    cname_cloaked,
                };
            }
        }

        let elapsed_ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        let cname_cloaked_flag = cname_result
            .as_ref()
            .is_some_and(|c| c.is_cloaked_third_party);

        self.audit_log.push(NetworkAuditRecord {
            request_id: req.request_id,
            tab_id: req.tab_id,
            frame_id: req.frame_id,
            timestamp_ms: req.timestamp_ms,
            resource_kind: req.resource_kind,
            original_url: req.url.clone(),
            final_url: working_url.clone(),
            action_label: action.label(),
            stripped_param_count: stripped_params.len(),
            dnr_match_count: dnr_eval.matched_rules.len(),
            cname_cloaked: cname_cloaked_flag,
        });

        Ok(SubresourceInterceptionResult {
            request_id: req.request_id,
            original_url: req.url.clone(),
            final_url: working_url,
            action,
            stripped_tracking_params: stripped_params,
            modified_request_headers: dnr_eval.modified_request_headers,
            modified_response_headers: dnr_eval.modified_response_headers,
            surrogate,
            cname_result,
            dnr_matched_rules: dnr_eval.matched_rules,
            shield_matched_rule,
            csp_directives,
            shields_bypassed,
            evaluation_time_ns: elapsed_ns,
        })
    }

    /// Evaluates a top-level or subframe navigation, producing a complete `NavigationDecision`
    /// with DNR/Shield verdicts, `$csp=` directives, cosmetic filters, MV3 content-script
    /// injection plan, and origin-scoped Faraday anti-fingerprinting profile.
    pub fn evaluate_navigation(
        &mut self,
        request_id: u64,
        tab_id: u64,
        frame_id: u64,
        parent_frame_id: Option<u64>,
        url: &str,
        now_ms: u64,
    ) -> PlatformHubResult<NavigationDecision> {
        let started = Instant::now();
        self.total_navigations = self.total_navigations.saturating_add(1);

        let is_main_frame = parent_frame_id.is_none();
        let parsed = ParsedUrlView::parse(url);
        let resource_kind = if is_main_frame {
            ResourceKind::MainFrame
        } else {
            ResourceKind::SubFrame
        };

        let mut req = SubresourceRequest::new(
            request_id,
            tab_id,
            frame_id,
            url,
            parsed.host.clone(),
            resource_kind,
            now_ms,
        );
        if let Some(parent) = parent_frame_id {
            req = req.with_frame_ancestors(parent, vec![parent]);
        }

        let intercept = self.intercept_subresource(&req)?;
        let allowed = !intercept.action.is_blocked();
        let upgraded_to_https = matches!(
            intercept.action,
            InterceptionAction::UpgradeSchemeByDnr { .. }
        );

        let effective_url = intercept.final_url.clone();
        let origin_key = OriginKey::from_url(&effective_url);

        let cosmetic_bundle = if allowed && !intercept.shields_bypassed {
            self.shield.cosmetic_bundle_for_page(&effective_url)
        } else {
            PageCosmeticBundle {
                hiding_selectors: Vec::new(),
                injected_styles: Vec::new(),
                procedural_selectors: Vec::new(),
                scriptlets: Vec::new(),
            }
        };

        let frame_ctx = if is_main_frame {
            FrameNavigationContext::main_frame(tab_id, frame_id, effective_url.clone())
        } else {
            FrameNavigationContext::sub_frame(
                tab_id,
                frame_id,
                parent_frame_id.unwrap_or(0),
                effective_url.clone(),
                None,
            )
        };
        let content_script_plan = if allowed {
            self.mv3.on_frame_navigation(&frame_ctx, now_ms)
        } else {
            ContentScriptInjectionPlan {
                tab_id,
                frame_id,
                url: effective_url.clone(),
                document_start: Vec::new(),
                document_end: Vec::new(),
                document_idle: Vec::new(),
            }
        };

        let faraday_profile = self.build_faraday_profile(origin_key.as_str());
        let elapsed_ns = started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;

        Ok(NavigationDecision {
            tab_id,
            frame_id,
            is_main_frame,
            original_url: url.to_string(),
            final_url: effective_url,
            allowed,
            action: intercept.action,
            upgraded_to_https,
            stripped_params: intercept.stripped_tracking_params,
            injected_csp: intercept.csp_directives,
            modified_request_headers: intercept.modified_request_headers,
            modified_response_headers: intercept.modified_response_headers,
            cosmetic_bundle,
            content_script_plan,
            faraday_profile,
            dnr_matched_rules: intercept.dnr_matched_rules,
            evaluation_time_ns: elapsed_ns,
        })
    }

    /// Derives a complete Faraday anti-fingerprinting profile summary for `origin`.
    #[must_use]
    pub fn build_faraday_profile(&self, origin: &str) -> FaradayProfileSummary {
        let tier = self.shield.fingerprint_defense.effective_tier(origin);
        let nav = self.shield.fingerprint_defense.navigator_profile_for(origin);
        let webgl = self.shield.fingerprint_defense.webgl_profile_for(
            origin,
            &self.raw_gpu_vendor,
            &self.raw_gpu_renderer,
            self.raw_gpu_max_texture,
        );
        let font_filter = self.shield.fingerprint_defense.font_filter_for(origin);
        let probe_fonts = [
            "Arial",
            "Helvetica",
            "Times New Roman",
            "Courier New",
            "Georgia",
            "Roboto",
            "CustomInternalCorpFont",
        ];
        let allowed_fonts = font_filter.filter_font_list(&probe_fonts).len();
        let active = tier != FingerprintTier::Off;

        FaradayProfileSummary {
            origin: origin.to_string(),
            effective_tier: tier,
            navigator_profile: nav,
            webgl_vendor_spoofed: webgl.unmasked_vendor,
            webgl_renderer_spoofed: webgl.unmasked_renderer,
            webgl_max_texture_size: webgl.max_texture_size,
            canvas_noise_active: active,
            webaudio_noise_active: active,
            baseline_fonts_allowed: allowed_fonts,
        }
    }

    /// Runs a bounce-tracking purge cycle across Privacy Shield.
    pub fn run_bounce_purge(&mut self, now_ms: u64) -> BouncePurgeSummary {
        self.shield.run_bounce_purge(now_ms)
    }

    /// Cleans up MV3 extension ports and DNR frame allowlists when a tab closes.
    pub fn on_tab_closed(&mut self, tab_id: u64, now_ms: u64) {
        self.mv3.on_tab_closed(tab_id, now_ms);
    }

    /// Trims the network audit ring buffer to at most `max_retained` entries.
    pub fn trim_audit_log(&mut self, max_retained: usize) -> usize {
        self.audit_log.trim_to(max_retained)
    }

    /// Returns a slice-like iterator over recent audit records.
    pub fn recent_audit_records(&self) -> Vec<NetworkAuditRecord> {
        self.audit_log.iter().cloned().collect()
    }

    /// Returns combined pipeline telemetry.
    #[must_use]
    pub fn stats(&self) -> NetworkPipelineStats {
        NetworkPipelineStats {
            total_requests: self.total_requests,
            total_navigations: self.total_navigations,
            blocked_by_dnr: self.blocked_by_dnr,
            redirected_by_dnr: self.redirected_by_dnr,
            upgraded_by_dnr: self.upgraded_by_dnr,
            blocked_by_shield: self.blocked_by_shield,
            surrogates_served: self.surrogates_served,
            total_params_stripped: self.total_params_stripped,
            shield_telemetry: self.shield.telemetry.clone(),
            mv3_telemetry: self.mv3.telemetry(),
            audit_retained: self.audit_log.len(),
            audit_dropped: self.audit_log.total_dropped(),
        }
    }
}

// ============================================================================
// Section 3: Encrypted Vault + Autofill + TOTP + Omnibox FTS5 + CRDT Sync
// ============================================================================

/// Origin-aware autofill candidate returned for a login page, optionally including
/// a freshly computed RFC 6238 TOTP code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutofillCandidate {
    pub entry_id: VaultEntryId,
    pub title: String,
    pub origin: String,
    pub username: String,
    pub password_masked: String,
    pub match_quality_label: String,
    pub has_totp: bool,
    pub totp_code: Option<String>,
    pub totp_seconds_remaining: Option<u64>,
    pub favorite: bool,
    pub last_used_at_ms: Option<u64>,
    pub use_count: u64,
}

/// Enriched omnibox suggestion combining FTS5 BM25F + Mozilla/Chromium frecency
/// with live bookmark and vault-credential indicators.
#[derive(Debug, Clone, PartialEq)]
pub struct OmniboxRankedEntry {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub source_label: &'static str,
    pub combined_score: f64,
    pub bm25_score: f64,
    pub frecency_score: f64,
    pub is_bookmarked: bool,
    pub has_saved_credentials: bool,
    pub inline_autocomplete: Option<String>,
}

/// Complete omnibox query response with timing and corpus metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct OmniboxResult {
    pub query: String,
    pub suggestions: Vec<OmniboxRankedEntry>,
    pub total_history_docs: usize,
    pub total_bookmark_docs: usize,
    pub vocabulary_terms: usize,
    pub elapsed_us: u64,
    pub inline_completion: Option<String>,
}

/// Summary report of a CRDT delta sync push/pull cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPushPullReport {
    pub replica_id: SyncReplicaId,
    pub exported_bookmarks: usize,
    pub exported_history: usize,
    pub exported_vault_entries: usize,
    pub applied_bookmarks: usize,
    pub applied_history: usize,
    pub applied_vault_entries: usize,
    pub compacted_tombstones: usize,
    pub watermark: HlcTimestamp,
}

/// Unified storage coordinator wiring `EncryptedVault`, `FtsHistoryIndex`,
/// `BookmarkCrdtSync`, and `TotpGenerator`.
#[derive(Debug)]
pub struct VaultSyncOmniboxCoordinator {
    incognito: bool,
    vault_policy: VaultPolicy,
    default_omnibox_limit: usize,
    vault: Option<EncryptedVault>,
    fts: FtsHistoryIndex,
    crdt: BookmarkCrdtSync,
    /// Lightweight host index of saved password origins so omnibox badges work
    /// even when the vault is locked (stores normalized hosts only, zero secrets).
    saved_credential_hosts: HashSet<String>,
    /// Tracks normalized bookmark URLs for fast omnibox badge decoration.
    bookmarked_urls: HashSet<String>,
    total_omnibox_queries: u64,
    total_autofill_lookups: u64,
    total_sync_merges: u64,
}

impl VaultSyncOmniboxCoordinator {
    /// Creates a new `VaultSyncOmniboxCoordinator` from profile configuration.
    #[must_use]
    pub fn new(config: &BrowserProfileConfig) -> Self {
        Self {
            incognito: config.incognito,
            vault_policy: config.vault_policy,
            default_omnibox_limit: config.default_omnibox_limit,
            vault: None,
            fts: FtsHistoryIndex::new(),
            crdt: BookmarkCrdtSync::new(config.sync_replica_id),
            saved_credential_hosts: HashSet::new(),
            bookmarked_urls: HashSet::new(),
            total_omnibox_queries: 0,
            total_autofill_lookups: 0,
            total_sync_merges: 0,
        }
    }

    /// Initializes a fresh encrypted vault protected by `master_password`.
    pub fn initialize_vault(
        &mut self,
        master_password: &str,
        now_ms: u64,
        deterministic_seed: Option<[u8; 32]>,
    ) -> PlatformHubResult<()> {
        let vault = match deterministic_seed {
            Some(seed) => EncryptedVault::create_with_rng(
                master_password,
                self.vault_policy,
                now_ms,
                Csprng::from_seed(seed),
            )?,
            None => EncryptedVault::create(master_password, self.vault_policy, now_ms)?,
        };
        self.vault = Some(vault);
        self.saved_credential_hosts.clear();
        Ok(())
    }

    /// Imports an encrypted `VaultBlob`, unlocks it, and rebuilds the host badge index.
    pub fn import_vault_blob(
        &mut self,
        blob: &VaultBlob,
        master_password: &str,
        now_ms: u64,
    ) -> PlatformHubResult<usize> {
        let mut vault =
            EncryptedVault::import_blob(blob, master_password, self.vault_policy, now_ms)?;
        let creds = vault.list_credentials(now_ms)?;
        self.saved_credential_hosts.clear();
        for cred in &creds {
            if let VaultEntryKind::Password(ref p) = cred.kind {
                let host = OriginKey::from_url(&p.origin).host;
                if !host.is_empty() {
                    self.saved_credential_hosts.insert(host);
                }
            }
        }
        let count = creds.len();
        self.vault = Some(vault);
        Ok(count)
    }

    /// Exports the current vault as an encrypted `VaultBlob` for backup or migration.
    pub fn export_vault_blob(&mut self, now_ms: u64) -> PlatformHubResult<VaultBlob> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        Ok(vault.export_blob(now_ms)?)
    }

    /// Returns the current vault lock state (`None` if uninitialized).
    #[must_use]
    pub fn vault_state(&self) -> Option<VaultState> {
        self.vault.as_ref().map(EncryptedVault::state)
    }

    /// Returns the number of encrypted vault entries (0 if uninitialized).
    #[must_use]
    pub fn vault_entry_count(&self) -> usize {
        self.vault.as_ref().map_or(0, EncryptedVault::entry_count)
    }

    /// Immediately locks the vault and zeroizes in-memory keys.
    pub fn lock_vault(&mut self) -> PlatformHubResult<()> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        vault.lock();
        Ok(())
    }

    /// Unlocks the vault using `master_password`.
    pub fn unlock_vault(&mut self, master_password: &str, now_ms: u64) -> PlatformHubResult<()> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        vault.unlock(master_password, now_ms)?;
        Ok(())
    }

    /// Checks whether the vault auto-lock inactivity timeout has elapsed.
    /// Returns `true` if the vault is currently locked (or uninitialized).
    pub fn check_vault_auto_lock(&mut self, now_ms: u64) -> bool {
        match self.vault.as_mut() {
            Some(v) => v.check_auto_lock(now_ms),
            None => true,
        }
    }

    /// Adds a password credential to the encrypted vault, updates the host badge index,
    /// and emits the encrypted envelope into `BookmarkCrdtSync` for cross-device sync.
    pub fn add_password_credential(
        &mut self,
        title: impl Into<String>,
        entry: PasswordEntry,
        tags: Vec<String>,
        now_ms: u64,
    ) -> PlatformHubResult<VaultEntryId> {
        let host = OriginKey::from_url(&entry.origin).host;
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        let id = vault.add_credential(title, VaultEntryKind::Password(entry), tags, now_ms)?;
        if !host.is_empty() {
            self.saved_credential_hosts.insert(host);
        }
        if let Some(env) = vault.encrypted_entry(id).cloned() {
            let _ = self.crdt.put_vault_entry(env, now_ms);
        }
        Ok(id)
    }

    /// Adds any `VaultEntryKind` credential and replicates its encrypted envelope to CRDT sync.
    pub fn add_credential(
        &mut self,
        title: impl Into<String>,
        kind: VaultEntryKind,
        tags: Vec<String>,
        now_ms: u64,
    ) -> PlatformHubResult<VaultEntryId> {
        let host_opt = match &kind {
            VaultEntryKind::Password(p) => Some(OriginKey::from_url(&p.origin).host),
            _ => None,
        };
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        let id = vault.add_credential(title, kind, tags, now_ms)?;
        if let Some(host) = host_opt
            && !host.is_empty()
        {
            self.saved_credential_hosts.insert(host);
        }
        if let Some(env) = vault.encrypted_entry(id).cloned() {
            let _ = self.crdt.put_vault_entry(env, now_ms);
        }
        Ok(id)
    }

    /// Retrieves and decrypts a credential by ID.
    pub fn get_credential(
        &mut self,
        id: VaultEntryId,
        now_ms: u64,
    ) -> PlatformHubResult<VaultCredential> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        Ok(vault.get_credential(id, now_ms)?)
    }

    /// Deletes a credential from the vault and tombstones it in CRDT sync.
    pub fn delete_credential(&mut self, id: VaultEntryId, now_ms: u64) -> PlatformHubResult<()> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        vault.delete_credential(id, now_ms)?;
        let _ = self.crdt.remove_vault_entry(id, now_ms);
        Ok(())
    }

    /// Performs origin-aware autofill credential matching for `page_url` and computes
    /// live RFC 6238 TOTP codes at `unix_secs` for any matching credential with a TOTP URI.
    pub fn autofill_for_origin(
        &mut self,
        page_url: &str,
        unix_secs: u64,
        now_ms: u64,
    ) -> PlatformHubResult<Vec<AutofillCandidate>> {
        self.total_autofill_lookups = self.total_autofill_lookups.saturating_add(1);
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        let matches = vault.match_for_origin(page_url, now_ms)?;
        let mut out = Vec::with_capacity(matches.len());

        for (quality, cred) in matches {
            if let VaultEntryKind::Password(ref p) = cred.kind {
                let (totp_code, totp_rem) = if let Some(ref uri) = p.totp_uri {
                    match TotpConfig::from_otpauth_uri(uri) {
                        Ok(cfg) => match TotpGenerator::generate_at(&cfg, unix_secs) {
                            Ok(code) => {
                                let rem = TotpGenerator::seconds_remaining(&cfg, unix_secs);
                                (Some(code), Some(rem))
                            }
                            Err(_) => (None, None),
                        },
                        Err(_) => (None, None),
                    }
                } else {
                    (None, None)
                };

                out.push(AutofillCandidate {
                    entry_id: cred.id,
                    title: cred.title,
                    origin: p.origin.clone(),
                    username: p.username.clone(),
                    password_masked: mask_secret_preview(&p.password),
                    match_quality_label: format!("{quality:?}"),
                    has_totp: p.totp_uri.is_some(),
                    totp_code,
                    totp_seconds_remaining: totp_rem,
                    favorite: cred.favorite,
                    last_used_at_ms: cred.last_used_at_ms,
                    use_count: cred.use_count,
                });
            }
        }
        Ok(out)
    }

    /// Generates a fresh TOTP code for a specific vault entry ID.
    pub fn generate_totp_for_entry(
        &mut self,
        id: VaultEntryId,
        unix_secs: u64,
        now_ms: u64,
    ) -> PlatformHubResult<(String, u64)> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        Ok(vault.generate_totp_for_entry(id, unix_secs, now_ms)?)
    }

    /// Runs a comprehensive security audit (weak/reused passwords, expired cards, missing 2FA).
    pub fn audit_vault(
        &mut self,
        current_year: u16,
        current_month: u8,
        now_ms: u64,
    ) -> PlatformHubResult<VaultAuditReport> {
        let vault = self
            .vault
            .as_mut()
            .ok_or(PlatformHubError::VaultNotInitialized)?;
        Ok(vault.audit_vault(current_year, current_month, now_ms)?)
    }

    /// Records a page visit into `FtsHistoryIndex` and replicates it to `BookmarkCrdtSync`
    /// (unless this profile is incognito, in which case `None` is returned).
    pub fn record_visit(
        &mut self,
        url: &str,
        title: &str,
        description: &str,
        visit_type: VisitType,
        now_ms: u64,
    ) -> Option<u64> {
        if self.incognito || url.trim().is_empty() {
            return None;
        }
        let history_id = self
            .fts
            .record_visit(url, title, description, visit_type, now_ms);
        if let Some(entry) = self.fts.get_history(history_id) {
            let sync_rec = SyncHistoryRecord {
                normalized_url: entry.normalized_url.clone(),
                url: entry.url.clone(),
                title: entry.title.clone(),
                visit_count: entry.visit_count,
                last_visit_ms: entry.last_visit_ms,
                last_visit_type: visit_type,
            };
            let _ = self.crdt.put_history(sync_rec, now_ms);
        }
        Some(history_id)
    }

    /// Adds a bookmark to `FtsHistoryIndex` and replicates it to `BookmarkCrdtSync`.
    pub fn add_bookmark(
        &mut self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        url: impl Into<String>,
        tags: Vec<String>,
        now_ms: u64,
    ) -> Option<BookmarkId> {
        let title_str = title.into();
        let url_str = url.into();
        let bm_id = self
            .fts
            .add_bookmark(parent_id, title_str.clone(), url_str.clone(), tags.clone(), now_ms)?;
        let norm_url = normalize_url_for_index(&url_str);
        self.bookmarked_urls.insert(norm_url);

        let position = self
            .fts
            .bookmarks()
            .get(bm_id)
            .map_or(0, |n| n.position);
        let _ = self.crdt.put_bookmark(
            SyncBookmarkRecord {
                id: bm_id,
                parent_id,
                kind: BookmarkNodeKind::Bookmark,
                title: title_str,
                url: Some(url_str),
                tags,
                position,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
            },
            now_ms,
        );
        Some(bm_id)
    }

    /// Deletes a bookmark from `FtsHistoryIndex` and tombstones it in `BookmarkCrdtSync`.
    pub fn delete_bookmark(&mut self, id: BookmarkId, now_ms: u64) -> usize {
        if let Some(node) = self.fts.bookmarks().get(id)
            && let Some(ref url) = node.url
        {
            self.bookmarked_urls.remove(&normalize_url_for_index(url));
        }
        let removed = self.fts.delete_bookmark(id);
        if removed > 0 {
            let _ = self.crdt.remove_bookmark(id, now_ms);
        }
        removed
    }

    /// Deletes all history entries for a domain from FTS5.
    pub fn delete_history_for_domain(&mut self, domain: &str) -> usize {
        self.fts.delete_history_for_domain(domain)
    }

    /// Executes a sub-millisecond omnibox autocomplete query combining FTS5 BM25F +
    /// frecency with live bookmark and saved-credential badge enrichment.
    pub fn query_omnibox(
        &mut self,
        input: &str,
        limit: Option<usize>,
        now_ms: u64,
    ) -> OmniboxResult {
        let started = Instant::now();
        self.total_omnibox_queries = self.total_omnibox_queries.saturating_add(1);

        let effective_limit = limit.unwrap_or(self.default_omnibox_limit).max(1);
        let raw: Vec<OmniboxSuggestion> =
            self.fts.omnibox_autocomplete(input, effective_limit, now_ms);
        let stats = self.fts.stats();

        let mut inline_completion = None;
        let mut suggestions = Vec::with_capacity(raw.len());
        for s in raw {
            if inline_completion.is_none() && s.inline_autocomplete.is_some() {
                inline_completion = s.inline_autocomplete.clone();
            }
            let norm_url = normalize_url_for_index(&s.url);
            let host = OriginKey::from_url(&s.url).host;
            let is_bookmarked = matches!(
                s.source,
                SuggestionSource::Bookmark | SuggestionSource::HistoryAndBookmark
            ) || self.bookmarked_urls.contains(&norm_url);
            let has_saved_credentials =
                !host.is_empty() && self.saved_credential_hosts.contains(&host);
            let source_label = match s.source {
                SuggestionSource::Bookmark => "bookmark",
                SuggestionSource::History => "history",
                SuggestionSource::HistoryAndBookmark => "history+bookmark",
            };

            suggestions.push(OmniboxRankedEntry {
                url: s.url,
                title: s.title,
                snippet: s.snippet,
                source_label,
                combined_score: s.combined_score,
                bm25_score: s.bm25_score,
                frecency_score: s.frecency_score,
                is_bookmarked,
                has_saved_credentials,
                inline_autocomplete: s.inline_autocomplete,
            });
        }

        let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        OmniboxResult {
            query: input.to_string(),
            suggestions,
            total_history_docs: stats.history_entries,
            total_bookmark_docs: stats.bookmark_entries,
            vocabulary_terms: stats.vocabulary_terms,
            elapsed_us,
            inline_completion,
        }
    }

    /// Executes an explicit FTS5 boolean/phrase/prefix search query.
    pub fn search_fts(
        &self,
        query: &str,
        limit: usize,
        now_ms: u64,
    ) -> PlatformHubResult<Vec<SearchHit>> {
        Ok(self.fts.search(query, limit, now_ms)?)
    }

    /// Exports an incremental CRDT `FullSyncDelta` containing all mutations since `since_wall_ms`.
    #[must_use]
    pub fn export_sync_delta(&self, since_wall_ms: u64) -> FullSyncDelta {
        self.crdt.export_delta_since(since_wall_ms)
    }

    /// Applies an incoming `FullSyncDelta` from a peer device, updating CRDT state,
    /// materializing synced bookmarks/history into `FtsHistoryIndex`, and upserting
    /// synced encrypted vault envelopes into `EncryptedVault`.
    pub fn apply_sync_delta(
        &mut self,
        delta: &FullSyncDelta,
        now_ms: u64,
    ) -> SyncPushPullReport {
        self.total_sync_merges = self.total_sync_merges.saturating_add(1);
        let applied_bookmarks = delta.bookmarks.adds.len() + delta.bookmarks.removes.len();
        let applied_history = delta.history.adds.len() + delta.history.removes.len();
        let applied_vault_entries =
            delta.vault_entries.adds.len() + delta.vault_entries.removes.len();

        self.crdt.apply_delta(delta, now_ms);

        // Reflect synced history records into FTS5 index (unless incognito).
        if !self.incognito {
            for (_key, rec, _ts) in &delta.history.adds {
                let _ = self.fts.record_visit(
                    &rec.url,
                    &rec.title,
                    "",
                    rec.last_visit_type,
                    rec.last_visit_ms,
                );
            }
        }

        // Reflect synced bookmarks into FTS5 index.
        for (_id, rec, _ts) in &delta.bookmarks.adds {
            if rec.kind == BookmarkNodeKind::Bookmark
                && let Some(ref url) = rec.url
            {
                let norm = normalize_url_for_index(url);
                if self.bookmarked_urls.insert(norm) {
                    let _ = self.fts.add_bookmark(
                        BookmarkTree::OTHER_BOOKMARKS_ID,
                        rec.title.clone(),
                        url.clone(),
                        rec.tags.clone(),
                        rec.updated_at_ms,
                    );
                }
            }
        }

        // Upsert encrypted vault envelopes directly into the vault (works even when locked!).
        if let Some(ref mut vault) = self.vault {
            for (_id, env, _ts) in &delta.vault_entries.adds {
                vault.upsert_encrypted_entry(env.clone());
            }
        }

        let compacted = self.compact_safe_tombstones();
        SyncPushPullReport {
            replica_id: self.crdt.replica_id(),
            exported_bookmarks: 0,
            exported_history: 0,
            exported_vault_entries: 0,
            applied_bookmarks,
            applied_history,
            applied_vault_entries,
            compacted_tombstones: compacted,
            watermark: self.crdt.watermark(),
        }
    }

    /// Compacts causally stable CRDT tombstones when peer watermarks permit.
    pub fn compact_safe_tombstones(&mut self) -> usize {
        match self.crdt.safe_compaction_watermark() {
            Some(safe_ts) => self.crdt.compact_tombstones(safe_ts),
            None => 0,
        }
    }

    /// Materializes the cycle-free `BookmarkTree` from the CRDT state.
    #[must_use]
    pub fn materialize_synced_bookmarks(&self) -> BookmarkTree {
        self.crdt.materialize_bookmark_tree()
    }

    /// Returns FTS5 index statistics.
    #[must_use]
    pub fn fts_stats(&self) -> IndexStats {
        self.fts.stats()
    }

    /// Returns CRDT sync summary statistics.
    #[must_use]
    pub fn sync_summary(&self) -> SyncSummary {
        self.crdt.summary()
    }

    /// Returns total omnibox queries served.
    #[must_use]
    pub const fn total_omnibox_queries(&self) -> u64 {
        self.total_omnibox_queries
    }

    /// Returns total autofill lookups served.
    #[must_use]
    pub const fn total_autofill_lookups(&self) -> u64 {
        self.total_autofill_lookups
    }

    /// Returns total CRDT sync delta merges applied.
    #[must_use]
    pub const fn total_sync_merges(&self) -> u64 {
        self.total_sync_merges
    }
}

// ============================================================================
// Section 4: In-Browser Multi-Page PDF Viewer Session Manager
// ============================================================================

/// Viewport zoom mode for an in-browser PDF viewer session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PdfZoomMode {
    /// Explicit zoom scale (`1.0` = 100%, `72.0` DPI base).
    Custom(f64),
    /// Fit page width to viewport width in CSS pixels.
    FitWidth,
    /// Fit entire page inside viewport dimensions.
    FitPage,
    /// 100% actual size (`96.0` CSS DPI).
    ActualSize,
}

/// Additional viewer-applied clockwise page rotation in 90-degree increments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PdfRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl PdfRotation {
    /// Rotates clockwise by 90 degrees.
    #[must_use]
    pub const fn rotate_cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    /// Rotates counter-clockwise by 90 degrees.
    #[must_use]
    pub const fn rotate_ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    /// Returns rotation angle in degrees (`0`, `90`, `180`, or `270`).
    #[must_use]
    pub const fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

/// Cache key identifying a rasterized PDF page bitmap at a quantized DPI & rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PdfCachedTileKey {
    pub page_index: usize,
    /// DPI quantized to nearest integer (e.g., `144` for 200% zoom).
    pub dpi_quantized: u32,
    pub rotation: PdfRotation,
}

#[derive(Debug, Clone)]
struct CachedPdfTile {
    page: RenderedPage,
    byte_size: usize,
    last_access_seq: u64,
}

/// Active full-document text search state for a `PdfViewerSession`.
#[derive(Debug, Clone, Default)]
pub struct PdfSearchState {
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<TextSearchMatch>,
    pub active_match_index: Option<usize>,
}

/// Lightweight metadata summary of a single PDF page.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfPageSummary {
    pub page_index: usize,
    pub width_pt: f64,
    pub height_pt: f64,
    pub intrinsic_rotate_deg: i32,
    pub link_count: usize,
    pub is_cached: bool,
}

/// Telemetry counters for a `PdfViewerSession`'s rasterization cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PdfCacheStats {
    pub cached_pages: usize,
    pub cached_bytes: usize,
    pub budget_bytes: usize,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub evictions: u64,
}

/// In-browser multi-page PDF viewer session wrapping `PdfDocument`,
/// `PdfPageRenderer`, and `PdfTextExtractor` with an LRU bitmap cache,
/// zoom/rotation state, outline navigation, and full-document text search.
#[derive(Debug)]
pub struct PdfViewerSession {
    pub session_id: PdfSessionId,
    pub tab_id: u64,
    pub source_url: String,
    document: PdfDocument,
    current_page: usize,
    zoom_mode: PdfZoomMode,
    rotation: PdfRotation,
    viewport_width_px: u32,
    viewport_height_px: u32,
    max_dimension_px: u32,
    cache_budget_bytes: usize,
    cached_bytes: usize,
    access_clock: u64,
    tile_cache: HashMap<PdfCachedTileKey, CachedPdfTile>,
    search_state: PdfSearchState,
    cache_hits: u64,
    cache_misses: u64,
    evictions: u64,
}

impl PdfViewerSession {
    /// Parses `pdf_bytes` into a new `PdfViewerSession`.
    pub fn open(
        session_id: PdfSessionId,
        tab_id: u64,
        source_url: impl Into<String>,
        pdf_bytes: &[u8],
        cache_budget_bytes: usize,
    ) -> PlatformHubResult<Self> {
        let document = PdfDocument::parse(pdf_bytes)?;
        Ok(Self {
            session_id,
            tab_id,
            source_url: source_url.into(),
            document,
            current_page: 0,
            zoom_mode: PdfZoomMode::ActualSize,
            rotation: PdfRotation::Deg0,
            viewport_width_px: 1080,
            viewport_height_px: 1920,
            max_dimension_px: 2048,
            cache_budget_bytes: cache_budget_bytes.max(64 * 1024),
            cached_bytes: 0,
            access_clock: 0,
            tile_cache: HashMap::new(),
            search_state: PdfSearchState::default(),
            cache_hits: 0,
            cache_misses: 0,
            evictions: 0,
        })
    }

    /// Returns PDF document version `(major, minor)`.
    #[must_use]
    pub fn pdf_version(&self) -> (u8, u8) {
        self.document.version()
    }

    /// Returns document metadata dictionary (`Title`, `Author`, etc.).
    #[must_use]
    pub fn document_info(&self) -> PdfDocumentInfo {
        self.document.info()
    }

    /// Returns total number of pages in the PDF.
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.document.page_count()
    }

    /// Returns the currently focused zero-based page index.
    #[must_use]
    pub const fn current_page(&self) -> usize {
        self.current_page
    }

    /// Navigates to `page_index`, returning an error if out of bounds.
    pub fn go_to_page(&mut self, page_index: usize) -> PlatformHubResult<usize> {
        let count = self.document.page_count();
        if page_index >= count {
            return Err(PlatformHubError::Pdf(format!(
                "page index {page_index} out of bounds for {count}-page PDF"
            )));
        }
        self.current_page = page_index;
        Ok(self.current_page)
    }

    /// Advances to the next page (clamping at the last page).
    pub fn next_page(&mut self) -> usize {
        let count = self.document.page_count();
        if count > 0 && self.current_page + 1 < count {
            self.current_page += 1;
        }
        self.current_page
    }

    /// Moves to the previous page (clamping at page 0).
    pub fn prev_page(&mut self) -> usize {
        self.current_page = self.current_page.saturating_sub(1);
        self.current_page
    }

    /// Updates viewport pixel dimensions (used by `FitWidth` and `FitPage` zoom modes).
    pub fn set_viewport(&mut self, width_px: u32, height_px: u32) {
        self.viewport_width_px = width_px.max(64);
        self.viewport_height_px = height_px.max(64);
    }

    /// Sets the active zoom mode (clamping custom scales to `0.25..=8.0`).
    pub fn set_zoom(&mut self, mode: PdfZoomMode) {
        self.zoom_mode = match mode {
            PdfZoomMode::Custom(z) if z.is_finite() => PdfZoomMode::Custom(z.clamp(0.25, 8.0)),
            PdfZoomMode::Custom(_) => PdfZoomMode::ActualSize,
            other => other,
        };
    }

    /// Returns the active zoom mode.
    #[must_use]
    pub const fn zoom_mode(&self) -> PdfZoomMode {
        self.zoom_mode
    }

    /// Rotates the viewer clockwise by 90 degrees.
    pub fn rotate_clockwise(&mut self) -> PdfRotation {
        self.rotation = self.rotation.rotate_cw();
        self.rotation
    }

    /// Rotates the viewer counter-clockwise by 90 degrees.
    pub fn rotate_counter_clockwise(&mut self) -> PdfRotation {
        self.rotation = self.rotation.rotate_ccw();
        self.rotation
    }

    /// Returns the active viewer rotation.
    #[must_use]
    pub const fn rotation(&self) -> PdfRotation {
        self.rotation
    }

    /// Computes effective rendering DPI for `page_index` given active zoom mode and viewport.
    pub fn effective_dpi_for_page(&self, page_index: usize) -> PlatformHubResult<f64> {
        let page = self.document.page(page_index)?;
        let vbox = page.visible_box();
        let w_pt = vbox.width().max(1.0);
        let h_pt = vbox.height().max(1.0);
        let dpi = match self.zoom_mode {
            PdfZoomMode::ActualSize => 96.0,
            PdfZoomMode::Custom(scale) => (72.0 * scale).clamp(18.0, 576.0),
            PdfZoomMode::FitWidth => {
                (f64::from(self.viewport_width_px) * 72.0 / w_pt).clamp(18.0, 576.0)
            }
            PdfZoomMode::FitPage => {
                let dpi_w = f64::from(self.viewport_width_px) * 72.0 / w_pt;
                let dpi_h = f64::from(self.viewport_height_px) * 72.0 / h_pt;
                dpi_w.min(dpi_h).clamp(18.0, 576.0)
            }
        };
        Ok(dpi)
    }

    /// Renders `page_index` (serving from the LRU tile cache on hit, or rasterizing
    /// via `PdfPageRenderer::render_page` on miss and enforcing the byte budget).
    pub fn render_page(&mut self, page_index: usize) -> PlatformHubResult<RenderedPage> {
        let dpi = self.effective_dpi_for_page(page_index)?;
        let key = PdfCachedTileKey {
            page_index,
            dpi_quantized: dpi.round().max(18.0) as u32,
            rotation: self.rotation,
        };

        self.access_clock = self.access_clock.saturating_add(1);
        let seq = self.access_clock;

        if let Some(entry) = self.tile_cache.get_mut(&key) {
            entry.last_access_seq = seq;
            self.cache_hits = self.cache_hits.saturating_add(1);
            return Ok(entry.page.clone());
        }

        self.cache_misses = self.cache_misses.saturating_add(1);
        let opts = RenderOptions {
            dpi: f64::from(key.dpi_quantized),
            background: PdfRgba::WHITE,
            max_dimension: self.max_dimension_px,
            max_ops: 200_000,
            render_text: true,
        };
        let rendered = PdfPageRenderer::render_page(&self.document, page_index, &opts)?;
        let byte_size = rendered.pixels.len().max(1);

        // Evict LRU tiles until we fit within `cache_budget_bytes`.
        self.evict_until_within(self.cache_budget_bytes.saturating_sub(byte_size));

        if byte_size <= self.cache_budget_bytes {
            self.cached_bytes = self.cached_bytes.saturating_add(byte_size);
            self.tile_cache.insert(
                key,
                CachedPdfTile {
                    page: rendered.clone(),
                    byte_size,
                    last_access_seq: seq,
                },
            );
        }

        Ok(rendered)
    }

    /// Computes a list of neighbor page indices around `current_page` that are not yet cached
    /// and should be prefetched for smooth scrolling.
    #[must_use]
    pub fn prefetch_candidates(&self, radius: usize) -> Vec<usize> {
        let total = self.document.page_count();
        if total == 0 {
            return Vec::new();
        }
        let start = self.current_page.saturating_sub(radius);
        let end = (self.current_page + radius).min(total - 1);
        let mut out = Vec::new();
        for idx in start..=end {
            let already_cached = self.tile_cache.keys().any(|k| k.page_index == idx);
            if !already_cached {
                out.push(idx);
            }
        }
        out
    }

    /// Extracts plain reading-order text from `page_index`.
    pub fn extract_page_text(&self, page_index: usize) -> PlatformHubResult<String> {
        Ok(PdfTextExtractor::extract_page_text(
            &self.document,
            page_index,
        )?)
    }

    /// Extracts positioned text spans from `page_index` for selection/highlighting.
    pub fn extract_page_spans(
        &self,
        page_index: usize,
    ) -> PlatformHubResult<Vec<ExtractedTextSpan>> {
        Ok(PdfTextExtractor::extract_page_spans(
            &self.document,
            page_index,
        )?)
    }

    /// Searches across all pages in the PDF for `query` and updates internal search state.
    pub fn search_document(
        &mut self,
        query: &str,
        case_sensitive: bool,
    ) -> PlatformHubResult<Vec<TextSearchMatch>> {
        let mut all_matches = Vec::new();
        if !query.is_empty() {
            for idx in 0..self.document.page_count() {
                let mut page_hits = PdfTextExtractor::search_page_text(
                    &self.document,
                    idx,
                    query,
                    case_sensitive,
                )?;
                all_matches.append(&mut page_hits);
            }
        }
        let active_idx = if all_matches.is_empty() {
            None
        } else {
            Some(0)
        };
        self.search_state = PdfSearchState {
            query: query.to_string(),
            case_sensitive,
            matches: all_matches.clone(),
            active_match_index: active_idx,
        };
        Ok(all_matches)
    }

    /// Advances to the next text search match and jumps `current_page` to its page.
    pub fn next_search_match(&mut self) -> Option<&TextSearchMatch> {
        if self.search_state.matches.is_empty() {
            return None;
        }
        let next = match self.search_state.active_match_index {
            Some(i) => (i + 1) % self.search_state.matches.len(),
            None => 0,
        };
        self.search_state.active_match_index = Some(next);
        let m = &self.search_state.matches[next];
        self.current_page = m.page_index;
        Some(m)
    }

    /// Returns the document outline (table of contents / bookmarks).
    #[must_use]
    pub fn outlines(&self) -> Vec<PdfOutlineItem> {
        self.document.outlines()
    }

    /// Returns hyperlinks on `page_index`.
    pub fn page_links(&self, page_index: usize) -> PlatformHubResult<Vec<PdfLinkInfo>> {
        Ok(self.document.page_links(page_index)?)
    }

    /// Builds a lightweight summary of `page_index`.
    pub fn page_summary(&self, page_index: usize) -> PlatformHubResult<PdfPageSummary> {
        let page = self.document.page(page_index)?;
        let vbox = page.visible_box();
        let link_count = self
            .document
            .page_links(page_index)
            .map_or(0, |links| links.len());
        let is_cached = self.tile_cache.keys().any(|k| k.page_index == page_index);
        Ok(PdfPageSummary {
            page_index,
            width_pt: vbox.width(),
            height_pt: vbox.height(),
            intrinsic_rotate_deg: page.rotate,
            link_count,
            is_cached,
        })
    }

    /// Evicts least-recently-used cached tiles until `cached_bytes <= target_bytes`.
    /// Returns `(tiles_evicted, bytes_freed)`.
    pub fn evict_until_within(&mut self, target_bytes: usize) -> (usize, usize) {
        let mut tiles_evicted = 0usize;
        let mut bytes_freed = 0usize;
        while self.cached_bytes > target_bytes && !self.tile_cache.is_empty() {
            let oldest_key = self
                .tile_cache
                .iter()
                .min_by_key(|(_, v)| v.last_access_seq)
                .map(|(k, _)| *k);
            if let Some(k) = oldest_key {
                if let Some(removed) = self.tile_cache.remove(&k) {
                    self.cached_bytes = self.cached_bytes.saturating_sub(removed.byte_size);
                    bytes_freed = bytes_freed.saturating_add(removed.byte_size);
                    tiles_evicted = tiles_evicted.saturating_add(1);
                    self.evictions = self.evictions.saturating_add(1);
                }
            } else {
                break;
            }
        }
        (tiles_evicted, bytes_freed)
    }

    /// Returns current cache statistics for this PDF session.
    #[must_use]
    pub fn cache_stats(&self) -> PdfCacheStats {
        PdfCacheStats {
            cached_pages: self.tile_cache.len(),
            cached_bytes: self.cached_bytes,
            budget_bytes: self.cache_budget_bytes,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            evictions: self.evictions,
        }
    }
}

/// Manages all open `PdfViewerSession` instances across tabs with global memory-budget enforcement.
#[derive(Debug)]
pub struct PdfSessionRegistry {
    sessions: BTreeMap<PdfSessionId, PdfViewerSession>,
    next_id: u64,
    global_budget_bytes: usize,
    max_sessions: usize,
}

impl PdfSessionRegistry {
    /// Creates a new `PdfSessionRegistry` from profile config.
    #[must_use]
    pub fn new(config: &BrowserProfileConfig) -> Self {
        Self {
            sessions: BTreeMap::new(),
            next_id: 1,
            global_budget_bytes: config.pdf_cache_budget_bytes,
            max_sessions: config.max_pdf_sessions,
        }
    }

    /// Opens a new PDF viewer session for `tab_id`.
    pub fn open_session(
        &mut self,
        tab_id: u64,
        source_url: impl Into<String>,
        pdf_bytes: &[u8],
    ) -> PlatformHubResult<PdfSessionId> {
        if self.sessions.len() >= self.max_sessions {
            return Err(PlatformHubError::QuotaExceeded(format!(
                "maximum PDF sessions ({}) reached",
                self.max_sessions
            )));
        }
        let id = PdfSessionId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let per_session_budget = (self.global_budget_bytes / 2).max(64 * 1024);
        let session = PdfViewerSession::open(id, tab_id, source_url, pdf_bytes, per_session_budget)?;
        self.sessions.insert(id, session);
        Ok(id)
    }

    /// Gets a shared reference to a PDF session.
    pub fn get(&self, id: PdfSessionId) -> PlatformHubResult<&PdfViewerSession> {
        self.sessions
            .get(&id)
            .ok_or(PlatformHubError::PdfSessionNotFound(id))
    }

    /// Gets a mutable reference to a PDF session.
    pub fn get_mut(&mut self, id: PdfSessionId) -> PlatformHubResult<&mut PdfViewerSession> {
        self.sessions
            .get_mut(&id)
            .ok_or(PlatformHubError::PdfSessionNotFound(id))
    }

    /// Closes a specific PDF session.
    pub fn close_session(&mut self, id: PdfSessionId) -> bool {
        self.sessions.remove(&id).is_some()
    }

    /// Closes all PDF sessions owned by `tab_id`.
    pub fn close_sessions_for_tab(&mut self, tab_id: u64) -> usize {
        let to_remove: Vec<PdfSessionId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.tab_id == tab_id)
            .map(|(id, _)| *id)
            .collect();
        let count = to_remove.len();
        for id in to_remove {
            self.sessions.remove(&id);
        }
        count
    }

    /// Total number of open PDF sessions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Returns true if no PDF sessions are open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Total cached bitmap bytes across all open PDF sessions.
    #[must_use]
    pub fn total_cached_bytes(&self) -> usize {
        self.sessions.values().map(|s| s.cached_bytes).sum()
    }

    /// Evicts cached PDF tiles across sessions to bring total bytes under `target_bytes`.
    /// Returns `(tiles_evicted, bytes_freed)`.
    pub fn reclaim_to_budget(&mut self, target_bytes: usize) -> (usize, usize) {
        let current = self.total_cached_bytes();
        if current <= target_bytes {
            return (0, 0);
        }
        let session_count = self.sessions.len().max(1);
        let per_session_target = target_bytes / session_count;
        let mut total_tiles = 0usize;
        let mut total_bytes = 0usize;
        for session in self.sessions.values_mut() {
            let (t, b) = session.evict_until_within(per_session_target);
            total_tiles = total_tiles.saturating_add(t);
            total_bytes = total_bytes.saturating_add(b);
        }
        (total_tiles, total_bytes)
    }
}

// ============================================================================
// Section 5: WebRTC + WebCodecs Media Call Session Coordinator
// ============================================================================

/// High-level signaling and transport lifecycle state of a WebRTC call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallLifecycleState {
    Idle,
    GatheringCandidates,
    LocalSdpApplied,
    RemoteSdpApplied,
    Connecting,
    Connected,
    Closed,
}

impl CallLifecycleState {
    /// Short lowercase status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::GatheringCandidates => "gathering",
            Self::LocalSdpApplied => "local_sdp_applied",
            Self::RemoteSdpApplied => "remote_sdp_applied",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Closed => "closed",
        }
    }
}

/// Audit record of an exchanged ICE candidate (local or remote).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceExchangeRecord {
    pub foundation: String,
    pub priority: u32,
    pub address: SocketAddr,
    pub is_local: bool,
    pub added_at_ms: u64,
}

/// Combined RTP jitter buffer and WebCodecs video decoder statistics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaTrackStats {
    pub audio_jitter: JitterStats,
    pub video_jitter: JitterStats,
    pub video_decoder: VideoDecoderStats,
    pub total_rtp_ingested: u64,
}

/// Real-time A/V lip-sync telemetry derived from `AvSyncClock`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AvLipSyncTelemetry {
    pub current_media_time_us: Option<i64>,
    pub playback_rate: f64,
    pub stats: AvSyncStats,
    pub in_sync: bool,
}

/// Result of encoding and validating a STUN binding probe via `StunMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunProbeReport {
    pub transaction_id: [u8; 12],
    pub encoded_bytes: Vec<u8>,
    pub decoded_message_type: u16,
    pub is_valid_stun: bool,
}

/// End-to-end WebRTC + WebCodecs call session wiring `WebRtcTransport`,
/// `SdpSession`, `IceAgent`, `StunMessage`, `VideoDecoder`, dual `AdaptiveJitterBuffer`s,
/// and `AvSyncClock`.
#[derive(Debug)]
pub struct WebRtcCallSession {
    pub call_id: CallSessionId,
    pub tab_id: u64,
    pub state: CallLifecycleState,
    pub transport: WebRtcTransport,
    pub local_sdp: Option<SdpSession>,
    pub remote_sdp: Option<SdpSession>,
    pub video_decoder: VideoDecoder,
    pub audio_jitter: AdaptiveJitterBuffer,
    pub video_jitter: AdaptiveJitterBuffer,
    pub av_sync: AvSyncClock,
    ice_log: Vec<IceExchangeRecord>,
    total_rtp_ingested: u64,
    video_payload_type: u8,
    audio_payload_type: u8,
}

/// Initialization parameters for creating a `WebRtcCallSession`.
#[derive(Debug, Clone)]
pub struct WebRtcCallInit {
    pub tab_id: u64,
    pub ice_role: IceRole,
    pub dtls_role: DtlsRole,
    pub local_ufrag: String,
    pub local_pwd: String,
    pub local_cert_der: Vec<u8>,
    pub expected_remote_fingerprint: Option<DtlsFingerprint>,
    pub seed: u64,
}

/// Request descriptor for `PlatformServicesHub::evaluate_navigation`.
#[derive(Debug, Clone)]
pub struct NavigationRequest {
    pub request_id: u64,
    pub tab_id: u64,
    pub frame_id: u64,
    pub parent_frame_id: Option<u64>,
    pub url: String,
    pub page_title: String,
    pub visit_type: VisitType,
    pub record_in_history: bool,
    pub now_ms: u64,
}

impl WebRtcCallSession {
    /// Creates a new `WebRtcCallSession` from `WebRtcCallInit` and media buffer configs.
    pub fn new(
        call_id: CallSessionId,
        init: WebRtcCallInit,
        audio_jitter_cfg: JitterBufferConfig,
        video_jitter_cfg: JitterBufferConfig,
        av_sync_cfg: AvSyncConfig,
    ) -> PlatformHubResult<Self> {
        let ice_cfg = IceConfig {
            role: init.ice_role,
            nomination_mode: NominationMode::Regular,
            local_ufrag: init.local_ufrag,
            local_pwd: init.local_pwd,
            tie_breaker: init.seed ^ 0xA5A5_1234_5678_9ABC,
            ta_pacing_ms: 50,
            rto_ms: 500,
            max_retransmits: 7,
            consent_interval_ms: 5_000,
            consent_timeout_ms: 30_000,
            rng_seed: init.seed,
        };
        let transport = WebRtcTransport::new(
            ice_cfg,
            init.dtls_role,
            init.local_cert_der,
            init.expected_remote_fingerprint,
            5000,
            init.seed,
        );
        let audio_jitter = AdaptiveJitterBuffer::new(audio_jitter_cfg)?;
        let video_jitter = AdaptiveJitterBuffer::new(video_jitter_cfg)?;
        let av_sync = AvSyncClock::new(av_sync_cfg)?;

        Ok(Self {
            call_id,
            tab_id: init.tab_id,
            state: CallLifecycleState::Idle,
            transport,
            local_sdp: None,
            remote_sdp: None,
            video_decoder: VideoDecoder::new(64),
            audio_jitter,
            video_jitter,
            av_sync,
            ice_log: Vec::new(),
            total_rtp_ingested: 0,
            video_payload_type: 96,
            audio_payload_type: 111,
        })
    }

    /// Configures payload types used to demultiplex incoming RTP packets between
    /// the audio and video jitter buffers.
    pub fn set_payload_types(&mut self, audio_pt: u8, video_pt: u8) {
        self.audio_payload_type = audio_pt;
        self.video_payload_type = video_pt;
    }

    /// Parses and applies a local SDP offer/answer string.
    pub fn set_local_sdp(&mut self, sdp_text: &str) -> PlatformHubResult<()> {
        let parsed = SdpParser::parse(sdp_text)?;
        self.local_sdp = Some(parsed);
        if self.state == CallLifecycleState::Idle {
            self.state = CallLifecycleState::LocalSdpApplied;
        }
        Ok(())
    }

    /// Parses and applies a remote SDP offer/answer string, automatically extracting
    /// remote ICE credentials into `IceAgent` if present.
    pub fn set_remote_sdp(&mut self, sdp_text: &str) -> PlatformHubResult<()> {
        let parsed = SdpParser::parse(sdp_text)?;
        if let Some((ufrag, pwd)) = parsed.effective_ice_credentials(0) {
            self.transport.ice.set_remote_credentials(ufrag, pwd);
        }
        self.remote_sdp = Some(parsed);
        self.state = CallLifecycleState::RemoteSdpApplied;
        Ok(())
    }

    /// Adds a local ICE candidate to the ICE agent and logs it.
    pub fn add_local_ice_candidate(&mut self, candidate: IceCandidate, now_ms: u64) {
        self.ice_log.push(IceExchangeRecord {
            foundation: candidate.foundation.clone(),
            priority: candidate.priority,
            address: candidate.address,
            is_local: true,
            added_at_ms: now_ms,
        });
        self.transport.ice.add_local_candidate(candidate);
        if self.state == CallLifecycleState::Idle {
            self.state = CallLifecycleState::GatheringCandidates;
        }
    }

    /// Adds a remote ICE candidate to the ICE agent and triggers candidate pair formation.
    pub fn add_remote_ice_candidate(&mut self, candidate: IceCandidate, now_ms: u64) {
        self.ice_log.push(IceExchangeRecord {
            foundation: candidate.foundation.clone(),
            priority: candidate.priority,
            address: candidate.address,
            is_local: false,
            added_at_ms: now_ms,
        });
        self.transport.ice.add_remote_candidate(candidate);
        if matches!(
            self.state,
            CallLifecycleState::LocalSdpApplied | CallLifecycleState::RemoteSdpApplied
        ) {
            self.state = CallLifecycleState::Connecting;
        }
    }

    /// Builds, encodes, and round-trip validates a STUN Binding Request probe.
    pub fn build_stun_binding_probe(
        &self,
        transaction_id: [u8; 12],
    ) -> PlatformHubResult<StunProbeReport> {
        let msg = StunMessage::binding_request(transaction_id);
        let encoded = msg.encode()?;
        let is_valid = StunMessage::is_stun_packet(&encoded);
        let decoded = StunMessage::decode(&encoded)?;
        Ok(StunProbeReport {
            transaction_id,
            encoded_bytes: encoded,
            decoded_message_type: decoded.message_type(),
            is_valid_stun: is_valid,
        })
    }

    /// Configures the WebCodecs `VideoDecoder` for incoming video RTP frames.
    pub fn configure_video_decoder(
        &mut self,
        config: VideoDecoderConfig,
    ) -> PlatformHubResult<()> {
        self.video_decoder.configure(config)?;
        Ok(())
    }

    /// Ingests an inbound `webrtc_transport::RtpPacket`, bridging it into the
    /// appropriate `av_codecs_pipeline::AdaptiveJitterBuffer` (audio or video).
    pub fn ingest_rtp_packet(&mut self, packet: &NetRtpPacket, arrival_time_us: i64) {
        self.total_rtp_ingested = self.total_rtp_ingested.saturating_add(1);
        let media_pkt = MediaRtpPacket {
            sequence_number: packet.sequence_number,
            timestamp: packet.timestamp,
            ssrc: packet.ssrc,
            payload_type: packet.payload_type,
            marker: packet.marker,
            arrival_time_us,
            payload: packet.payload.clone(),
        };
        if packet.payload_type == self.video_payload_type {
            self.video_jitter.push(media_pkt);
        } else {
            self.audio_jitter.push(media_pkt);
        }
    }

    /// Pops the next audio playout action from the audio jitter buffer and updates
    /// the master-audio `AvSyncClock` when a packet is delivered.
    pub fn poll_audio_playout(&mut self, now_us: i64) -> PlayoutAction {
        let action = self.audio_jitter.pop_next_playout(now_us);
        if let PlayoutAction::Deliver(ref pkt) = action {
            // Convert 48 kHz RTP timestamp ticks to microseconds.
            let audio_pts_us = (i64::from(pkt.timestamp) * 1_000_000) / 48_000;
            self.av_sync.update_audio_clock(audio_pts_us, now_us);
        }
        action
    }

    /// Pops the next video playout action from the video jitter buffer and, if the
    /// video decoder is configured, submits an `EncodedVideoChunk` and processes the queue.
    pub fn poll_video_playout_and_decode(
        &mut self,
        now_us: i64,
        is_keyframe: bool,
    ) -> PlatformHubResult<(PlayoutAction, Vec<VideoFrame>)> {
        let action = self.video_jitter.pop_next_playout(now_us);
        let mut decoded_frames = Vec::new();
        if let PlayoutAction::Deliver(ref pkt) = action
            && self.video_decoder.state() == nirvana_media::av_codecs_pipeline::CodecState::Configured
        {
            let pts_us = (i64::from(pkt.timestamp) * 1_000_000) / 90_000;
            let chunk_type = if is_keyframe {
                EncodedChunkType::Key
            } else {
                EncodedChunkType::Delta
            };
            let chunk = EncodedVideoChunk::new(
                chunk_type,
                pts_us,
                Some(33_333),
                pkt.payload.clone(),
            );
            self.video_decoder.decode(chunk)?;
            let _ = self.video_decoder.process_queue(4)?;
            decoded_frames = self.video_decoder.drain_outputs();
        }
        Ok((action, decoded_frames))
    }

    /// Evaluates whether a decoded video frame with `video_pts_us` should be presented,
    /// waited on, or dropped relative to the master-audio `AvSyncClock`.
    pub fn evaluate_video_sync(
        &mut self,
        video_pts_us: i64,
        wall_time_us: i64,
        frame_duration_us: u64,
    ) -> SyncDecision {
        self.av_sync
            .evaluate_video_frame(video_pts_us, wall_time_us, frame_duration_us)
    }

    /// Updates the master-audio clock directly (useful when audio frames are decoded out-of-band).
    pub fn update_audio_clock(&mut self, audio_pts_us: i64, wall_time_us: i64) {
        self.av_sync.update_audio_clock(audio_pts_us, wall_time_us);
    }

    /// Returns current ICE connection state.
    #[must_use]
    pub fn ice_state(&self) -> IceConnectionState {
        self.transport.ice.state()
    }

    /// Returns combined media track statistics.
    #[must_use]
    pub fn media_stats(&self) -> MediaTrackStats {
        MediaTrackStats {
            audio_jitter: self.audio_jitter.stats(),
            video_jitter: self.video_jitter.stats(),
            video_decoder: self.video_decoder.stats(),
            total_rtp_ingested: self.total_rtp_ingested,
        }
    }

    /// Returns A/V lip-sync telemetry at `wall_time_us`.
    #[must_use]
    pub fn lip_sync_telemetry(&self, wall_time_us: i64) -> AvLipSyncTelemetry {
        let stats = self.av_sync.stats();
        let in_sync = stats.current_av_offset_ms.abs() <= 45.0;
        AvLipSyncTelemetry {
            current_media_time_us: self.av_sync.current_media_time_us(wall_time_us),
            playback_rate: self.av_sync.playback_rate(),
            stats,
            in_sync,
        }
    }

    /// Returns the ICE candidate exchange log.
    #[must_use]
    pub fn ice_exchange_log(&self) -> &[IceExchangeRecord] {
        &self.ice_log
    }

    /// Closes the call session, ICE agent, and WebCodecs video decoder.
    pub fn close(&mut self) {
        self.transport.ice.close();
        self.video_decoder.close();
        self.audio_jitter.reset();
        self.video_jitter.reset();
        self.state = CallLifecycleState::Closed;
    }
}

/// Manages active `WebRtcCallSession` instances across tabs.
#[derive(Debug)]
pub struct WebRtcCallManager {
    calls: BTreeMap<CallSessionId, WebRtcCallSession>,
    next_id: u64,
    max_calls: usize,
    audio_jitter_cfg: JitterBufferConfig,
    video_jitter_cfg: JitterBufferConfig,
    av_sync_cfg: AvSyncConfig,
}

impl WebRtcCallManager {
    /// Creates a new `WebRtcCallManager` from profile configuration.
    #[must_use]
    pub fn new(config: &BrowserProfileConfig) -> Self {
        Self {
            calls: BTreeMap::new(),
            next_id: 1,
            max_calls: config.max_webrtc_calls,
            audio_jitter_cfg: config.webrtc_audio_jitter_config,
            video_jitter_cfg: config.webrtc_video_jitter_config,
            av_sync_cfg: config.av_sync_config,
        }
    }

    /// Creates and registers a new WebRTC call session.
    pub fn create_call(&mut self, init: WebRtcCallInit) -> PlatformHubResult<CallSessionId> {
        if self.calls.len() >= self.max_calls {
            return Err(PlatformHubError::QuotaExceeded(format!(
                "maximum concurrent WebRTC calls ({}) reached",
                self.max_calls
            )));
        }
        let id = CallSessionId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let session = WebRtcCallSession::new(
            id,
            init,
            self.audio_jitter_cfg,
            self.video_jitter_cfg,
            self.av_sync_cfg,
        )?;
        self.calls.insert(id, session);
        Ok(id)
    }

    /// Gets a shared reference to a call session.
    pub fn get(&self, id: CallSessionId) -> PlatformHubResult<&WebRtcCallSession> {
        self.calls
            .get(&id)
            .ok_or(PlatformHubError::CallSessionNotFound(id))
    }

    /// Gets a mutable reference to a call session.
    pub fn get_mut(&mut self, id: CallSessionId) -> PlatformHubResult<&mut WebRtcCallSession> {
        self.calls
            .get_mut(&id)
            .ok_or(PlatformHubError::CallSessionNotFound(id))
    }

    /// Closes and removes a call session.
    pub fn close_call(&mut self, id: CallSessionId) -> bool {
        if let Some(mut call) = self.calls.remove(&id) {
            call.close();
            true
        } else {
            false
        }
    }

    /// Closes all WebRTC calls belonging to `tab_id`.
    pub fn close_calls_for_tab(&mut self, tab_id: u64) -> usize {
        let ids: Vec<CallSessionId> = self
            .calls
            .iter()
            .filter(|(_, c)| c.tab_id == tab_id)
            .map(|(id, _)| *id)
            .collect();
        let count = ids.len();
        for id in ids {
            let _ = self.close_call(id);
        }
        count
    }

    /// Returns the number of active call sessions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.calls.len()
    }

    /// Returns true if there are no active call sessions.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }
}

// ============================================================================
// Section 6: Rich-Text Editor + HTML5 Form Validation & Submission Coordinator
// ============================================================================

/// Policy governing synchronous `beforeinput` interception in a `RichEditFormSession`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeforeInputPolicy {
    /// Optional maximum character length allowed in a single `insertText` payload.
    pub max_insert_chars: Option<usize>,
    /// Optional list of forbidden substrings (e.g. `"<script"` for hardened rich-text fields).
    pub blocked_substrings: Vec<String>,
    /// If true, reject all edits (read-only lock).
    pub read_only: bool,
}

impl Default for BeforeInputPolicy {
    fn default() -> Self {
        Self {
            max_insert_chars: Some(65_536),
            blocked_substrings: Vec::new(),
            read_only: false,
        }
    }
}

/// Wire encoding format for HTML5 form submission dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormSubmissionEncoding {
    /// `multipart/form-data; boundary=...` (RFC 7578).
    MultipartFormData,
    /// `text/plain` (WHATWG HTML §4.10.21.8).
    TextPlain,
}

/// Complete outcome of validating and serializing an HTML5 form submission.
#[derive(Debug, Clone)]
pub struct FormSubmissionOutcome {
    pub form_node_id: Option<NodeId>,
    pub valid: bool,
    pub invalid_control_count: usize,
    pub validation_result: Option<FormValidationResult>,
    pub control_reports: Vec<ValidationReport>,
    pub content_type: String,
    pub serialized_body: Vec<u8>,
    pub field_count: usize,
    pub promoted_shadow_hosts: usize,
}

/// Snapshot of undo/redo stack depth and recent input events for an editor session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorUndoSummary {
    pub can_undo: bool,
    pub can_redo: bool,
    pub before_input_events: usize,
    pub committed_input_events: usize,
    pub blocked_by_policy_count: u64,
}

/// Unified rich-text editing & HTML5 form validation session wiring `RichEditor`,
/// `FormValidator`, `FormDataSet`, `SlotAssignmentEngine`, and `CustomElementRegistry`.
#[derive(Debug)]
pub struct RichEditFormSession {
    pub session_id: EditorSessionId,
    pub tab_id: u64,
    pub frame_id: u64,
    pub editor: RichEditor,
    pub form_validator: FormValidator,
    pub slot_engine: SlotAssignmentEngine,
    pub custom_elements: CustomElementRegistry,
    pub before_input_policy: BeforeInputPolicy,
    blocked_by_policy_count: u64,
    total_submissions: u64,
    successful_submissions: u64,
}

impl RichEditFormSession {
    /// Creates a new `RichEditFormSession` with an empty `DomTree`.
    #[must_use]
    pub fn new(session_id: EditorSessionId, tab_id: u64, frame_id: u64) -> Self {
        Self {
            session_id,
            tab_id,
            frame_id,
            editor: RichEditor::new(),
            form_validator: FormValidator::new(),
            slot_engine: SlotAssignmentEngine::new(),
            custom_elements: CustomElementRegistry::new(),
            before_input_policy: BeforeInputPolicy::default(),
            blocked_by_policy_count: 0,
            total_submissions: 0,
            successful_submissions: 0,
        }
    }

    /// Creates a new `RichEditFormSession` wrapping an existing `DomTree`.
    #[must_use]
    pub fn from_tree(
        session_id: EditorSessionId,
        tab_id: u64,
        frame_id: u64,
        tree: DomTree,
    ) -> Self {
        Self {
            session_id,
            tab_id,
            frame_id,
            editor: RichEditor::from_tree(tree),
            form_validator: FormValidator::new(),
            slot_engine: SlotAssignmentEngine::new(),
            custom_elements: CustomElementRegistry::new(),
            before_input_policy: BeforeInputPolicy::default(),
            blocked_by_policy_count: 0,
            total_submissions: 0,
            successful_submissions: 0,
        }
    }

    /// Executes an `EditCommand` while enforcing `before_input_policy` via
    /// `RichEditor::exec_command_with_hook`.
    pub fn exec_command_guarded(&mut self, cmd: EditCommand) -> PlatformHubResult<()> {
        let policy = self.before_input_policy.clone();
        let mut blocked = false;
        let res = self.editor.exec_command_with_hook(cmd, |payload: &mut BeforeInputPayload| {
            if policy.read_only {
                payload.prevent_default();
                blocked = true;
                return;
            }
            if let Some(ref text) = payload.data {
                if let Some(max_chars) = policy.max_insert_chars
                    && text.chars().count() > max_chars
                {
                    payload.prevent_default();
                    blocked = true;
                    return;
                }
                let lower = text.to_ascii_lowercase();
                for forbidden in &policy.blocked_substrings {
                    if !forbidden.is_empty() && lower.contains(&forbidden.to_ascii_lowercase()) {
                        payload.prevent_default();
                        blocked = true;
                        return;
                    }
                }
            }
        });
        if blocked {
            self.blocked_by_policy_count = self.blocked_by_policy_count.saturating_add(1);
        }
        Ok(res?)
    }

    /// Captures the current selection snapshot from `RichEditor`.
    #[must_use]
    pub fn selection_snapshot(&self) -> SelectionSnapshot {
        self.editor.selection.snapshot(&self.editor.registry)
    }

    /// Promotes any Declarative Shadow DOM `<template shadowrootmode="...">` elements
    /// in the session's `DomTree` and returns the promoted shadow host `NodeId`s.
    pub fn promote_declarative_shadow_dom(&mut self) -> Vec<NodeId> {
        self.slot_engine
            .promote_declarative_shadow_dom(&mut self.editor.tree)
    }

    /// Recomputes slot assignments for a shadow host in the session's `DomTree`.
    pub fn recompute_host_slots(&mut self, host: NodeId) {
        self.slot_engine
            .recompute_host_slots(&self.editor.tree, host);
    }

    /// Validates an array of standalone `InputConstraintSpec` controls and, when all
    /// controls are valid, serializes `form_data` using `encoding`.
    pub fn validate_specs_and_submit(
        &mut self,
        specs: &[InputConstraintSpec],
        form_data: &FormDataSet,
        encoding: FormSubmissionEncoding,
    ) -> FormSubmissionOutcome {
        self.total_submissions = self.total_submissions.saturating_add(1);
        let mut reports = Vec::with_capacity(specs.len());
        let mut invalid_count = 0usize;
        for spec in specs {
            let report = self.form_validator.validate_control(spec, None);
            if !report.validity.valid() && report.will_validate {
                invalid_count = invalid_count.saturating_add(1);
            }
            reports.push(report);
        }

        let valid = invalid_count == 0;
        let (content_type, serialized_body) = if valid {
            self.successful_submissions = self.successful_submissions.saturating_add(1);
            match encoding {
                FormSubmissionEncoding::MultipartFormData => form_data.to_multipart_form_data(),
                FormSubmissionEncoding::TextPlain => (
                    "text/plain; charset=utf-8".to_string(),
                    form_data.to_text_plain().into_bytes(),
                ),
            }
        } else {
            (String::new(), Vec::new())
        };

        FormSubmissionOutcome {
            form_node_id: None,
            valid,
            invalid_control_count: invalid_count,
            validation_result: None,
            control_reports: reports,
            content_type,
            serialized_body,
            field_count: form_data.len(),
            promoted_shadow_hosts: 0,
        }
    }

    /// Validates a `<form>` element inside the session's `DomTree`, promotes any
    /// Declarative Shadow DOM templates first, and serializes its `FormDataSet`
    /// when valid.
    pub fn validate_dom_form_and_submit(
        &mut self,
        form_id: NodeId,
        encoding: FormSubmissionEncoding,
    ) -> FormSubmissionOutcome {
        self.total_submissions = self.total_submissions.saturating_add(1);
        let promoted = self.promote_declarative_shadow_dom().len();
        let custom_internals = HashMap::new();
        let val_result = self.form_validator.validate_form(
            &self.editor.tree,
            form_id,
            &custom_internals,
            true,
        );
        let valid = val_result.valid;
        let invalid_control_count = val_result.invalid_controls.len();

        let (content_type, serialized_body, field_count) = if valid {
            self.successful_submissions = self.successful_submissions.saturating_add(1);
            let submitter = SubmitterInfo {
                node_id: None,
                image_coords: None,
            };
            let data = FormDataSet::construct_entry_list(
                &self.editor.tree,
                form_id,
                submitter,
                &custom_internals,
                None,
            );
            let count = data.len();
            let (ct, body) = match encoding {
                FormSubmissionEncoding::MultipartFormData => data.to_multipart_form_data(),
                FormSubmissionEncoding::TextPlain => (
                    "text/plain; charset=utf-8".to_string(),
                    data.to_text_plain().into_bytes(),
                ),
            };
            (ct, body, count)
        } else {
            (String::new(), Vec::new(), 0)
        };

        FormSubmissionOutcome {
            form_node_id: Some(form_id),
            valid,
            invalid_control_count,
            validation_result: Some(val_result),
            control_reports: Vec::new(),
            content_type,
            serialized_body,
            field_count,
            promoted_shadow_hosts: promoted,
        }
    }

    /// Returns a summary of undo/redo availability and input event counts.
    #[must_use]
    pub fn undo_summary(&self) -> EditorUndoSummary {
        EditorUndoSummary {
            can_undo: self.editor.undo_stack.can_undo(),
            can_redo: self.editor.undo_stack.can_redo(),
            before_input_events: self.editor.before_input_history().len(),
            committed_input_events: self.editor.input_history().len(),
            blocked_by_policy_count: self.blocked_by_policy_count,
        }
    }

    /// Returns `(total_submissions, successful_submissions)`.
    #[must_use]
    pub const fn submission_counts(&self) -> (u64, u64) {
        (self.total_submissions, self.successful_submissions)
    }
}

/// Manages active `RichEditFormSession` instances across tabs and frames.
#[derive(Debug)]
pub struct EditorSessionManager {
    sessions: BTreeMap<EditorSessionId, RichEditFormSession>,
    next_id: u64,
    max_sessions: usize,
}

impl EditorSessionManager {
    /// Creates a new `EditorSessionManager` from profile config.
    #[must_use]
    pub fn new(config: &BrowserProfileConfig) -> Self {
        Self {
            sessions: BTreeMap::new(),
            next_id: 1,
            max_sessions: config.max_editor_sessions,
        }
    }

    /// Creates a new editor session with an empty `DomTree`.
    pub fn create_session(
        &mut self,
        tab_id: u64,
        frame_id: u64,
    ) -> PlatformHubResult<EditorSessionId> {
        if self.sessions.len() >= self.max_sessions {
            return Err(PlatformHubError::QuotaExceeded(format!(
                "maximum editor sessions ({}) reached",
                self.max_sessions
            )));
        }
        let id = EditorSessionId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.sessions
            .insert(id, RichEditFormSession::new(id, tab_id, frame_id));
        Ok(id)
    }

    /// Creates a new editor session wrapping an existing `DomTree`.
    pub fn create_session_from_tree(
        &mut self,
        tab_id: u64,
        frame_id: u64,
        tree: DomTree,
    ) -> PlatformHubResult<EditorSessionId> {
        if self.sessions.len() >= self.max_sessions {
            return Err(PlatformHubError::QuotaExceeded(format!(
                "maximum editor sessions ({}) reached",
                self.max_sessions
            )));
        }
        let id = EditorSessionId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.sessions
            .insert(id, RichEditFormSession::from_tree(id, tab_id, frame_id, tree));
        Ok(id)
    }

    /// Gets a shared reference to an editor session.
    pub fn get(&self, id: EditorSessionId) -> PlatformHubResult<&RichEditFormSession> {
        self.sessions
            .get(&id)
            .ok_or(PlatformHubError::EditorSessionNotFound(id))
    }

    /// Gets a mutable reference to an editor session.
    pub fn get_mut(&mut self, id: EditorSessionId) -> PlatformHubResult<&mut RichEditFormSession> {
        self.sessions
            .get_mut(&id)
            .ok_or(PlatformHubError::EditorSessionNotFound(id))
    }

    /// Closes a specific editor session.
    pub fn close_session(&mut self, id: EditorSessionId) -> bool {
        self.sessions.remove(&id).is_some()
    }

    /// Closes all editor sessions owned by `tab_id`.
    pub fn close_sessions_for_tab(&mut self, tab_id: u64) -> usize {
        let ids: Vec<EditorSessionId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.tab_id == tab_id)
            .map(|(id, _)| *id)
            .collect();
        let count = ids.len();
        for id in ids {
            self.sessions.remove(&id);
        }
        count
    }

    /// Returns the number of active editor sessions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Returns true if no editor sessions are open.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}

// ============================================================================
// Section 7: GPU Atlas + VRAM Pressure & Telemetry Health Monitor
// ============================================================================

/// Cross-subsystem memory / VRAM pressure classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PressureLevel {
    Normal,
    Moderate,
    High,
    Critical,
}

impl PressureLevel {
    /// Short lowercase pressure label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Moderate => "moderate",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }
}

/// Summary of a compiled standard browser frame `RenderGraph`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderGraphCompileSummary {
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub has_atlas_uploads: bool,
    pub compiled_pass_count: usize,
    pub transient_memory_bytes: usize,
}

/// Live GPU VRAM & atlas telemetry snapshot from `GpuAtlasFrameOrchestrator`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuAtlasTelemetrySnapshot {
    pub current_frame: u64,
    pub glyph_stats: GlyphCacheStats,
    pub glyph_vram_bytes: usize,
    pub glyph_vram_budget_bytes: usize,
    pub image_atlas_vram_bytes: usize,
    pub image_atlas_budget_bytes: usize,
    pub image_atlas_pages: usize,
    pub image_atlas_live_allocations: usize,
    pub total_vram_bytes: usize,
    pub total_vram_budget_bytes: usize,
    pub vram_utilization_ratio: f64,
    pub pressure_level: PressureLevel,
    pub total_compactions_run: u64,
    pub total_render_graphs_compiled: u64,
}

/// Coordinates `GpuAtlasFrameOrchestrator` frame lifecycle, glyph/image uploads,
/// render-graph compilation, VRAM pressure calculation, and fragmentation compaction.
#[derive(Debug)]
pub struct GpuTelemetryCoordinator {
    pub orchestrator: GpuAtlasFrameOrchestrator,
    total_compactions_run: u64,
    total_render_graphs_compiled: u64,
    moderate_ratio: f64,
    high_ratio: f64,
    critical_ratio: f64,
}

impl GpuTelemetryCoordinator {
    /// Creates a new `GpuTelemetryCoordinator` from profile configuration.
    pub fn new(config: &BrowserProfileConfig) -> PlatformHubResult<Self> {
        let orchestrator = GpuAtlasFrameOrchestrator::new(
            config.glyph_cache_config,
            config.image_atlas_config,
        )?;
        Ok(Self {
            orchestrator,
            total_compactions_run: 0,
            total_render_graphs_compiled: 0,
            moderate_ratio: config.memory_pressure_policy.gpu_moderate_ratio,
            high_ratio: config.memory_pressure_policy.gpu_high_ratio,
            critical_ratio: config.memory_pressure_policy.gpu_critical_ratio,
        })
    }

    /// Advances to `frame` across both the glyph cache and image atlas.
    pub fn begin_frame(&mut self, frame: FrameIndex) {
        self.orchestrator.begin_frame(frame);
    }

    /// Uploads a rasterized glyph into `GpuGlyphCache`.
    pub fn insert_glyph(
        &mut self,
        key: GlyphAtlasKey,
        raster: GlyphRasterInput<'_>,
    ) -> PlatformHubResult<CachedGlyph> {
        Ok(self.orchestrator.glyph_cache.insert_glyph(key, raster)?)
    }

    /// Allocates and uploads an RGBA8 icon/sprite into `image_atlas`.
    pub fn upload_image_sprite(
        &mut self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> PlatformHubResult<AtlasRegion> {
        let expected_size = AtlasSize::new(width, height);
        if expected_size.is_empty() {
            return Err(PlatformHubError::InvalidArgument(
                "image sprite width and height must be > 0".to_string(),
            ));
        }
        Ok(self
            .orchestrator
            .image_atlas
            .allocate_and_upload(width, height, rgba_pixels)?)
    }

    /// Compiles a standard Nirvana browser frame render graph for `(viewport_width, viewport_height)`.
    pub fn compile_standard_frame_graph(
        &mut self,
        viewport_width: u32,
        viewport_height: u32,
        has_atlas_uploads: bool,
    ) -> PlatformHubResult<(CompiledRenderGraph, RenderGraphCompileSummary)> {
        let compiled = GpuAtlasFrameOrchestrator::build_standard_frame_graph(
            viewport_width.max(1),
            viewport_height.max(1),
            has_atlas_uploads,
        )?;
        self.total_render_graphs_compiled = self.total_render_graphs_compiled.saturating_add(1);
        let summary = RenderGraphCompileSummary {
            viewport_width: viewport_width.max(1),
            viewport_height: viewport_height.max(1),
            has_atlas_uploads,
            compiled_pass_count: compiled.execution_order.len(),
            transient_memory_bytes: compiled.total_heap_bytes as usize,
        };
        Ok((compiled, summary))
    }

    /// Compacts fragmented pages across all 4 glyph pools and the RGBA8 image atlas.
    /// Returns the total number of pages compacted.
    pub fn compact_all_atlases(&mut self, min_fragmentation: f32) -> PlatformHubResult<usize> {
        let glyph_compacted = self
            .orchestrator
            .glyph_cache
            .compact_all_pools(min_fragmentation)?;
        let image_reports = self
            .orchestrator
            .image_atlas
            .compact_all_fragmented(min_fragmentation)?;
        let total = glyph_compacted.saturating_add(image_reports.compacted_pages.len());
        self.total_compactions_run = self.total_compactions_run.saturating_add(1);
        Ok(total)
    }

    /// Computes a full live VRAM & glyph-cache telemetry snapshot.
    #[must_use]
    pub fn telemetry_snapshot(&self) -> GpuAtlasTelemetrySnapshot {
        let glyph_cfg = self.orchestrator.glyph_cache.config();
        let glyph_stats = self.orchestrator.glyph_cache.stats();
        let glyph_vram_bytes = self
            .orchestrator
            .glyph_cache
            .pool(GlyphFormat::Alpha8)
            .current_vram_bytes()
            .saturating_add(
                self.orchestrator
                    .glyph_cache
                    .pool(GlyphFormat::LcdRgb8)
                    .current_vram_bytes(),
            )
            .saturating_add(
                self.orchestrator
                    .glyph_cache
                    .pool(GlyphFormat::ColorRgba8)
                    .current_vram_bytes(),
            )
            .saturating_add(
                self.orchestrator
                    .glyph_cache
                    .pool(GlyphFormat::Sdf8)
                    .current_vram_bytes(),
            );
        let glyph_vram_budget_bytes = glyph_cfg
            .alpha_vram_budget
            .saturating_add(glyph_cfg.lcd_vram_budget)
            .saturating_add(glyph_cfg.emoji_vram_budget)
            .saturating_add(glyph_cfg.sdf_vram_budget);

        let image_atlas_vram_bytes = self.orchestrator.image_atlas.current_vram_bytes();
        let image_atlas_budget_bytes = self
            .orchestrator
            .image_atlas
            .config()
            .eviction
            .vram_budget_bytes;
        let total_vram_bytes = glyph_vram_bytes.saturating_add(image_atlas_vram_bytes);
        let total_vram_budget_bytes = glyph_vram_budget_bytes
            .saturating_add(image_atlas_budget_bytes)
            .max(1);
        let ratio = (total_vram_bytes as f64) / (total_vram_budget_bytes as f64);

        let pressure_level = if ratio >= self.critical_ratio {
            PressureLevel::Critical
        } else if ratio >= self.high_ratio {
            PressureLevel::High
        } else if ratio >= self.moderate_ratio {
            PressureLevel::Moderate
        } else {
            PressureLevel::Normal
        };

        GpuAtlasTelemetrySnapshot {
            current_frame: self.orchestrator.current_frame().raw(),
            glyph_stats,
            glyph_vram_bytes,
            glyph_vram_budget_bytes,
            image_atlas_vram_bytes,
            image_atlas_budget_bytes,
            image_atlas_pages: self.orchestrator.image_atlas.page_count(),
            image_atlas_live_allocations: self.orchestrator.image_atlas.live_allocation_count(),
            total_vram_bytes,
            total_vram_budget_bytes,
            vram_utilization_ratio: ratio,
            pressure_level,
            total_compactions_run: self.total_compactions_run,
            total_render_graphs_compiled: self.total_render_graphs_compiled,
        }
    }
}

// ============================================================================
// Section 8: Cross-Subsystem Memory Pressure & Maintenance Controller
// ============================================================================

/// Policy governing cross-subsystem reclamation under memory or VRAM pressure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryPressurePolicy {
    /// GPU VRAM utilization ratio threshold for `PressureLevel::Moderate`.
    pub gpu_moderate_ratio: f64,
    /// GPU VRAM utilization ratio threshold for `PressureLevel::High`.
    pub gpu_high_ratio: f64,
    /// GPU VRAM utilization ratio threshold for `PressureLevel::Critical`.
    pub gpu_critical_ratio: f64,
    /// Fraction of PDF cache budget retained under `Moderate` pressure (`0.0..=1.0`).
    pub pdf_moderate_retain_fraction: f64,
    /// Fraction of PDF cache budget retained under `High` pressure (`0.0..=1.0`).
    pub pdf_high_retain_fraction: f64,
    /// Maximum network audit log entries retained under `High` / `Critical` pressure.
    pub audit_pressure_cap: usize,
    /// Minimum fragmentation threshold for GPU atlas compaction during pressure.
    pub gpu_compact_min_frag: f32,
}

impl Default for MemoryPressurePolicy {
    fn default() -> Self {
        Self {
            gpu_moderate_ratio: 0.65,
            gpu_high_ratio: 0.80,
            gpu_critical_ratio: 0.92,
            pdf_moderate_retain_fraction: 0.50,
            pdf_high_retain_fraction: 0.15,
            audit_pressure_cap: 128,
            gpu_compact_min_frag: 0.25,
        }
    }
}

/// Summary report returned by `PlatformServicesHub::handle_memory_pressure`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PressureReclaimReport {
    pub requested_level: PressureLevel,
    pub pdf_tiles_evicted: usize,
    pub pdf_bytes_freed: usize,
    pub gpu_pages_compacted: usize,
    pub bounce_sites_purged: usize,
    pub crdt_tombstones_compacted: usize,
    pub audit_entries_trimmed: usize,
    pub vault_auto_locked: bool,
}

// ============================================================================
// Section 9: Platform Health Report & Deterministic JSON Diagnostics Exporter
// ============================================================================

/// Overall or per-subsystem health classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubsystemHealthStatus {
    Healthy,
    Degraded,
    Locked,
    Critical,
}

impl SubsystemHealthStatus {
    /// Short lowercase status string for JSON export.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Locked => "locked",
            Self::Critical => "critical",
        }
    }
}

/// Comprehensive cross-subsystem diagnostic snapshot of `PlatformServicesHub`.
#[derive(Debug, Clone)]
pub struct PlatformHealthReport {
    pub profile_id: ProfileId,
    pub profile_name: String,
    pub incognito: bool,
    pub timestamp_ms: u64,
    pub overall_status: SubsystemHealthStatus,
    pub network_stats: NetworkPipelineStats,
    pub vault_state: Option<VaultState>,
    pub vault_entry_count: usize,
    pub fts_stats: IndexStats,
    pub crdt_summary: SyncSummary,
    pub total_omnibox_queries: u64,
    pub total_autofill_lookups: u64,
    pub total_sync_merges: u64,
    pub active_pdf_sessions: usize,
    pub pdf_cache_bytes: usize,
    pub pdf_cache_budget_bytes: usize,
    pub active_webrtc_calls: usize,
    pub active_editor_sessions: usize,
    pub gpu_telemetry: GpuAtlasTelemetrySnapshot,
    pub warnings: Vec<String>,
}

impl PlatformHealthReport {
    /// Serializes this `PlatformHealthReport` into a deterministic, RFC 8259 compliant
    /// JSON object with zero external dependencies.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(2048);
        out.push('{');

        out.push_str("\"profile_id\":");
        out.push_str(&self.profile_id.0.to_string());
        out.push_str(",\"profile_name\":");
        push_json_escaped(&mut out, &self.profile_name);
        out.push_str(",\"incognito\":");
        out.push_str(if self.incognito { "true" } else { "false" });
        out.push_str(",\"timestamp_ms\":");
        out.push_str(&self.timestamp_ms.to_string());
        out.push_str(",\"overall_status\":");
        push_json_escaped(&mut out, self.overall_status.as_str());

        // Network & Privacy Shield + MV3
        out.push_str(",\"network\":{");
        out.push_str(&format!(
            "\"total_requests\":{},\"total_navigations\":{},\"blocked_by_dnr\":{},\"redirected_by_dnr\":{},\"upgraded_by_dnr\":{},\"blocked_by_shield\":{},\"surrogates_served\":{},\"params_stripped\":{},\"cname_cloaks_detected\":{},\"cname_cloaks_blocked\":{},\"installed_extensions\":{},\"enabled_extensions\":{},\"active_dnr_rules\":{},\"audit_retained\":{}",
            self.network_stats.total_requests,
            self.network_stats.total_navigations,
            self.network_stats.blocked_by_dnr,
            self.network_stats.redirected_by_dnr,
            self.network_stats.upgraded_by_dnr,
            self.network_stats.blocked_by_shield,
            self.network_stats.surrogates_served,
            self.network_stats.total_params_stripped,
            self.network_stats.shield_telemetry.cname_cloaks_detected,
            self.network_stats.shield_telemetry.cname_cloaks_blocked,
            self.network_stats.mv3_telemetry.installed_extensions,
            self.network_stats.mv3_telemetry.enabled_extensions,
            self.network_stats.mv3_telemetry.total_active_dnr_rules,
            self.network_stats.audit_retained,
        ));
        out.push('}');

        // Vault + FTS5 + CRDT Sync
        let vault_state_str = match self.vault_state {
            Some(VaultState::Unlocked) => "unlocked",
            Some(VaultState::Locked) => "locked",
            None => "uninitialized",
        };
        out.push_str(",\"storage\":{");
        out.push_str("\"vault_state\":");
        push_json_escaped(&mut out, vault_state_str);
        out.push_str(&format!(
            ",\"vault_entries\":{},\"history_entries\":{},\"bookmark_entries\":{},\"indexed_docs\":{},\"vocabulary_terms\":{},\"omnibox_queries\":{},\"autofill_lookups\":{},\"sync_merges\":{},\"crdt_live_bookmarks\":{},\"crdt_live_history\":{},\"crdt_live_vault\":{}",
            self.vault_entry_count,
            self.fts_stats.history_entries,
            self.fts_stats.bookmark_entries,
            self.fts_stats.indexed_documents,
            self.fts_stats.vocabulary_terms,
            self.total_omnibox_queries,
            self.total_autofill_lookups,
            self.total_sync_merges,
            self.crdt_summary.live_bookmarks,
            self.crdt_summary.live_history,
            self.crdt_summary.live_vault_entries,
        ));
        out.push('}');

        // PDF, WebRTC, Rich Editor
        out.push_str(&format!(
            ",\"sessions\":{{\"active_pdf\":{},\"pdf_cache_bytes\":{},\"pdf_cache_budget_bytes\":{},\"active_webrtc_calls\":{},\"active_editor_sessions\":{}}}",
            self.active_pdf_sessions,
            self.pdf_cache_bytes,
            self.pdf_cache_budget_bytes,
            self.active_webrtc_calls,
            self.active_editor_sessions,
        ));

        // GPU Atlas
        out.push_str(",\"gpu\":{");
        out.push_str(&format!(
            "\"current_frame\":{},\"live_glyphs\":{},\"glyph_hit_rate\":{},\"glyph_vram_bytes\":{},\"image_atlas_vram_bytes\":{},\"image_atlas_pages\":{},\"total_vram_bytes\":{},\"total_vram_budget_bytes\":{},\"vram_utilization_ratio\":{},\"pressure_level\":",
            self.gpu_telemetry.current_frame,
            self.gpu_telemetry.glyph_stats.live_glyphs,
            format_json_f64(f64::from(self.gpu_telemetry.glyph_stats.hit_rate)),
            self.gpu_telemetry.glyph_vram_bytes,
            self.gpu_telemetry.image_atlas_vram_bytes,
            self.gpu_telemetry.image_atlas_pages,
            self.gpu_telemetry.total_vram_bytes,
            self.gpu_telemetry.total_vram_budget_bytes,
            format_json_f64(self.gpu_telemetry.vram_utilization_ratio),
        ));
        push_json_escaped(&mut out, self.gpu_telemetry.pressure_level.as_str());
        out.push_str(&format!(
            ",\"compactions_run\":{},\"render_graphs_compiled\":{}",
            self.gpu_telemetry.total_compactions_run,
            self.gpu_telemetry.total_render_graphs_compiled,
        ));
        out.push('}');

        // Warnings
        out.push_str(",\"warnings\":[");
        for (idx, w) in self.warnings.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_escaped(&mut out, w);
        }
        out.push_str("]}");
        out
    }

    /// Formats a concise human-readable multi-line diagnostic summary for logs or DevTools.
    #[must_use]
    pub fn to_diagnostic_summary(&self) -> String {
        format!(
            "Profile '{}' (id={}, incognito={}) status={}\n\
             Network: reqs={} navs={} dnr_blk={} shield_blk={} surrogates={} stripped={} ext={}/{}\n\
             Storage: vault={:?}({}) fts_docs={} (hist={}, bm={}) crdt=(bm={}, hist={}, vault={})\n\
             Sessions: pdf={} ({}/{} B) webrtc={} editor={}\n\
             GPU: frame={} glyphs={} vram={}/{} B ({:.1}%) pressure={} warnings={}",
            self.profile_name,
            self.profile_id.0,
            self.incognito,
            self.overall_status.as_str(),
            self.network_stats.total_requests,
            self.network_stats.total_navigations,
            self.network_stats.blocked_by_dnr,
            self.network_stats.blocked_by_shield,
            self.network_stats.surrogates_served,
            self.network_stats.total_params_stripped,
            self.network_stats.mv3_telemetry.enabled_extensions,
            self.network_stats.mv3_telemetry.installed_extensions,
            self.vault_state,
            self.vault_entry_count,
            self.fts_stats.indexed_documents,
            self.fts_stats.history_entries,
            self.fts_stats.bookmark_entries,
            self.crdt_summary.live_bookmarks,
            self.crdt_summary.live_history,
            self.crdt_summary.live_vault_entries,
            self.active_pdf_sessions,
            self.pdf_cache_bytes,
            self.pdf_cache_budget_bytes,
            self.active_webrtc_calls,
            self.active_editor_sessions,
            self.gpu_telemetry.current_frame,
            self.gpu_telemetry.glyph_stats.live_glyphs,
            self.gpu_telemetry.total_vram_bytes,
            self.gpu_telemetry.total_vram_budget_bytes,
            self.gpu_telemetry.vram_utilization_ratio * 100.0,
            self.gpu_telemetry.pressure_level.as_str(),
            self.warnings.len(),
        )
    }
}

// ============================================================================
// Section 10: Unified Thread-Safe `PlatformServicesHub` Orchestrator
// ============================================================================

/// Unified, thread-safe (`Send + Sync`) browser-profile orchestrator wiring all
/// Phases 1–9 production subsystems into `nirvana_android`.
///
/// ## Concurrency & Lock Ordering Invariant
/// Each subsystem sits behind its own `Arc<RwLock<...>>` so concurrent reads/writes
/// across unrelated subsystems (e.g., omnibox queries while rendering PDF pages or
/// evaluating DNR rules) never contend. Any operation acquiring multiple subsystem
/// locks MUST acquire them in this strict canonical order to guarantee deadlock freedom:
/// 1. `network`
/// 2. `storage`
/// 3. `pdf`
/// 4. `webrtc`
/// 5. `editor`
/// 6. `gpu`
#[derive(Debug, Clone)]
pub struct PlatformServicesHub {
    config: Arc<BrowserProfileConfig>,
    network: Arc<RwLock<NetworkInterceptionPipeline>>,
    storage: Arc<RwLock<VaultSyncOmniboxCoordinator>>,
    pdf: Arc<RwLock<PdfSessionRegistry>>,
    webrtc: Arc<RwLock<WebRtcCallManager>>,
    editor: Arc<RwLock<EditorSessionManager>>,
    gpu: Arc<RwLock<GpuTelemetryCoordinator>>,
}

impl PlatformServicesHub {
    /// Creates a new `PlatformServicesHub` from a validated `BrowserProfileConfig`.
    pub fn new(config: BrowserProfileConfig) -> PlatformHubResult<Self> {
        config.validate()?;
        let gpu = GpuTelemetryCoordinator::new(&config)?;
        let network = NetworkInterceptionPipeline::new(&config);
        let storage = VaultSyncOmniboxCoordinator::new(&config);
        let pdf = PdfSessionRegistry::new(&config);
        let webrtc = WebRtcCallManager::new(&config);
        let editor = EditorSessionManager::new(&config);

        Ok(Self {
            config: Arc::new(config),
            network: Arc::new(RwLock::new(network)),
            storage: Arc::new(RwLock::new(storage)),
            pdf: Arc::new(RwLock::new(pdf)),
            webrtc: Arc::new(RwLock::new(webrtc)),
            editor: Arc::new(RwLock::new(editor)),
            gpu: Arc::new(RwLock::new(gpu)),
        })
    }

    /// Creates a `PlatformServicesHub` with `BrowserProfileConfig::default()`.
    pub fn with_defaults() -> PlatformHubResult<Self> {
        Self::new(BrowserProfileConfig::default())
    }

    /// Returns a reference to the immutable profile configuration.
    #[must_use]
    pub fn config(&self) -> &BrowserProfileConfig {
        &self.config
    }

    // ------------------------------------------------------------------------
    // Privacy Shield + MV3 DNR + Navigation Workflows
    // ------------------------------------------------------------------------

    /// Loads an EasyList / uBO / AdGuard filter list into Privacy Shield.
    pub fn load_filter_list(&self, list_text: &str) -> PlatformHubResult<(usize, usize)> {
        let mut net = write_lock(&self.network, "network")?;
        Ok(net.load_filter_list(list_text))
    }

    /// Registers an exact DNS CNAME mapping for Privacy Shield CNAME uncloaking.
    pub fn register_cname_mapping(
        &self,
        alias: impl Into<String>,
        canonical_target: impl Into<String>,
        ttl_secs: u64,
    ) -> PlatformHubResult<()> {
        let mut net = write_lock(&self.network, "network")?;
        net.cname_resolver
            .insert_exact(alias, canonical_target, ttl_secs);
        Ok(())
    }

    /// Installs a Manifest V3 extension from JSON.
    pub fn install_mv3_extension(
        &self,
        manifest_json: &str,
        now_ms: u64,
    ) -> PlatformHubResult<ExtensionId> {
        let mut net = write_lock(&self.network, "network")?;
        net.install_mv3_extension_json(manifest_json, now_ms)
    }

    /// Grants mutable access to the `NetworkInterceptionPipeline` for advanced MV3/Shield setup
    /// (such as adding dynamic DNR rulesets or custom surrogates).
    pub fn with_network_mut<R>(
        &self,
        f: impl FnOnce(&mut NetworkInterceptionPipeline) -> PlatformHubResult<R>,
    ) -> PlatformHubResult<R> {
        let mut net = write_lock(&self.network, "network")?;
        f(&mut net)
    }

    /// Sets a per-domain Privacy Shield override (`Default`, `ShieldsDown`, or `Strict`).
    pub fn set_domain_shield_override(
        &self,
        host: &str,
        mode: DomainShieldOverride,
    ) -> PlatformHubResult<()> {
        let mut net = write_lock(&self.network, "network")?;
        net.set_domain_override(host, mode);
        Ok(())
    }

    /// Intercepts a subresource request through MV3 DNR + Privacy Shield.
    pub fn intercept_subresource(
        &self,
        req: &SubresourceRequest,
    ) -> PlatformHubResult<SubresourceInterceptionResult> {
        let mut net = write_lock(&self.network, "network")?;
        net.intercept_subresource(req)
    }

    /// Evaluates a main-frame or subframe navigation end-to-end:
    /// 1. Runs MV3 DNR + Privacy Shield + Cosmetic Filters + Content-Script Planning + Faraday Profile.
    /// 2. If `req.record_in_history` is true and the navigation is an allowed main-frame navigation,
    ///    records the sanitized `final_url` in `FtsHistoryIndex` and `BookmarkCrdtSync`.
    pub fn evaluate_navigation(
        &self,
        req: &NavigationRequest,
    ) -> PlatformHubResult<NavigationDecision> {
        let decision = {
            let mut net = write_lock(&self.network, "network")?;
            net.evaluate_navigation(
                req.request_id,
                req.tab_id,
                req.frame_id,
                req.parent_frame_id,
                &req.url,
                req.now_ms,
            )?
        };

        if req.record_in_history && decision.allowed && decision.is_main_frame {
            let mut storage = write_lock(&self.storage, "storage")?;
            let _ = storage.record_visit(
                &decision.final_url,
                &req.page_title,
                "",
                req.visit_type,
                req.now_ms,
            );
        }

        Ok(decision)
    }

    // ------------------------------------------------------------------------
    // Encrypted Vault + Autofill + TOTP + Omnibox FTS5 + CRDT Sync Workflows
    // ------------------------------------------------------------------------

    /// Initializes the encrypted credential vault with `master_password`.
    pub fn initialize_vault(
        &self,
        master_password: &str,
        now_ms: u64,
        deterministic_seed: Option<[u8; 32]>,
    ) -> PlatformHubResult<()> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.initialize_vault(master_password, now_ms, deterministic_seed)
    }

    /// Locks the credential vault, immediately zeroizing cryptographic keys.
    pub fn lock_vault(&self) -> PlatformHubResult<()> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.lock_vault()
    }

    /// Unlocks the credential vault with `master_password`.
    pub fn unlock_vault(&self, master_password: &str, now_ms: u64) -> PlatformHubResult<()> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.unlock_vault(master_password, now_ms)
    }

    /// Checks whether the vault auto-lock timeout has expired.
    pub fn check_vault_auto_lock(&self, now_ms: u64) -> PlatformHubResult<bool> {
        let mut storage = write_lock(&self.storage, "storage")?;
        Ok(storage.check_vault_auto_lock(now_ms))
    }

    /// Adds a password credential to the vault and syncs its encrypted envelope to CRDT.
    pub fn add_password_credential(
        &self,
        title: impl Into<String>,
        entry: PasswordEntry,
        tags: Vec<String>,
        now_ms: u64,
    ) -> PlatformHubResult<VaultEntryId> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.add_password_credential(title, entry, tags, now_ms)
    }

    /// Performs origin-aware autofill credential lookup with live TOTP code generation.
    pub fn autofill_for_origin(
        &self,
        page_url: &str,
        unix_secs: u64,
        now_ms: u64,
    ) -> PlatformHubResult<Vec<AutofillCandidate>> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.autofill_for_origin(page_url, unix_secs, now_ms)
    }

    /// Generates a live RFC 6238 TOTP code for a vault entry.
    pub fn generate_totp_for_entry(
        &self,
        id: VaultEntryId,
        unix_secs: u64,
        now_ms: u64,
    ) -> PlatformHubResult<(String, u64)> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.generate_totp_for_entry(id, unix_secs, now_ms)
    }

    /// Runs a security audit on the encrypted vault.
    pub fn audit_vault(
        &self,
        current_year: u16,
        current_month: u8,
        now_ms: u64,
    ) -> PlatformHubResult<VaultAuditReport> {
        let mut storage = write_lock(&self.storage, "storage")?;
        storage.audit_vault(current_year, current_month, now_ms)
    }

    /// Records a history visit into FTS5 + CRDT sync.
    pub fn record_visit(
        &self,
        url: &str,
        title: &str,
        description: &str,
        visit_type: VisitType,
        now_ms: u64,
    ) -> PlatformHubResult<Option<u64>> {
        let mut storage = write_lock(&self.storage, "storage")?;
        Ok(storage.record_visit(url, title, description, visit_type, now_ms))
    }

    /// Adds a bookmark into FTS5 + CRDT sync.
    pub fn add_bookmark(
        &self,
        parent_id: BookmarkId,
        title: impl Into<String>,
        url: impl Into<String>,
        tags: Vec<String>,
        now_ms: u64,
    ) -> PlatformHubResult<Option<BookmarkId>> {
        let mut storage = write_lock(&self.storage, "storage")?;
        Ok(storage.add_bookmark(parent_id, title, url, tags, now_ms))
    }

    /// Executes a sub-millisecond BM25F + frecency omnibox query enriched with bookmark
    /// and saved-credential indicators.
    pub fn query_omnibox(
        &self,
        input: &str,
        limit: Option<usize>,
        now_ms: u64,
    ) -> PlatformHubResult<OmniboxResult> {
        let mut storage = write_lock(&self.storage, "storage")?;
        Ok(storage.query_omnibox(input, limit, now_ms))
    }

    /// Executes an explicit FTS5 search query.
    pub fn search_fts(
        &self,
        query: &str,
        limit: usize,
        now_ms: u64,
    ) -> PlatformHubResult<Vec<SearchHit>> {
        let storage = read_lock(&self.storage, "storage")?;
        storage.search_fts(query, limit, now_ms)
    }

    /// Exports an incremental CRDT sync delta since `since_wall_ms`.
    pub fn export_sync_delta(&self, since_wall_ms: u64) -> PlatformHubResult<FullSyncDelta> {
        let storage = read_lock(&self.storage, "storage")?;
        Ok(storage.export_sync_delta(since_wall_ms))
    }

    /// Applies an incoming CRDT sync delta from another device.
    pub fn apply_sync_delta(
        &self,
        delta: &FullSyncDelta,
        now_ms: u64,
    ) -> PlatformHubResult<SyncPushPullReport> {
        let mut storage = write_lock(&self.storage, "storage")?;
        Ok(storage.apply_sync_delta(delta, now_ms))
    }

    /// Grants mutable access to `VaultSyncOmniboxCoordinator` for advanced operations.
    pub fn with_storage_mut<R>(
        &self,
        f: impl FnOnce(&mut VaultSyncOmniboxCoordinator) -> PlatformHubResult<R>,
    ) -> PlatformHubResult<R> {
        let mut storage = write_lock(&self.storage, "storage")?;
        f(&mut storage)
    }

    // ------------------------------------------------------------------------
    // In-Browser Multi-Page PDF Viewer Workflows
    // ------------------------------------------------------------------------

    /// Opens a PDF document in a new viewer session owned by `tab_id`.
    pub fn open_pdf_document(
        &self,
        tab_id: u64,
        source_url: impl Into<String>,
        pdf_bytes: &[u8],
    ) -> PlatformHubResult<PdfSessionId> {
        let mut pdf = write_lock(&self.pdf, "pdf")?;
        pdf.open_session(tab_id, source_url, pdf_bytes)
    }

    /// Renders a page from a PDF viewer session (using its LRU rasterization cache).
    pub fn render_pdf_page(
        &self,
        session_id: PdfSessionId,
        page_index: usize,
    ) -> PlatformHubResult<RenderedPage> {
        let mut pdf = write_lock(&self.pdf, "pdf")?;
        pdf.get_mut(session_id)?.render_page(page_index)
    }

    /// Searches all pages of a PDF viewer session for `query`.
    pub fn search_pdf(
        &self,
        session_id: PdfSessionId,
        query: &str,
        case_sensitive: bool,
    ) -> PlatformHubResult<Vec<TextSearchMatch>> {
        let mut pdf = write_lock(&self.pdf, "pdf")?;
        pdf.get_mut(session_id)?
            .search_document(query, case_sensitive)
    }

    /// Grants mutable access to a specific `PdfViewerSession` (for zoom, rotation,
    /// outline navigation, or text extraction).
    pub fn with_pdf_session_mut<R>(
        &self,
        session_id: PdfSessionId,
        f: impl FnOnce(&mut PdfViewerSession) -> PlatformHubResult<R>,
    ) -> PlatformHubResult<R> {
        let mut pdf = write_lock(&self.pdf, "pdf")?;
        let session = pdf.get_mut(session_id)?;
        f(session)
    }

    /// Closes a PDF viewer session.
    pub fn close_pdf_session(&self, session_id: PdfSessionId) -> PlatformHubResult<bool> {
        let mut pdf = write_lock(&self.pdf, "pdf")?;
        Ok(pdf.close_session(session_id))
    }

    // ------------------------------------------------------------------------
    // WebRTC + WebCodecs Media Call Workflows
    // ------------------------------------------------------------------------

    /// Creates a new WebRTC media call session from `WebRtcCallInit`.
    pub fn create_webrtc_call(&self, init: WebRtcCallInit) -> PlatformHubResult<CallSessionId> {
        let mut webrtc = write_lock(&self.webrtc, "webrtc")?;
        webrtc.create_call(init)
    }

    /// Grants mutable access to a `WebRtcCallSession` for SDP, ICE, STUN, RTP,
    /// WebCodecs decoding, and A/V lip-sync evaluation.
    pub fn with_webrtc_call_mut<R>(
        &self,
        call_id: CallSessionId,
        f: impl FnOnce(&mut WebRtcCallSession) -> PlatformHubResult<R>,
    ) -> PlatformHubResult<R> {
        let mut webrtc = write_lock(&self.webrtc, "webrtc")?;
        let call = webrtc.get_mut(call_id)?;
        f(call)
    }

    /// Closes a WebRTC call session.
    pub fn close_webrtc_call(&self, call_id: CallSessionId) -> PlatformHubResult<bool> {
        let mut webrtc = write_lock(&self.webrtc, "webrtc")?;
        Ok(webrtc.close_call(call_id))
    }

    // ------------------------------------------------------------------------
    // Rich-Text Editor + HTML5 Form Validation Workflows
    // ------------------------------------------------------------------------

    /// Creates a new rich-text editor & form session for `(tab_id, frame_id)`.
    pub fn create_editor_session(
        &self,
        tab_id: u64,
        frame_id: u64,
    ) -> PlatformHubResult<EditorSessionId> {
        let mut editor = write_lock(&self.editor, "editor")?;
        editor.create_session(tab_id, frame_id)
    }

    /// Creates a new rich-text editor & form session wrapping an existing `DomTree`.
    pub fn create_editor_session_from_tree(
        &self,
        tab_id: u64,
        frame_id: u64,
        tree: DomTree,
    ) -> PlatformHubResult<EditorSessionId> {
        let mut editor = write_lock(&self.editor, "editor")?;
        editor.create_session_from_tree(tab_id, frame_id, tree)
    }

    /// Grants mutable access to a `RichEditFormSession`.
    pub fn with_editor_session_mut<R>(
        &self,
        session_id: EditorSessionId,
        f: impl FnOnce(&mut RichEditFormSession) -> PlatformHubResult<R>,
    ) -> PlatformHubResult<R> {
        let mut editor = write_lock(&self.editor, "editor")?;
        let session = editor.get_mut(session_id)?;
        f(session)
    }

    /// Closes an editor session.
    pub fn close_editor_session(&self, session_id: EditorSessionId) -> PlatformHubResult<bool> {
        let mut editor = write_lock(&self.editor, "editor")?;
        Ok(editor.close_session(session_id))
    }

    // ------------------------------------------------------------------------
    // GPU Atlas + Frame RenderGraph Workflows
    // ------------------------------------------------------------------------

    /// Begins a new compositor frame across the GPU glyph cache and RGBA8 image atlas.
    pub fn begin_gpu_frame(&self, frame: FrameIndex) -> PlatformHubResult<()> {
        let mut gpu = write_lock(&self.gpu, "gpu")?;
        gpu.begin_frame(frame);
        Ok(())
    }

    /// Uploads a rasterized glyph into the GPU glyph cache.
    pub fn insert_gpu_glyph(
        &self,
        key: GlyphAtlasKey,
        raster: GlyphRasterInput<'_>,
    ) -> PlatformHubResult<CachedGlyph> {
        let mut gpu = write_lock(&self.gpu, "gpu")?;
        gpu.insert_glyph(key, raster)
    }

    /// Uploads an RGBA8 UI icon/sprite into the GPU image atlas.
    pub fn upload_gpu_sprite(
        &self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> PlatformHubResult<AtlasRegion> {
        let mut gpu = write_lock(&self.gpu, "gpu")?;
        gpu.upload_image_sprite(width, height, rgba_pixels)
    }

    /// Compiles the standard Nirvana browser frame render graph for the given viewport.
    pub fn compile_gpu_frame_graph(
        &self,
        viewport_width: u32,
        viewport_height: u32,
        has_atlas_uploads: bool,
    ) -> PlatformHubResult<(CompiledRenderGraph, RenderGraphCompileSummary)> {
        let mut gpu = write_lock(&self.gpu, "gpu")?;
        gpu.compile_standard_frame_graph(viewport_width, viewport_height, has_atlas_uploads)
    }

    /// Returns a live GPU VRAM & atlas telemetry snapshot.
    pub fn gpu_telemetry(&self) -> PlatformHubResult<GpuAtlasTelemetrySnapshot> {
        let gpu = read_lock(&self.gpu, "gpu")?;
        Ok(gpu.telemetry_snapshot())
    }

    // ------------------------------------------------------------------------
    // Tab Lifecycle, Cross-Subsystem Memory Pressure & Health Diagnostics
    // ------------------------------------------------------------------------

    /// Tears down all cross-subsystem state associated with `tab_id` when a tab closes:
    /// MV3 ports & DNR allowlists, PDF sessions, WebRTC calls, and editor sessions.
    pub fn on_tab_closed(&self, tab_id: u64, now_ms: u64) -> PlatformHubResult<(usize, usize, usize)> {
        {
            let mut net = write_lock(&self.network, "network")?;
            net.on_tab_closed(tab_id, now_ms);
        }
        let pdf_closed = {
            let mut pdf = write_lock(&self.pdf, "pdf")?;
            pdf.close_sessions_for_tab(tab_id)
        };
        let calls_closed = {
            let mut webrtc = write_lock(&self.webrtc, "webrtc")?;
            webrtc.close_calls_for_tab(tab_id)
        };
        let editors_closed = {
            let mut editor = write_lock(&self.editor, "editor")?;
            editor.close_sessions_for_tab(tab_id)
        };
        Ok((pdf_closed, calls_closed, editors_closed))
    }

    /// Executes coordinated memory-pressure reclamation across ALL subsystems following
    /// the canonical lock order:
    /// 1. Network: bounce-tracking purge + audit ring trimming
    /// 2. Storage: CRDT tombstone compaction + vault auto-lock check (or immediate lock on Critical)
    /// 3. PDF: LRU rasterization cache eviction according to pressure level
    /// 4. GPU: fragmentation compaction across all 4 glyph pools + RGBA8 image atlas
    pub fn handle_memory_pressure(
        &self,
        level: PressureLevel,
        now_ms: u64,
    ) -> PlatformHubResult<PressureReclaimReport> {
        let policy = self.config.memory_pressure_policy;

        // 1. Network maintenance
        let (bounce_sites_purged, audit_entries_trimmed) = {
            let mut net = write_lock(&self.network, "network")?;
            let purge = net.run_bounce_purge(now_ms);
            let trimmed = match level {
                PressureLevel::Normal => 0,
                PressureLevel::Moderate => net.trim_audit_log(policy.audit_pressure_cap * 2),
                PressureLevel::High => net.trim_audit_log(policy.audit_pressure_cap),
                PressureLevel::Critical => net.trim_audit_log(32),
            };
            (purge.purged_sites.len(), trimmed)
        };

        // 2. Storage maintenance (CRDT compaction + vault auto-lock)
        let (crdt_tombstones_compacted, vault_auto_locked) = {
            let mut storage = write_lock(&self.storage, "storage")?;
            let compacted = storage.compact_safe_tombstones();
            let locked = if level == PressureLevel::Critical {
                let _ = storage.lock_vault();
                storage.vault_state() == Some(VaultState::Locked)
            } else {
                storage.check_vault_auto_lock(now_ms)
            };
            (compacted, locked)
        };

        // 3. PDF rasterization cache eviction
        let (pdf_tiles_evicted, pdf_bytes_freed) = {
            let mut pdf = write_lock(&self.pdf, "pdf")?;
            let budget = self.config.pdf_cache_budget_bytes;
            let target = match level {
                PressureLevel::Normal => budget,
                PressureLevel::Moderate => {
                    ((budget as f64) * policy.pdf_moderate_retain_fraction) as usize
                }
                PressureLevel::High => ((budget as f64) * policy.pdf_high_retain_fraction) as usize,
                PressureLevel::Critical => 0,
            };
            pdf.reclaim_to_budget(target)
        };

        // 4. GPU atlas compaction
        let gpu_pages_compacted = {
            let mut gpu = write_lock(&self.gpu, "gpu")?;
            let min_frag = match level {
                PressureLevel::Normal => 0.5,
                PressureLevel::Moderate => policy.gpu_compact_min_frag,
                PressureLevel::High => 0.15,
                PressureLevel::Critical => 0.05,
            };
            gpu.compact_all_atlases(min_frag)?
        };

        Ok(PressureReclaimReport {
            requested_level: level,
            pdf_tiles_evicted,
            pdf_bytes_freed,
            gpu_pages_compacted,
            bounce_sites_purged,
            crdt_tombstones_compacted,
            audit_entries_trimmed,
            vault_auto_locked,
        })
    }

    /// Collects a full cross-subsystem `PlatformHealthReport` following canonical read-lock order.
    pub fn health_report(&self, now_ms: u64) -> PlatformHubResult<PlatformHealthReport> {
        let network_stats = read_lock(&self.network, "network")?.stats();

        let (
            vault_state,
            vault_entry_count,
            fts_stats,
            crdt_summary,
            total_omnibox_queries,
            total_autofill_lookups,
            total_sync_merges,
        ) = {
            let st = read_lock(&self.storage, "storage")?;
            (
                st.vault_state(),
                st.vault_entry_count(),
                st.fts_stats(),
                st.sync_summary(),
                st.total_omnibox_queries(),
                st.total_autofill_lookups(),
                st.total_sync_merges(),
            )
        };

        let (active_pdf_sessions, pdf_cache_bytes) = {
            let pdf = read_lock(&self.pdf, "pdf")?;
            (pdf.len(), pdf.total_cached_bytes())
        };

        let active_webrtc_calls = read_lock(&self.webrtc, "webrtc")?.len();
        let active_editor_sessions = read_lock(&self.editor, "editor")?.len();
        let gpu_telemetry = read_lock(&self.gpu, "gpu")?.telemetry_snapshot();

        let mut warnings = Vec::new();
        if gpu_telemetry.pressure_level >= PressureLevel::High {
            warnings.push(format!(
                "GPU VRAM utilization high: {:.1}% ({}/{})",
                gpu_telemetry.vram_utilization_ratio * 100.0,
                gpu_telemetry.total_vram_bytes,
                gpu_telemetry.total_vram_budget_bytes
            ));
        }
        if pdf_cache_bytes > self.config.pdf_cache_budget_bytes {
            warnings.push(format!(
                "PDF cache bytes ({pdf_cache_bytes}) exceed configured budget ({})",
                self.config.pdf_cache_budget_bytes
            ));
        }
        if network_stats.mv3_telemetry.security_audit_violations > 0 {
            warnings.push(format!(
                "MV3 isolated-world security violations recorded: {}",
                network_stats.mv3_telemetry.security_audit_violations
            ));
        }

        let overall_status = if gpu_telemetry.pressure_level == PressureLevel::Critical {
            SubsystemHealthStatus::Critical
        } else if !warnings.is_empty() {
            SubsystemHealthStatus::Degraded
        } else if vault_state == Some(VaultState::Locked) {
            SubsystemHealthStatus::Locked
        } else {
            SubsystemHealthStatus::Healthy
        };

        Ok(PlatformHealthReport {
            profile_id: self.config.profile_id,
            profile_name: self.config.profile_name.clone(),
            incognito: self.config.incognito,
            timestamp_ms: now_ms,
            overall_status,
            network_stats,
            vault_state,
            vault_entry_count,
            fts_stats,
            crdt_summary,
            total_omnibox_queries,
            total_autofill_lookups,
            total_sync_merges,
            active_pdf_sessions,
            pdf_cache_bytes,
            pdf_cache_budget_bytes: self.config.pdf_cache_budget_bytes,
            active_webrtc_calls,
            active_editor_sessions,
            gpu_telemetry,
            warnings,
        })
    }

    /// Exports the live cross-subsystem `PlatformHealthReport` directly as RFC 8259 JSON.
    pub fn export_health_json(&self, now_ms: u64) -> PlatformHubResult<String> {
        Ok(self.health_report(now_ms)?.to_json())
    }
}

// ============================================================================
// Section 11: Multi-Profile Manager & Cross-Profile Isolation
// ============================================================================

/// Lightweight summary of a managed browser profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSummary {
    pub profile_id: ProfileId,
    pub profile_name: String,
    pub incognito: bool,
    pub is_active: bool,
    pub vault_state: Option<VaultState>,
    pub vault_entries: usize,
    pub history_entries: usize,
    pub bookmark_entries: usize,
    pub active_pdf_sessions: usize,
    pub active_webrtc_calls: usize,
    pub active_editor_sessions: usize,
}

/// Report returned when switching the active browser profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSwitchReport {
    pub previous_profile_id: Option<ProfileId>,
    pub active_profile_id: ProfileId,
    pub previous_vault_locked: bool,
}

/// Aggregated memory-pressure reclamation report across all managed profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetPressureReport {
    pub level: PressureLevel,
    pub profiles_processed: usize,
    pub total_pdf_tiles_evicted: usize,
    pub total_pdf_bytes_freed: usize,
    pub total_gpu_pages_compacted: usize,
    pub total_bounce_sites_purged: usize,
    pub total_crdt_tombstones_compacted: usize,
    pub total_audit_entries_trimmed: usize,
    pub vaults_locked: usize,
}

/// Manages multiple isolated `PlatformServicesHub` browser profiles (standard,
/// work, mobile-strict, and ephemeral incognito) with optional auto-locking on
/// profile switch and fleet-wide memory-pressure & health orchestration.
#[derive(Debug)]
pub struct ProfileManager {
    profiles: BTreeMap<ProfileId, PlatformServicesHub>,
    active_profile_id: Option<ProfileId>,
    next_profile_id: u64,
    lock_vault_on_switch: bool,
}

impl Default for ProfileManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProfileManager {
    /// Creates an empty `ProfileManager`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profiles: BTreeMap::new(),
            active_profile_id: None,
            next_profile_id: 1,
            lock_vault_on_switch: true,
        }
    }

    /// Configures whether switching away from a profile automatically locks its vault.
    pub fn set_lock_vault_on_switch(&mut self, lock_on_switch: bool) {
        self.lock_vault_on_switch = lock_on_switch;
    }

    /// Creates and registers a new profile using `config` (assigning a unique `ProfileId`
    /// if the requested ID is already taken).
    pub fn create_profile(&mut self, mut config: BrowserProfileConfig) -> PlatformHubResult<ProfileId> {
        if config.profile_id.0 == 0 || self.profiles.contains_key(&config.profile_id) {
            while self.profiles.contains_key(&ProfileId(self.next_profile_id)) {
                self.next_profile_id = self.next_profile_id.saturating_add(1);
            }
            config.profile_id = ProfileId(self.next_profile_id);
            self.next_profile_id = self.next_profile_id.saturating_add(1);
        } else if config.profile_id.0 >= self.next_profile_id {
            self.next_profile_id = config.profile_id.0.saturating_add(1);
        }

        let id = config.profile_id;
        let hub = PlatformServicesHub::new(config)?;
        self.profiles.insert(id, hub);
        if self.active_profile_id.is_none() {
            self.active_profile_id = Some(id);
        }
        Ok(id)
    }

    /// Creates and registers an ephemeral incognito profile.
    pub fn create_incognito_profile(&mut self) -> PlatformHubResult<ProfileId> {
        let id = ProfileId(self.next_profile_id);
        self.create_profile(BrowserProfileConfig::incognito(id))
    }

    /// Returns the currently active `ProfileId`, if any.
    #[must_use]
    pub const fn active_profile_id(&self) -> Option<ProfileId> {
        self.active_profile_id
    }

    /// Returns a reference to the active `PlatformServicesHub`, if any.
    #[must_use]
    pub fn active_hub(&self) -> Option<&PlatformServicesHub> {
        self.active_profile_id
            .and_then(|id| self.profiles.get(&id))
    }

    /// Returns a reference to a specific profile's `PlatformServicesHub`.
    pub fn get_profile(&self, id: ProfileId) -> PlatformHubResult<&PlatformServicesHub> {
        self.profiles.get(&id).ok_or_else(|| {
            PlatformHubError::InvalidArgument(format!("profile {id} not found"))
        })
    }

    /// Switches the active profile to `target_id`, optionally locking the previous
    /// profile's credential vault for cross-profile security hygiene.
    pub fn switch_active_profile(
        &mut self,
        target_id: ProfileId,
    ) -> PlatformHubResult<ProfileSwitchReport> {
        if !self.profiles.contains_key(&target_id) {
            return Err(PlatformHubError::InvalidArgument(format!(
                "cannot switch to unknown profile {target_id}"
            )));
        }
        let previous_id = self.active_profile_id;
        let mut previous_vault_locked = false;

        if self.lock_vault_on_switch
            && let Some(prev) = previous_id
            && prev != target_id
            && let Some(prev_hub) = self.profiles.get(&prev)
            && prev_hub.lock_vault().is_ok()
        {
            previous_vault_locked = true;
        }

        self.active_profile_id = Some(target_id);
        Ok(ProfileSwitchReport {
            previous_profile_id: previous_id,
            active_profile_id: target_id,
            previous_vault_locked,
        })
    }

    /// Closes and removes a profile, locking its vault before dropping all in-memory state.
    pub fn close_profile(&mut self, id: ProfileId) -> PlatformHubResult<bool> {
        if let Some(hub) = self.profiles.remove(&id) {
            let _ = hub.lock_vault();
            if self.active_profile_id == Some(id) {
                self.active_profile_id = self.profiles.keys().next().copied();
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Closes all ephemeral incognito profiles immediately.
    pub fn close_all_incognito_profiles(&mut self) -> usize {
        let incog_ids: Vec<ProfileId> = self
            .profiles
            .iter()
            .filter(|(_, hub)| hub.config().incognito)
            .map(|(id, _)| *id)
            .collect();
        let count = incog_ids.len();
        for id in incog_ids {
            let _ = self.close_profile(id);
        }
        count
    }

    /// Broadcasts a shared EasyList / uBO filter list across every managed profile.
    pub fn broadcast_filter_list(&self, list_text: &str) -> PlatformHubResult<(usize, usize)> {
        let mut total_net = 0usize;
        let mut total_cos = 0usize;
        for hub in self.profiles.values() {
            let (n, c) = hub.load_filter_list(list_text)?;
            total_net = total_net.saturating_add(n);
            total_cos = total_cos.saturating_add(c);
        }
        Ok((total_net, total_cos))
    }

    /// Broadcasts a memory-pressure reclamation event across all managed profiles.
    pub fn broadcast_memory_pressure(
        &self,
        level: PressureLevel,
        now_ms: u64,
    ) -> PlatformHubResult<FleetPressureReport> {
        let mut report = FleetPressureReport {
            level,
            profiles_processed: 0,
            total_pdf_tiles_evicted: 0,
            total_pdf_bytes_freed: 0,
            total_gpu_pages_compacted: 0,
            total_bounce_sites_purged: 0,
            total_crdt_tombstones_compacted: 0,
            total_audit_entries_trimmed: 0,
            vaults_locked: 0,
        };
        for hub in self.profiles.values() {
            let r = hub.handle_memory_pressure(level, now_ms)?;
            report.profiles_processed = report.profiles_processed.saturating_add(1);
            report.total_pdf_tiles_evicted =
                report.total_pdf_tiles_evicted.saturating_add(r.pdf_tiles_evicted);
            report.total_pdf_bytes_freed =
                report.total_pdf_bytes_freed.saturating_add(r.pdf_bytes_freed);
            report.total_gpu_pages_compacted = report
                .total_gpu_pages_compacted
                .saturating_add(r.gpu_pages_compacted);
            report.total_bounce_sites_purged = report
                .total_bounce_sites_purged
                .saturating_add(r.bounce_sites_purged);
            report.total_crdt_tombstones_compacted = report
                .total_crdt_tombstones_compacted
                .saturating_add(r.crdt_tombstones_compacted);
            report.total_audit_entries_trimmed = report
                .total_audit_entries_trimmed
                .saturating_add(r.audit_entries_trimmed);
            if r.vault_auto_locked {
                report.vaults_locked = report.vaults_locked.saturating_add(1);
            }
        }
        Ok(report)
    }

    /// Returns lightweight summaries for all managed profiles.
    pub fn list_profile_summaries(&self, now_ms: u64) -> PlatformHubResult<Vec<ProfileSummary>> {
        let mut out = Vec::with_capacity(self.profiles.len());
        for (&id, hub) in &self.profiles {
            let health = hub.health_report(now_ms)?;
            out.push(ProfileSummary {
                profile_id: id,
                profile_name: health.profile_name,
                incognito: health.incognito,
                is_active: self.active_profile_id == Some(id),
                vault_state: health.vault_state,
                vault_entries: health.vault_entry_count,
                history_entries: health.fts_stats.history_entries,
                bookmark_entries: health.fts_stats.bookmark_entries,
                active_pdf_sessions: health.active_pdf_sessions,
                active_webrtc_calls: health.active_webrtc_calls,
                active_editor_sessions: health.active_editor_sessions,
            });
        }
        Ok(out)
    }

    /// Exports a fleet-wide JSON health array covering all managed profiles.
    pub fn export_fleet_health_json(&self, now_ms: u64) -> PlatformHubResult<String> {
        let mut out = String::from("{\"profiles\":[");
        for (idx, hub) in self.profiles.values().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&hub.export_health_json(now_ms)?);
        }
        out.push_str("]}");
        Ok(out)
    }

    /// Returns the number of managed profiles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Returns true if no profiles are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

// ============================================================================
// Section 12: Cross-Subsystem Site Data Sanitizer & Origin Privacy Audit
// ============================================================================

/// Scope selector for "Clear Browsing Data" and per-site privacy sanitization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteDataClearScope {
    /// Optional domain filter (if `None`, applies across all origins).
    pub domain: Option<String>,
    /// Optional inclusive history timestamp range `(start_ms, end_ms)`.
    pub time_range_ms: Option<(u64, u64)>,
    /// Clear matching FTS5 browsing history entries.
    pub clear_history: bool,
    /// Clear network interception audit records.
    pub clear_network_audit: bool,
    /// Reset domain-level Privacy Shield override back to `Default`.
    pub reset_domain_shield_override: bool,
    /// Execute a Privacy Shield bounce-tracking purge cycle.
    pub purge_bounce_trackers: bool,
    /// Evict all cached PDF page bitmaps.
    pub clear_pdf_cache: bool,
    /// Lock the encrypted credential vault immediately.
    pub lock_vault: bool,
}

impl SiteDataClearScope {
    /// Preset for clearing all browsing traces for a single domain.
    #[must_use]
    pub fn for_domain(domain: impl Into<String>) -> Self {
        Self {
            domain: Some(domain.into()),
            time_range_ms: None,
            clear_history: true,
            clear_network_audit: false,
            reset_domain_shield_override: true,
            purge_bounce_trackers: true,
            clear_pdf_cache: false,
            lock_vault: false,
        }
    }

    /// Preset for clearing all ephemeral caches and history within `[start_ms, end_ms]`.
    #[must_use]
    pub fn for_time_range(start_ms: u64, end_ms: u64) -> Self {
        Self {
            domain: None,
            time_range_ms: Some((start_ms, end_ms)),
            clear_history: true,
            clear_network_audit: true,
            reset_domain_shield_override: false,
            purge_bounce_trackers: true,
            clear_pdf_cache: true,
            lock_vault: false,
        }
    }

    /// Preset for a complete panic/privacy wipe across all non-vault transient state
    /// plus immediate vault locking.
    #[must_use]
    pub fn full_privacy_sanitize() -> Self {
        Self {
            domain: None,
            time_range_ms: Some((0, u64::MAX)),
            clear_history: true,
            clear_network_audit: true,
            reset_domain_shield_override: false,
            purge_bounce_trackers: true,
            clear_pdf_cache: true,
            lock_vault: true,
        }
    }
}

/// Report returned by `PlatformServicesHub::clear_site_data`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteDataClearReport {
    pub history_entries_deleted: usize,
    pub audit_entries_cleared: usize,
    pub bounce_sites_purged: usize,
    pub pdf_tiles_evicted: usize,
    pub pdf_bytes_freed: usize,
    pub vault_locked: bool,
}

/// Complete privacy & security posture audit for a single origin/URL.
#[derive(Debug, Clone)]
pub struct OriginPrivacyAudit {
    pub origin: OriginKey,
    pub is_secure_transport: bool,
    pub shield_override: DomainShieldOverride,
    pub faraday_profile: FaradayProfileSummary,
    pub cosmetic_hiding_rule_count: usize,
    pub cosmetic_scriptlet_count: usize,
    pub has_saved_credentials: bool,
    pub is_bookmarked: bool,
    pub recent_blocked_requests_for_host: usize,
}

impl PlatformServicesHub {
    /// Executes a coordinated site-data / browsing-history sanitization across
    /// network, storage, and PDF subsystems following canonical lock ordering.
    pub fn clear_site_data(
        &self,
        scope: &SiteDataClearScope,
        now_ms: u64,
    ) -> PlatformHubResult<SiteDataClearReport> {
        // 1. Network subsystem
        let (audit_entries_cleared, bounce_sites_purged) = {
            let mut net = write_lock(&self.network, "network")?;
            if scope.reset_domain_shield_override
                && let Some(ref dom) = scope.domain
            {
                net.set_domain_override(dom, DomainShieldOverride::Default);
            }
            let cleared = if scope.clear_network_audit {
                net.trim_audit_log(0)
            } else {
                0
            };
            let purged = if scope.purge_bounce_trackers {
                net.run_bounce_purge(now_ms).purged_sites.len()
            } else {
                0
            };
            (cleared, purged)
        };

        // 2. Storage subsystem
        let (history_entries_deleted, vault_locked) = {
            let mut storage = write_lock(&self.storage, "storage")?;
            let mut deleted = 0usize;
            if scope.clear_history {
                if let Some(ref dom) = scope.domain {
                    deleted = deleted.saturating_add(storage.delete_history_for_domain(dom));
                } else if let Some((start_ms, end_ms)) = scope.time_range_ms {
                    deleted = deleted.saturating_add(storage.fts.delete_history_range(start_ms, end_ms));
                }
            }
            let locked = if scope.lock_vault {
                let _ = storage.lock_vault();
                storage.vault_state() == Some(VaultState::Locked)
            } else {
                false
            };
            (deleted, locked)
        };

        // 3. PDF cache
        let (pdf_tiles_evicted, pdf_bytes_freed) = if scope.clear_pdf_cache {
            let mut pdf = write_lock(&self.pdf, "pdf")?;
            pdf.reclaim_to_budget(0)
        } else {
            (0, 0)
        };

        Ok(SiteDataClearReport {
            history_entries_deleted,
            audit_entries_cleared,
            bounce_sites_purged,
            pdf_tiles_evicted,
            pdf_bytes_freed,
            vault_locked,
        })
    }

    /// Computes a real-time privacy & security posture audit for `page_url`
    /// combining Privacy Shield, Faraday fingerprinting, network audit history,
    /// bookmarks, and saved-credential host badges.
    pub fn audit_origin_privacy(&self, page_url: &str) -> PlatformHubResult<OriginPrivacyAudit> {
        let origin = OriginKey::from_url(page_url);
        let host = origin.host.clone();

        let (shield_override, faraday_profile, cosmetic_hiding_rule_count, cosmetic_scriptlet_count, recent_blocked) = {
            let net = read_lock(&self.network, "network")?;
            let ov = net.domain_override(&host);
            let fp = net.build_faraday_profile(origin.as_str());
            let cos = net.shield.cosmetic_bundle_for_page(page_url);
            let blocked_count = net
                .recent_audit_records()
                .iter()
                .filter(|r| {
                    (r.action_label == "block_dnr"
                        || r.action_label == "block_shield"
                        || r.action_label == "serve_surrogate")
                        && r.original_url.to_ascii_lowercase().contains(&host)
                })
                .count();
            (
                ov,
                fp,
                cos.hiding_selectors.len(),
                cos.scriptlets.len(),
                blocked_count,
            )
        };

        let (has_saved_credentials, is_bookmarked) = {
            let st = read_lock(&self.storage, "storage")?;
            let norm = normalize_url_for_index(page_url);
            (
                !host.is_empty() && st.saved_credential_hosts.contains(&host),
                st.bookmarked_urls.contains(&norm),
            )
        };

        Ok(OriginPrivacyAudit {
            is_secure_transport: origin.is_secure_scheme(),
            origin,
            shield_override,
            faraday_profile,
            cosmetic_hiding_rule_count,
            cosmetic_scriptlet_count,
            has_saved_credentials,
            is_bookmarked,
            recent_blocked_requests_for_host: recent_blocked,
        })
    }
}

// ============================================================================
// Section 13: Omnibox Intent Classifier, Tab Activity Tracker & Event Bus
// ============================================================================

/// Classified user intent for raw omnibox / address-bar input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmniboxInputIntent {
    /// Direct navigation to an explicit or normalized HTTP(S) URL.
    NavigateUrl(String),
    /// Internal browser chrome page (`nirvana://settings`, `about:blank`, etc.).
    InternalPage(String),
    /// Web search query dispatched to the configured search engine template.
    SearchQuery {
        query: String,
        search_url: String,
    },
}

/// Complete omnibox action plan combining classified intent and ranked FTS5 suggestions.
#[derive(Debug, Clone, PartialEq)]
pub struct OmniboxNavigationPlan {
    pub raw_input: String,
    pub intent: OmniboxInputIntent,
    pub omnibox_result: OmniboxResult,
}

/// Classifies raw address-bar text into a direct URL, internal browser page,
/// or default search query using percent-encoding for query safety.
#[must_use]
pub fn classify_omnibox_input(raw_input: &str, search_url_template: &str) -> OmniboxInputIntent {
    let trimmed = raw_input.trim();
    if trimmed.is_empty() {
        return OmniboxInputIntent::InternalPage("nirvana://newtab".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("nirvana://") || lower.starts_with("about:") {
        return OmniboxInputIntent::InternalPage(trimmed.to_string());
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return OmniboxInputIntent::NavigateUrl(trimmed.to_string());
    }

    // Heuristic: single token containing a dot (and no spaces) with a valid TLD-like suffix
    // or localhost[:port] is treated as a direct HTTPS navigation.
    let has_whitespace = trimmed.chars().any(char::is_whitespace);
    if !has_whitespace {
        if lower == "localhost" || lower.starts_with("localhost:") || lower.starts_with("localhost/")
        {
            return OmniboxInputIntent::NavigateUrl(format!("http://{trimmed}"));
        }
        if let Some((host_part, _rest)) = trimmed.split_once('/').or(Some((trimmed, "")))
            && let Some((_, tld)) = host_part.rsplit_once('.')
            && tld.len() >= 2
            && tld.len() <= 24
            && tld.chars().all(|c| c.is_ascii_alphabetic())
            && !host_part.starts_with('.')
        {
            return OmniboxInputIntent::NavigateUrl(format!("https://{trimmed}"));
        }
    }

    let encoded = percent_encode_query(trimmed);
    let search_url = if search_url_template.contains("{query}") {
        search_url_template.replace("{query}", &encoded)
    } else {
        format!("{search_url_template}{encoded}")
    };
    OmniboxInputIntent::SearchQuery {
        query: trimmed.to_string(),
        search_url,
    }
}

/// RFC 3986 query-component percent encoder for safe omnibox search URL construction.
fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                out.push_str(&format!("%{other:02X}"));
            }
        }
    }
    out
}

/// Per-tab cross-subsystem resource and security telemetry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TabResourceUsage {
    pub tab_id: u64,
    pub last_url: String,
    pub navigation_count: u64,
    pub subresources_intercepted: u64,
    pub trackers_blocked: u64,
    pub params_stripped: u64,
    pub open_pdf_sessions: usize,
    pub active_webrtc_calls: usize,
    pub active_editor_sessions: usize,
    pub last_activity_ms: u64,
}

/// Structured event categories emitted by `HubEventBus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubEventKind {
    NavigationAllowed,
    NavigationBlocked,
    SubresourceBlocked,
    VaultUnlocked,
    VaultLocked,
    SyncDeltaApplied,
    PdfOpened,
    WebRtcCallCreated,
    FormSubmitted,
    MemoryPressureReclaimed,
    SiteDataCleared,
}

impl HubEventKind {
    /// Short lowercase event type string for JSON serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NavigationAllowed => "navigation_allowed",
            Self::NavigationBlocked => "navigation_blocked",
            Self::SubresourceBlocked => "subresource_blocked",
            Self::VaultUnlocked => "vault_unlocked",
            Self::VaultLocked => "vault_locked",
            Self::SyncDeltaApplied => "sync_delta_applied",
            Self::PdfOpened => "pdf_opened",
            Self::WebRtcCallCreated => "webrtc_call_created",
            Self::FormSubmitted => "form_submitted",
            Self::MemoryPressureReclaimed => "memory_pressure_reclaimed",
            Self::SiteDataCleared => "site_data_cleared",
        }
    }
}

/// Timestamped structured telemetry event recorded in `HubEventBus`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubEvent {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub tab_id: Option<u64>,
    pub kind: HubEventKind,
    pub detail: String,
}

/// Bounded ring-buffer event bus for UI/DevTools observers with deterministic JSON export.
#[derive(Debug, Clone)]
pub struct HubEventBus {
    ring: AuditRingBuffer<HubEvent>,
    next_seq: u64,
}

impl HubEventBus {
    /// Creates a new `HubEventBus` retaining up to `capacity` recent events.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            ring: AuditRingBuffer::new(capacity),
            next_seq: 1,
        }
    }

    /// Emits a new structured event into the ring buffer and returns its sequence number.
    pub fn emit(
        &mut self,
        timestamp_ms: u64,
        tab_id: Option<u64>,
        kind: HubEventKind,
        detail: impl Into<String>,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.ring.push(HubEvent {
            seq,
            timestamp_ms,
            tab_id,
            kind,
            detail: detail.into(),
        });
        seq
    }

    /// Returns all currently retained events in chronological order.
    #[must_use]
    pub fn events(&self) -> Vec<HubEvent> {
        self.ring.iter().cloned().collect()
    }

    /// Returns retained events filtered to a specific `tab_id`.
    #[must_use]
    pub fn events_for_tab(&self, tab_id: u64) -> Vec<HubEvent> {
        self.ring
            .iter()
            .filter(|e| e.tab_id == Some(tab_id))
            .cloned()
            .collect()
    }

    /// Returns retained events matching `kind`.
    #[must_use]
    pub fn events_of_kind(&self, kind: HubEventKind) -> Vec<HubEvent> {
        self.ring
            .iter()
            .filter(|e| e.kind == kind)
            .cloned()
            .collect()
    }

    /// Returns the number of retained events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// Returns true if no events are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Exports retained events as a deterministic RFC 8259 JSON array.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::from("[");
        for (idx, ev) in self.ring.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"seq\":{},\"timestamp_ms\":{},\"tab_id\":",
                ev.seq, ev.timestamp_ms
            ));
            match ev.tab_id {
                Some(t) => out.push_str(&t.to_string()),
                None => out.push_str("null"),
            }
            out.push_str(",\"kind\":");
            push_json_escaped(&mut out, ev.kind.as_str());
            out.push_str(",\"detail\":");
            push_json_escaped(&mut out, &ev.detail);
            out.push('}');
        }
        out.push(']');
        out
    }
}

impl PlatformServicesHub {
    /// Plans an omnibox action by classifying raw input and querying FTS5 + Vault badges.
    pub fn plan_omnibox_navigation(
        &self,
        raw_input: &str,
        search_url_template: &str,
        limit: Option<usize>,
        now_ms: u64,
    ) -> PlatformHubResult<OmniboxNavigationPlan> {
        let intent = classify_omnibox_input(raw_input, search_url_template);
        let omnibox_result = self.query_omnibox(raw_input, limit, now_ms)?;
        Ok(OmniboxNavigationPlan {
            raw_input: raw_input.to_string(),
            intent,
            omnibox_result,
        })
    }

    /// Computes live per-tab cross-subsystem resource usage across network audit,
    /// PDF sessions, WebRTC calls, and rich-text editor sessions.
    pub fn tab_resource_usage(&self, tab_id: u64) -> PlatformHubResult<TabResourceUsage> {
        let mut usage = TabResourceUsage {
            tab_id,
            ..TabResourceUsage::default()
        };

        {
            let net = read_lock(&self.network, "network")?;
            for rec in net.recent_audit_records() {
                if rec.tab_id != tab_id {
                    continue;
                }
                usage.last_activity_ms = usage.last_activity_ms.max(rec.timestamp_ms);
                usage.params_stripped = usage
                    .params_stripped
                    .saturating_add(rec.stripped_param_count as u64);
                if rec.resource_kind == ResourceKind::MainFrame {
                    usage.navigation_count = usage.navigation_count.saturating_add(1);
                    usage.last_url = rec.final_url.clone();
                } else {
                    usage.subresources_intercepted =
                        usage.subresources_intercepted.saturating_add(1);
                }
                if rec.action_label == "block_dnr"
                    || rec.action_label == "block_shield"
                    || rec.action_label == "serve_surrogate"
                {
                    usage.trackers_blocked = usage.trackers_blocked.saturating_add(1);
                }
            }
        }

        {
            let pdf = read_lock(&self.pdf, "pdf")?;
            usage.open_pdf_sessions = pdf
                .sessions
                .values()
                .filter(|s| s.tab_id == tab_id)
                .count();
        }

        {
            let webrtc = read_lock(&self.webrtc, "webrtc")?;
            usage.active_webrtc_calls = webrtc
                .calls
                .values()
                .filter(|c| c.tab_id == tab_id)
                .count();
        }

        {
            let editor = read_lock(&self.editor, "editor")?;
            usage.active_editor_sessions = editor
                .sessions
                .values()
                .filter(|e| e.tab_id == tab_id)
                .count();
        }

        Ok(usage)
    }
}

// ============================================================================
// Section 14: Origin Permissions, Site Engagement & Diagnostic Bundle Exporter
// ============================================================================

/// Browser capability permissions managed per-origin across WebRTC, Clipboard,
/// Autofill, Notifications, and Media subsystems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SitePermissionKind {
    Camera,
    Microphone,
    Geolocation,
    Notifications,
    ClipboardRead,
    ClipboardWrite,
    WebRtcLocalIps,
    AutofillCredentials,
    ProtectedMediaId,
}

impl SitePermissionKind {
    /// Canonical lowercase name for JSON export and policy storage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Camera => "camera",
            Self::Microphone => "microphone",
            Self::Geolocation => "geolocation",
            Self::Notifications => "notifications",
            Self::ClipboardRead => "clipboard-read",
            Self::ClipboardWrite => "clipboard-write",
            Self::WebRtcLocalIps => "webrtc-local-ips",
            Self::AutofillCredentials => "autofill-credentials",
            Self::ProtectedMediaId => "protected-media-id",
        }
    }

    /// Returns true if this permission requires a secure context (`https://` or `localhost`).
    #[must_use]
    pub const fn requires_secure_context(self) -> bool {
        matches!(
            self,
            Self::Camera
                | Self::Microphone
                | Self::Geolocation
                | Self::ClipboardRead
                | Self::ClipboardWrite
                | Self::AutofillCredentials
                | Self::ProtectedMediaId
        )
    }
}

/// Stored or evaluated permission decision for an origin + capability pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Prompt the user before granting access.
    Prompt,
    /// Explicitly granted (persisted or until `expires_at_ms`).
    Allow,
    /// Explicitly denied.
    Deny,
    /// Granted for a single use (automatically consumed on check).
    AllowOnce,
}

impl PermissionDecision {
    /// Canonical lowercase label for JSON export.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::AllowOnce => "allow_once",
        }
    }
}

/// A single stored permission grant/denial entry with optional expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRecord {
    pub origin: String,
    pub kind: SitePermissionKind,
    pub decision: PermissionDecision,
    pub granted_at_ms: u64,
    pub expires_at_ms: Option<u64>,
}

/// Per-origin permission store enforcing secure-context requirements, TTL expiry,
/// one-shot grant consumption, and incognito downgrade rules.
#[derive(Debug, Clone, Default)]
pub struct OriginPermissionStore {
    incognito: bool,
    records: BTreeMap<(String, SitePermissionKind), PermissionRecord>,
}

impl OriginPermissionStore {
    /// Creates a new `OriginPermissionStore`.
    #[must_use]
    pub fn new(incognito: bool) -> Self {
        Self {
            incognito,
            records: BTreeMap::new(),
        }
    }

    /// Records a permission decision for `origin_url` and `kind`.
    ///
    /// In incognito mode, persistent `Allow` grants are automatically bounded
    /// to a 30-minute session TTL unless a shorter `ttl_ms` is already specified.
    pub fn set_permission(
        &mut self,
        origin_url: &str,
        kind: SitePermissionKind,
        decision: PermissionDecision,
        now_ms: u64,
        ttl_ms: Option<u64>,
    ) -> PlatformHubResult<()> {
        let origin = OriginKey::from_url(origin_url);
        let is_localhost = origin.host == "localhost" || origin.host == "127.0.0.1";
        if kind.requires_secure_context()
            && !origin.is_secure_scheme()
            && !is_localhost
            && matches!(decision, PermissionDecision::Allow | PermissionDecision::AllowOnce)
        {
            return Err(PlatformHubError::InvalidArgument(format!(
                "permission '{}' requires a secure context (got '{}')",
                kind.as_str(),
                origin.as_str()
            )));
        }

        let effective_ttl = if self.incognito && decision == PermissionDecision::Allow {
            let cap = 30 * 60 * 1000;
            Some(ttl_ms.map_or(cap, |t| t.min(cap)))
        } else {
            ttl_ms
        };
        let expires_at_ms = effective_ttl.map(|t| now_ms.saturating_add(t));
        let key = (origin.as_str().to_string(), kind);
        self.records.insert(
            key,
            PermissionRecord {
                origin: origin.as_str().to_string(),
                kind,
                decision,
                granted_at_ms: now_ms,
                expires_at_ms,
            },
        );
        Ok(())
    }

    /// Queries the effective `PermissionDecision` for `origin_url` and `kind` at `now_ms`.
    /// Automatically expires stale entries and consumes `AllowOnce` grants.
    pub fn check_permission(
        &mut self,
        origin_url: &str,
        kind: SitePermissionKind,
        now_ms: u64,
    ) -> PermissionDecision {
        let origin = OriginKey::from_url(origin_url);
        let is_localhost = origin.host == "localhost" || origin.host == "127.0.0.1";
        if kind.requires_secure_context() && !origin.is_secure_scheme() && !is_localhost {
            return PermissionDecision::Deny;
        }
        let key = (origin.as_str().to_string(), kind);
        let expired = self
            .records
            .get(&key)
            .and_then(|r| r.expires_at_ms)
            .is_some_and(|exp| now_ms >= exp);
        if expired {
            self.records.remove(&key);
            return PermissionDecision::Prompt;
        }

        let Some(rec) = self.records.get(&key).cloned() else {
            return PermissionDecision::Prompt;
        };
        if rec.decision == PermissionDecision::AllowOnce {
            self.records.remove(&key);
            return PermissionDecision::Allow;
        }
        rec.decision
    }

    /// Revokes all stored permissions for `origin_url`. Returns the number removed.
    pub fn clear_origin(&mut self, origin_url: &str) -> usize {
        let origin_str = OriginKey::from_url(origin_url).as_str().to_string();
        let keys: Vec<(String, SitePermissionKind)> = self
            .records
            .keys()
            .filter(|(o, _)| *o == origin_str)
            .cloned()
            .collect();
        let count = keys.len();
        for k in keys {
            self.records.remove(&k);
        }
        count
    }

    /// Purges all expired permission entries as of `now_ms`. Returns count purged.
    pub fn purge_expired(&mut self, now_ms: u64) -> usize {
        let keys: Vec<(String, SitePermissionKind)> = self
            .records
            .iter()
            .filter(|(_, r)| r.expires_at_ms.is_some_and(|exp| now_ms >= exp))
            .map(|(k, _)| k.clone())
            .collect();
        let count = keys.len();
        for k in keys {
            self.records.remove(&k);
        }
        count
    }

    /// Lists all active (non-expired) permission records.
    #[must_use]
    pub fn list_records(&self, now_ms: u64) -> Vec<PermissionRecord> {
        self.records
            .values()
            .filter(|r| !r.expires_at_ms.is_some_and(|exp| now_ms >= exp))
            .cloned()
            .collect()
    }

    /// Returns total stored permission records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns true if no permission records are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

/// Chromium-style discrete site engagement tier (`0.0..=100.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EngagementLevel {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Max,
}

impl EngagementLevel {
    /// Maps a numeric engagement score (`0.0..=100.0`) to its discrete tier.
    #[must_use]
    pub fn from_score(score: f64) -> Self {
        if score <= 0.0 || !score.is_finite() {
            Self::None
        } else if score < 1.0 {
            Self::Minimal
        } else if score < 5.0 {
            Self::Low
        } else if score < 15.0 {
            Self::Medium
        } else if score < 50.0 {
            Self::High
        } else {
            Self::Max
        }
    }

    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

/// Engagement signal kinds that contribute bounded points to an origin's score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngagementSignal {
    Navigation,
    UserInput,
    FormSubmission,
    MediaPlayback,
    WebRtcCall,
    BookmarkAdded,
}

impl EngagementSignal {
    /// Points awarded per signal event.
    #[must_use]
    pub const fn points(self) -> f64 {
        match self {
            Self::Navigation => 1.5,
            Self::UserInput => 0.5,
            Self::FormSubmission => 3.0,
            Self::MediaPlayback => 2.0,
            Self::WebRtcCall => 4.0,
            Self::BookmarkAdded => 5.0,
        }
    }
}

/// Per-origin engagement score entry with decay tracking.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginEngagementEntry {
    pub origin: String,
    pub score: f64,
    pub last_interaction_ms: u64,
    pub interaction_count: u64,
}

/// Tracks per-origin site engagement scores (`0.0..=100.0`) with daily decay,
/// informing autoplay policies, bounce-tracking exemptions, and omnibox ranking.
#[derive(Debug, Clone, Default)]
pub struct SiteEngagementTracker {
    entries: BTreeMap<String, OriginEngagementEntry>,
    daily_decay_points: f64,
}

impl SiteEngagementTracker {
    /// Creates a new `SiteEngagementTracker` with standard Chromium-like decay (5.0 pts/week).
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            daily_decay_points: 5.0 / 7.0,
        }
    }

    /// Records an engagement signal for `origin_url` at `now_ms`, applying any
    /// elapsed time decay first and clamping the resulting score to `0.0..=100.0`.
    pub fn record_signal(
        &mut self,
        origin_url: &str,
        signal: EngagementSignal,
        now_ms: u64,
    ) -> f64 {
        let origin = OriginKey::from_url(origin_url).as_str().to_string();
        let decay_rate = self.daily_decay_points;
        let entry = self
            .entries
            .entry(origin.clone())
            .or_insert_with(|| OriginEngagementEntry {
                origin,
                score: 0.0,
                last_interaction_ms: now_ms,
                interaction_count: 0,
            });
        Self::apply_decay(entry, now_ms, decay_rate);
        entry.score = (entry.score + signal.points()).clamp(0.0, 100.0);
        entry.last_interaction_ms = entry.last_interaction_ms.max(now_ms);
        entry.interaction_count = entry.interaction_count.saturating_add(1);
        entry.score
    }

    /// Returns the decayed engagement score for `origin_url` at `now_ms`.
    #[must_use]
    pub fn score_for(&self, origin_url: &str, now_ms: u64) -> f64 {
        let origin = OriginKey::from_url(origin_url).as_str().to_string();
        let Some(entry) = self.entries.get(&origin) else {
            return 0.0;
        };
        let mut copy = entry.clone();
        Self::apply_decay(&mut copy, now_ms, self.daily_decay_points);
        copy.score
    }

    /// Returns the discrete `EngagementLevel` for `origin_url` at `now_ms`.
    #[must_use]
    pub fn level_for(&self, origin_url: &str, now_ms: u64) -> EngagementLevel {
        EngagementLevel::from_score(self.score_for(origin_url, now_ms))
    }

    /// Returns the top `limit` engaged origins ordered by descending decayed score.
    #[must_use]
    pub fn top_origins(&self, limit: usize, now_ms: u64) -> Vec<OriginEngagementEntry> {
        let mut scored: Vec<OriginEngagementEntry> = self
            .entries
            .values()
            .map(|e| {
                let mut c = e.clone();
                Self::apply_decay(&mut c, now_ms, self.daily_decay_points);
                c
            })
            .filter(|e| e.score > 0.0)
            .collect();
        scored.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.origin.cmp(&b.origin))
        });
        scored.truncate(limit);
        scored
    }

    /// Clears engagement history for a specific origin.
    pub fn clear_origin(&mut self, origin_url: &str) -> bool {
        let origin = OriginKey::from_url(origin_url).as_str().to_string();
        self.entries.remove(&origin).is_some()
    }

    fn apply_decay(entry: &mut OriginEngagementEntry, now_ms: u64, daily_decay_points: f64) {
        if now_ms <= entry.last_interaction_ms {
            return;
        }
        let elapsed_days = (now_ms - entry.last_interaction_ms) as f64 / 86_400_000.0;
        if elapsed_days >= 1.0 {
            entry.score = (entry.score - elapsed_days * daily_decay_points).max(0.0);
        }
    }
}

/// Exports a consolidated diagnostic JSON bundle combining a `PlatformHealthReport`,
/// `HubEventBus` events, active `OriginPermissionStore` grants, and top
/// `SiteEngagementTracker` origins.
#[must_use]
pub fn export_diagnostic_bundle_json(
    health: &PlatformHealthReport,
    events: &HubEventBus,
    permissions: &OriginPermissionStore,
    engagement: &SiteEngagementTracker,
    top_engagement_limit: usize,
    now_ms: u64,
) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("{\"health\":");
    out.push_str(&health.to_json());
    out.push_str(",\"events\":");
    out.push_str(&events.to_json());

    out.push_str(",\"permissions\":[");
    for (idx, rec) in permissions.list_records(now_ms).iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"origin\":");
        push_json_escaped(&mut out, &rec.origin);
        out.push_str(",\"kind\":");
        push_json_escaped(&mut out, rec.kind.as_str());
        out.push_str(",\"decision\":");
        push_json_escaped(&mut out, rec.decision.as_str());
        out.push('}');
    }
    out.push(']');

    out.push_str(",\"top_engagement\":[");
    for (idx, entry) in engagement
        .top_origins(top_engagement_limit, now_ms)
        .iter()
        .enumerate()
    {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"origin\":");
        push_json_escaped(&mut out, &entry.origin);
        out.push_str(&format!(
            ",\"score\":{},\"level\":",
            format_json_f64(entry.score)
        ));
        push_json_escaped(&mut out, EngagementLevel::from_score(entry.score).as_str());
        out.push_str(&format!(",\"interactions\":{}}}", entry.interaction_count));
    }
    out.push_str("]}");
    out
}

// ============================================================================
// Section 15: Security Presets & Profile Startup Bootstrapper
// ============================================================================

/// Built-in Privacy Shield & Anti-Fingerprinting security preset levels
/// selectable during Android profile startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecurityPreset {
    /// Balanced tracker blocking + Standard Faraday fingerprinting defense.
    Standard,
    /// Aggressive tracker, CNAME, beacon & cosmetic blocking + Strict Faraday defense.
    Strict,
    /// Minimal protection (tracking parameter stripping only, Faraday Off).
    Minimal,
}

impl SecurityPreset {
    /// Returns the default `FingerprintTier` associated with this preset.
    #[must_use]
    pub const fn fingerprint_tier(self) -> FingerprintTier {
        match self {
            Self::Standard => FingerprintTier::Standard,
            Self::Strict => FingerprintTier::Strict,
            Self::Minimal => FingerprintTier::Off,
        }
    }

    /// Returns the curated built-in filter list rules for this preset.
    #[must_use]
    pub const fn builtin_filter_rules(self) -> &'static str {
        match self {
            Self::Minimal => {
                "! Nirvana Minimal Privacy Preset\n\
                 ||pixel.invalid^$image,third-party\n"
            }
            Self::Standard => {
                "! Nirvana Standard Privacy Preset\n\
                 ||doubleclick.net^$third-party\n\
                 ||googlesyndication.com^$third-party\n\
                 ||google-analytics.com/analytics.js$script,redirect=google-analytics_analytics.js\n\
                 ||googletagmanager.com/gtm.js$script,redirect=googletagmanager_gtm.js\n\
                 ||connect.facebook.net^$third-party,script\n\
                 ||scorecardresearch.com^$third-party\n\
                 ||adservice.google.com^$third-party\n\
                 ##.ad-banner-slot\n\
                 ##.sponsored-telemetry-card\n"
            }
            Self::Strict => {
                "! Nirvana Strict Privacy Preset\n\
                 ||doubleclick.net^\n\
                 ||googlesyndication.com^\n\
                 ||google-analytics.com/analytics.js$script,redirect=google-analytics_analytics.js\n\
                 ||googletagmanager.com/gtm.js$script,redirect=googletagmanager_gtm.js\n\
                 ||connect.facebook.net^\n\
                 ||scorecardresearch.com^\n\
                 ||adservice.google.com^\n\
                 ||hotjar.com^\n\
                 ||mixpanel.com^\n\
                 ||segment.io^\n\
                 ||fullstory.com^\n\
                 ||clarity.ms^\n\
                 ||criteo.com^\n\
                 ||taboola.com^\n\
                 ||outbrain.com^\n\
                 *$ping,third-party\n\
                 ##.ad-banner-slot\n\
                 ##.sponsored-telemetry-card\n\
                 ##[data-ad-unit]\n\
                 ##.cookie-tracker-overlay\n"
            }
        }
    }

    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Strict => "strict",
            Self::Minimal => "minimal",
        }
    }
}

/// Configuration for one-shot profile startup bootstrapping.
#[derive(Debug, Clone)]
pub struct HubBootstrapConfig {
    pub security_preset: SecurityPreset,
    pub extra_filter_lists: Vec<String>,
    pub initial_cname_mappings: Vec<(String, String, u64)>,
    pub initial_mv3_manifests: Vec<String>,
    pub initial_bookmarks: Vec<(String, String, Vec<String>)>,
    pub vault_master_password: Option<String>,
    pub vault_deterministic_seed: Option<[u8; 32]>,
    pub warmup_viewport: Option<(u32, u32)>,
}

impl Default for HubBootstrapConfig {
    fn default() -> Self {
        Self {
            security_preset: SecurityPreset::Standard,
            extra_filter_lists: Vec::new(),
            initial_cname_mappings: Vec::new(),
            initial_mv3_manifests: Vec::new(),
            initial_bookmarks: Vec::new(),
            vault_master_password: None,
            vault_deterministic_seed: None,
            warmup_viewport: Some((1080, 1920)),
        }
    }
}

/// Summary report returned after `PlatformServicesHub::bootstrap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubBootstrapReport {
    pub preset: SecurityPreset,
    pub network_rules_loaded: usize,
    pub cosmetic_rules_loaded: usize,
    pub cname_mappings_registered: usize,
    pub extensions_installed: Vec<ExtensionId>,
    pub bookmarks_seeded: usize,
    pub vault_initialized: bool,
    pub gpu_warmup_passes: usize,
}

impl PlatformServicesHub {
    /// Performs one-shot profile startup bootstrapping:
    /// 1. Applies `SecurityPreset` Faraday tier and loads built-in + extra filter lists.
    /// 2. Registers initial CNAME uncloaking mappings.
    /// 3. Installs initial Manifest V3 extensions.
    /// 4. Optionally initializes the encrypted credential vault and seeds default bookmarks.
    /// 5. Optionally warms up the GPU frame render graph for the initial viewport.
    pub fn bootstrap(
        &self,
        bootstrap_cfg: &HubBootstrapConfig,
        now_ms: u64,
    ) -> PlatformHubResult<HubBootstrapReport> {
        let mut net_rules = 0usize;
        let mut cos_rules = 0usize;
        let mut cname_count = 0usize;
        let mut extensions_installed = Vec::new();

        {
            let mut net = write_lock(&self.network, "network")?;
            net.shield
                .fingerprint_defense
                .set_default_tier(bootstrap_cfg.security_preset.fingerprint_tier());

            let (n, c) = net.load_filter_list(bootstrap_cfg.security_preset.builtin_filter_rules());
            net_rules = net_rules.saturating_add(n);
            cos_rules = cos_rules.saturating_add(c);

            for extra in &bootstrap_cfg.extra_filter_lists {
                let (en, ec) = net.load_filter_list(extra);
                net_rules = net_rules.saturating_add(en);
                cos_rules = cos_rules.saturating_add(ec);
            }

            for (alias, target, ttl) in &bootstrap_cfg.initial_cname_mappings {
                net.cname_resolver
                    .insert_exact(alias.clone(), target.clone(), *ttl);
                cname_count = cname_count.saturating_add(1);
            }

            for manifest_json in &bootstrap_cfg.initial_mv3_manifests {
                let ext_id = net.install_mv3_extension_json(manifest_json, now_ms)?;
                extensions_installed.push(ext_id);
            }
        }

        let mut vault_initialized = false;
        let mut bookmarks_seeded = 0usize;
        {
            let mut storage = write_lock(&self.storage, "storage")?;
            if let Some(ref pw) = bootstrap_cfg.vault_master_password {
                storage.initialize_vault(pw, now_ms, bootstrap_cfg.vault_deterministic_seed)?;
                vault_initialized = true;
            }
            for (title, url, tags) in &bootstrap_cfg.initial_bookmarks {
                if storage
                    .add_bookmark(
                        BookmarkTree::BOOKMARKS_BAR_ID,
                        title.clone(),
                        url.clone(),
                        tags.clone(),
                        now_ms,
                    )
                    .is_some()
                {
                    bookmarks_seeded = bookmarks_seeded.saturating_add(1);
                }
            }
        }

        let gpu_warmup_passes = if let Some((w, h)) = bootstrap_cfg.warmup_viewport {
            let mut gpu = write_lock(&self.gpu, "gpu")?;
            gpu.begin_frame(FrameIndex(1));
            let (_, summary) = gpu.compile_standard_frame_graph(w, h, false)?;
            summary.compiled_pass_count
        } else {
            0
        };

        Ok(HubBootstrapReport {
            preset: bootstrap_cfg.security_preset,
            network_rules_loaded: net_rules,
            cosmetic_rules_loaded: cos_rules,
            cname_mappings_registered: cname_count,
            extensions_installed,
            bookmarks_seeded,
            vault_initialized,
            gpu_warmup_passes,
        })
    }
}

// ============================================================================
// Section 16: Health Telemetry Delta Profiler
// ============================================================================

/// Incremental delta computed between two `PlatformHealthReport` snapshots
/// across a monitoring interval.
#[derive(Debug, Clone, PartialEq)]
pub struct PlatformHubMetricsDiff {
    pub elapsed_ms: u64,
    pub requests_delta: u64,
    pub navigations_delta: u64,
    pub dnr_blocks_delta: u64,
    pub shield_blocks_delta: u64,
    pub surrogates_delta: u64,
    pub params_stripped_delta: u64,
    pub omnibox_queries_delta: u64,
    pub autofill_lookups_delta: u64,
    pub sync_merges_delta: u64,
    pub gpu_frames_delta: u64,
    pub gpu_vram_bytes_delta: i64,
    pub pdf_cache_bytes_delta: i64,
    pub block_rate_percent: f64,
}

impl PlatformHubMetricsDiff {
    /// Computes the saturating delta from `earlier` to `later`.
    #[must_use]
    pub fn between(earlier: &PlatformHealthReport, later: &PlatformHealthReport) -> Self {
        let elapsed_ms = later.timestamp_ms.saturating_sub(earlier.timestamp_ms);
        let requests_delta = later
            .network_stats
            .total_requests
            .saturating_sub(earlier.network_stats.total_requests);
        let navigations_delta = later
            .network_stats
            .total_navigations
            .saturating_sub(earlier.network_stats.total_navigations);
        let dnr_blocks_delta = later
            .network_stats
            .blocked_by_dnr
            .saturating_sub(earlier.network_stats.blocked_by_dnr);
        let shield_blocks_delta = later
            .network_stats
            .blocked_by_shield
            .saturating_sub(earlier.network_stats.blocked_by_shield);
        let surrogates_delta = later
            .network_stats
            .surrogates_served
            .saturating_sub(earlier.network_stats.surrogates_served);
        let params_stripped_delta = later
            .network_stats
            .total_params_stripped
            .saturating_sub(earlier.network_stats.total_params_stripped);
        let omnibox_queries_delta = later
            .total_omnibox_queries
            .saturating_sub(earlier.total_omnibox_queries);
        let autofill_lookups_delta = later
            .total_autofill_lookups
            .saturating_sub(earlier.total_autofill_lookups);
        let sync_merges_delta = later
            .total_sync_merges
            .saturating_sub(earlier.total_sync_merges);
        let gpu_frames_delta = later
            .gpu_telemetry
            .current_frame
            .saturating_sub(earlier.gpu_telemetry.current_frame);
        let gpu_vram_bytes_delta = (later.gpu_telemetry.total_vram_bytes as i64)
            .saturating_sub(earlier.gpu_telemetry.total_vram_bytes as i64);
        let pdf_cache_bytes_delta =
            (later.pdf_cache_bytes as i64).saturating_sub(earlier.pdf_cache_bytes as i64);

        let total_blocked = dnr_blocks_delta
            .saturating_add(shield_blocks_delta)
            .saturating_add(surrogates_delta);
        let block_rate_percent = if requests_delta > 0 {
            (total_blocked as f64 / requests_delta as f64) * 100.0
        } else {
            0.0
        };

        Self {
            elapsed_ms,
            requests_delta,
            navigations_delta,
            dnr_blocks_delta,
            shield_blocks_delta,
            surrogates_delta,
            params_stripped_delta,
            omnibox_queries_delta,
            autofill_lookups_delta,
            sync_merges_delta,
            gpu_frames_delta,
            gpu_vram_bytes_delta,
            pdf_cache_bytes_delta,
            block_rate_percent,
        }
    }

    /// Serializes the metrics delta to a compact deterministic JSON object.
    #[must_use]
    pub fn to_json(&self) -> String {
        format!(
            "{{\"elapsed_ms\":{},\"requests_delta\":{},\"navigations_delta\":{},\"dnr_blocks_delta\":{},\"shield_blocks_delta\":{},\"surrogates_delta\":{},\"params_stripped_delta\":{},\"omnibox_queries_delta\":{},\"autofill_lookups_delta\":{},\"sync_merges_delta\":{},\"gpu_frames_delta\":{},\"gpu_vram_bytes_delta\":{},\"pdf_cache_bytes_delta\":{},\"block_rate_percent\":{}}}",
            self.elapsed_ms,
            self.requests_delta,
            self.navigations_delta,
            self.dnr_blocks_delta,
            self.shield_blocks_delta,
            self.surrogates_delta,
            self.params_stripped_delta,
            self.omnibox_queries_delta,
            self.autofill_lookups_delta,
            self.sync_merges_delta,
            self.gpu_frames_delta,
            self.gpu_vram_bytes_delta,
            self.pdf_cache_bytes_delta,
            format_json_f64(self.block_rate_percent),
        )
    }
}
