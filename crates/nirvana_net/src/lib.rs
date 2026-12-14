#![forbid(unsafe_code)]

pub mod cache;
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
pub mod quic_h3;
pub mod response;
pub mod sandbox;
pub mod security;
pub mod tls;
pub mod web_security;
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
pub use loader::ResourceLoader;
pub use response::Response;
pub use sandbox::{BlockReason, RequestKind, SandboxCounters, SecurityGate};
pub use ws::{Incoming, WsClient, WsError, WsUrl};
pub use security::{is_mixed_content, CspDirective, CspPolicy, Origin};
