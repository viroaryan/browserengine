#![forbid(unsafe_code)]

pub mod cache;
pub mod chrome_net_zstd;
pub mod client;
pub mod cookie;
pub mod disk_cache;
pub mod dns_prefetch;
pub mod doh;
pub mod error;
pub mod h1;
pub mod h2;
pub mod handler;
pub mod hpack;
pub mod http;
pub mod loader;
pub mod proxy;
pub mod response;
pub mod sandbox;
pub mod search_engine;
pub mod security;
pub mod tls;
pub mod web_security;
pub mod webrtc_transport;
pub mod sse;
pub mod ws;

pub use cache::ResourceCache;
pub use cookie::{parse_set_cookie, Cookie, CookieJar, SameSite};
pub use disk_cache::{
    BytecodeBlob, BytecodeHit, CachedHit, ContentHash, Crc32, DiskCacheConfig, DiskCacheError,
    DiskCacheStats, DiskLookup, DiskResourceCache, StoreOutcome, StoreRejectionReason,
};
pub use dns_prefetch::{
    CancellationReason, ConnectionAcquireResult, ConnectionProtocol, DnsCacheConfig,
    DnsCacheStats, DnsLookupResult, DnsPrefetchCache, DnsSource, NavigationPredictor,
    NegativeDnsReason, OriginKey, PageNetworkTelemetry, PreconnectConfig, PreconnectManager,
    PreconnectOutcome, PreconnectPoolStats, PrefetchCommitResult, PrefetchPriority,
    PrefetchState, PrefetchToken, ResourceHint, SpeculativePrefetchConfig,
    SpeculativePrefetchQueue, SpeculativePrefetchStats,
};
pub use error::NetError;
pub use handler::{DataUriHandler, FileHandler, ProtocolHandler};
pub use http::HttpHandler;
pub use client::RedirectRewrite;
pub use loader::ResourceLoader;
pub use response::Response;
pub use sandbox::{BlockReason, RequestKind, SandboxCounters, SecurityGate};
pub use search_engine::{
    decode_base64_url, decode_bing_ck_u_param, decode_html_entities, evaluate_instant_math,
    evaluate_unit_conversion, extract_json_ld_from_html, is_safe_http_url,
    is_search_wall_or_empty, parse_json, parse_query_params, parse_xml_document, percent_decode,
    unwrap_tracking_url, url_encode, url_encode_plus, BuiltSearchRequest, FaqItem, HtmlDocument,
    HtmlNode, HtmlNodeKind, HttpClientTransport, InstantAnswer, InstantAnswerKind, JsonValue,
    KnowledgePanel, NewsCard, ParsedQueryOperators, SafeSearchLevel, SearchAttemptOutcome,
    SearchCacheStats, SearchDispatcher, SearchError, SearchHeadersProfile, SearchProvider,
    SearchQuery, SearchRegion, SearchRequestBuilder, SearchResolutionStep, SearchResultCache,
    SearchTransport, SearchWallDetector, SerpCacheKey, SerpDocument, SerpHtmlRenderer,
    SerpJsonLdSummary, SerpParseDiagnostics, SerpParser, SerpRenderOptions, SerpRenderTheme,
    SerpResultItem, Sitelink, SpellingCorrection, SpellingKind, StepAttemptLog, StepFailure,
    TimeRangeFilter, TrackingWrapperKind, TransportResponse, UnwrappedUrl, WallDetectionResult,
    WallReason, XmlElement,
};
pub use ws::{Incoming, WsClient, WsError, WsUrl};
pub use security::{is_mixed_content, CspDirective, CspPolicy, Origin};
pub use chrome_net_zstd::{
    classify_fetch_site, compress_zstd, decode_zstd, encode_sct_list, etld_plus_one,
    parse_hsts_header, parse_sct_list, sha256, verify_merkle_audit_path, xxhash64, BrandVersion,
    CertSignatureAlg, ChromeHeaderBuilder, ClientHintToken, ClientHintsCache, ClientHintsProfile,
    CtLogInfo, CtLogState, CtPolicyFailure, CtSctVerifier, CtVerificationReport, FetchDestination,
    FetchMetadata, FetchMode, FetchSite, FseEntry, FseTable, HeaderPolicyError, HostKind,
    HstsDirective, HstsEntry, HstsStore, KeyExchangeGroup, LeafCertInfo, MixedContentAuditEntry,
    MixedContentCategory, MixedContentDecision, MixedContentPolicy, MixedContentReason,
    ParsedOrigin, PublicSuffixTable, ReferrerPolicy, SctHashAlgorithm, SctOrigin, SctParseError,
    SctRecord, SctSignatureAlgorithm, SiteKey, StorageAccessState, TlsConnectionInfo, TlsFinding,
    TlsFindingSeverity, TlsSecurityAudit, TlsSecurityLevel, TlsVersion, XxHash64, ZstdDecodeStats,
    ZstdDecoder, ZstdError, ZstdFrameBuilder, ZstdFrameHeader, ZstdHuffmanEntry, ZstdHuffmanTable,
    ZstdSequence,
};
pub use webrtc_transport::{
    aes128_ctr_xor, crc32_ieee, crc32c_castagnoli, ct_eq, demux_webrtc_packet, hmac_sha1,
    hmac_sha1_32, hmac_sha1_80, hmac_sha256, sha1, tls12_prf_sha256, tsn_ge, tsn_gt,
    webrtc_sha256, Aes128, CandidatePair, CandidatePairState, CandidateTransport, CandidateType,
    DataChannelConfig, DataChannelEvent, DataChannelMessage, DataChannelState, DcepChannelType,
    DcepMessage, DemuxPacketKind, DeterministicRng, DtlsContentType, DtlsFingerprint,
    DtlsHandshakeState, DtlsHandshakeType, DtlsRecord, DtlsRole, DtlsSetup, DtlsTransport,
    ExportedSrtpKeys, IceAgent, IceCandidate, IceConfig, IceConnectionState, IceOutboundPacket,
    IceRole, IceStats, NominationMode, ReplayWindow64, RtcDataChannel, RtcpNack, RtcpPacket,
    RtcpReceiverReport, RtcpRemb, RtcpReportBlock, RtcpSenderReport, RtpCodecParam, RtpPacket,
    SctpAssociation, SctpChunk, SctpHeader, SctpPacket, SctpState, SdpAttribute, SdpConnection,
    SdpLocalCapabilities, SdpMedia, SdpMediaKind, SdpOrigin, SdpParser, SdpSession,
    SdpDirection, Sha1, Sha256, SrtpKeyDerivation, SrtpProtectionProfile, SrtpSession, SsrcInfo,
    StunAttribute, StunClass, StunErrorCode, StunMessage, StunMethod, WebRtcError, WebRtcTransport,
    XorMappedAddress, DTLS_HANDSHAKE_HEADER_LEN, DTLS_RECORD_HEADER_LEN, DTLS_VERSION_1_0,
    DTLS_VERSION_1_2, PPID_BINARY, PPID_BINARY_EMPTY, PPID_DCEP, PPID_STRING, PPID_STRING_EMPTY,
    SCTP_DATA_FLAG_B, SCTP_DATA_FLAG_E, SCTP_DATA_FLAG_U, STUN_FINGERPRINT_XOR, STUN_HEADER_LEN,
    STUN_MAGIC_COOKIE,
};
