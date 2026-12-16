#![forbid(unsafe_code)]

pub mod av_codecs_pipeline;
pub mod hls_dash;
pub mod mse;
pub mod streaming_resilience;
pub mod subtitles;
pub mod web_audio;

pub use streaming_resilience::{
    AbrRecoveryConfig, AbrRecoveryController, AbrRungSpec, AbrSwitchDecision, BoxSizeKind,
    ChunkIngestResult, CodedFrameEvictionPlan, CodedFrameRecord, ContainerAnomaly,
    ContainerAnomalyKind, ContainerCodecFamily, ContainerFormatKind, ContainerSanitizer,
    DEFAULT_BACK_BUFFER_SAFETY_US, DEFAULT_MAX_CONTAINER_ALLOC_BYTES, DEFAULT_MAX_CONTAINER_DEPTH,
    DEFAULT_MAX_SINGLE_READ_BYTES, DEFAULT_MIN_FORWARD_BUFFER_US, DEFAULT_MOBILE_MSE_QUOTA_BYTES,
    DEFAULT_QUOTA_HIGH_WATERMARK, DEFAULT_QUOTA_LOW_WATERMARK, DecoderImplementation,
    DeterministicJitterRng, DiagnosticEvent, DiagnosticRingBuffer, EvictionPhase, EvictionRange,
    Fmp4BoxHeader, GopGroupSummary, GopSeekIndex, H264NalSanitizer, HttpFailureKind,
    KeyframeIndexEntry, LiveDriftAction, ManifestPollSnapshot, ManifestRefreshReason,
    ManifestStallDetector, MediaDecoderFallbackPlanner, MediaTrackKind, MirrorCircuitState,
    MirrorEndpoint, MirrorEndpointPool, MseQuotaConfig, MseQuotaMetrics, MseReadRequest,
    MseReadSpan, MseReaderOpenParams, MseSourceQuotaGovernor, MseStreamBoundsValidator,
    MseSwitchEvent, MseSwitchStateRegistry, PlaybackErrorClass, PlaybackErrorContext,
    RebufferCause, RebufferIncident, RebufferIncidentMonitor, RecoveryAction, ResilienceResult,
    ResilienceSeverity, SanitizedChunkReport, SanitizedFormat, SanitizedNalUnit, SeekSnapMode,
    SegmentFetchPolicy, SegmentRetryDecision, SegmentRetryStateMachine, StreamingHealthJson,
    StreamingHealthReport, StreamingHealthStatus, StreamingResilienceError,
    StreamingSessionConfig, StreamingSessionCoordinator, ThroughputEwmaTracker, ThroughputSample,
    ValidByteSpan, WebmEbmlElement, WebmSimpleBlockHeader, secs_to_nonneg_us_clamped,
    secs_to_us_checked, us_to_secs,
};

pub use av_codecs_pipeline::{
    AdaptiveJitterBuffer, AudioData, AudioDataCopyToOptions, AudioDecoder, AudioDecoderConfig,
    AudioEncoder, AudioEncoderConfig, AudioResampler, AudioSampleFormat, Av1ColorConfig,
    Av1FrameHeader, Av1FrameType, Av1ObuHeader, Av1ObuParser, Av1ObuType, Av1ObuUnit,
    Av1SequenceHeader, AvSyncClock, AvSyncConfig, AvSyncStats, BitReader, BitWriter,
    ChannelLayout, ChannelMixer, CodecFamily, CodecState, ColorPrimaries, ColorRange,
    EncodedAudioChunk, EncodedChunkType, EncodedVideoChunk, H264AvccConfig, H264ChromaFormat,
    H264NalParser, H264NalUnit, H264NalUnitType, H264Pps, H264Sps, H264VuiParameters,
    JitterBufferConfig, JitterStats, MatrixCoefficients, MediaCodecError, MediaCodecResult,
    OpusBandwidth, OpusFrameCode, OpusHead, OpusMode, OpusPacket, OpusPacketParser, OpusToc,
    ParsedCodecString, PlaneLayout, PlayoutAction, Rational, Rect, ResampleQuality, RtpPacket,
    SyncDecision, TransferCharacteristics, VideoColorSpace, VideoDecoder, VideoDecoderConfig,
    VideoEncoder, VideoEncoderConfig, VideoFrame, VideoFrameCopyToOptions, VideoPixelFormat,
    Vp9ColorSpace, Vp9FrameHeader, Vp9FrameHeaderParser, Vp9FrameType, parse_codec_string,
};
