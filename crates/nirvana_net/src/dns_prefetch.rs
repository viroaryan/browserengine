//! Cross-navigation DNS Prefetch Cache (`L-08`), Preconnect Manager (`L-09`),
//! HTTP/2 Multiplex Connection Reuse Telemetry (`L-06`), and Speculative Touch-Down
//! Link Prefetch Queue with Cancel-on-Release (`L-19`).
//!
//! All time-dependent operations accept an explicit `now_ms: u64` (monotonic or epoch
//! milliseconds) as well as wall-clock convenience wrappers, making TTL expiration,
//! idle-timeout eviction, and speculative cancellation 100% deterministic in tests.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default maximum number of cached host records in [`DnsPrefetchCache`].
pub const DEFAULT_DNS_MAX_HOSTS: usize = 1024;

/// Default minimum DNS record TTL in milliseconds (10 seconds).
pub const DEFAULT_DNS_MIN_TTL_MS: u64 = 10_000;

/// Default maximum DNS record TTL in milliseconds (1 hour).
pub const DEFAULT_DNS_MAX_TTL_MS: u64 = 3_600_000;

/// Default negative DNS cache TTL in milliseconds (60 seconds).
pub const DEFAULT_NEGATIVE_DNS_TTL_MS: u64 = 60_000;

/// Default per-origin maximum concurrent HTTP/1.1 connections.
pub const DEFAULT_MAX_H1_CONNECTIONS_PER_ORIGIN: usize = 6;

/// Default global warm connection pool limit.
pub const DEFAULT_MAX_GLOBAL_CONNECTIONS: usize = 256;

/// Default HTTP/2 maximum concurrent streams per multiplexed connection.
pub const DEFAULT_H2_MAX_CONCURRENT_STREAMS: u32 = 100;

/// Default idle connection timeout in milliseconds (90 seconds).
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 90_000;

/// Default maximum concurrent in-flight speculative prefetches.
pub const DEFAULT_MAX_CONCURRENT_PREFETCHES: usize = 4;

/// Default maximum queued speculative prefetches.
pub const DEFAULT_MAX_QUEUED_PREFETCHES: usize = 64;

/// Default speculative prefetch TTL in milliseconds (30 seconds).
pub const DEFAULT_PREFETCH_TTL_MS: u64 = 30_000;

/// Returns current wall-clock time in milliseconds since Unix epoch.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ============================================================================
// OriginKey & URL Host Extraction
// ============================================================================

/// Canonical network origin key used for connection pooling and privacy partitioning.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OriginKey {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Optional privacy partition (e.g. top-level site) to prevent cross-site connection sharing.
    pub privacy_partition: String,
}

impl OriginKey {
    /// Creates a new [`OriginKey`] with normalized lowercase scheme and host.
    pub fn new(scheme: &str, host: &str, port: u16) -> Self {
        Self {
            scheme: scheme.to_ascii_lowercase(),
            host: host.to_ascii_lowercase(),
            port,
            privacy_partition: String::new(),
        }
    }

    /// Attaches a privacy partition key (e.g. top-level eTLD+1) to this origin.
    pub fn with_partition(mut self, partition: &str) -> Self {
        self.privacy_partition = partition.to_ascii_lowercase();
        self
    }

    /// Parses an `OriginKey` from an `http://` or `https://` URL string.
    pub fn from_url(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme_lower = scheme.to_ascii_lowercase();
        let default_port = match scheme_lower.as_str() {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            _ => return None,
        };

        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() {
            return None;
        }
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, hp)| hp)
            .unwrap_or(authority);

        if host_port.starts_with('[') {
            let end_bracket = host_port.find(']')?;
            let host = &host_port[1..end_bracket];
            let after = &host_port[end_bracket + 1..];
            let port = if let Some(p_str) = after.strip_prefix(':') {
                p_str.parse::<u16>().ok()?
            } else {
                default_port
            };
            return Some(Self::new(&scheme_lower, host, port));
        }

        if let Some((host, p_str)) = host_port.rsplit_once(':')
            && let Ok(port) = p_str.parse::<u16>()
        {
            return Some(Self::new(&scheme_lower, host, port));
        }

        Some(Self::new(&scheme_lower, host_port, default_port))
    }
}

impl fmt::Display for OriginKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.privacy_partition.is_empty() {
            write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
        } else {
            write!(
                f,
                "{}://{}:{}[{}]",
                self.scheme, self.host, self.port, self.privacy_partition
            )
        }
    }
}

// ============================================================================
// L-08: Cross-Navigation TTL-Aware DNS Prefetch Cache
// ============================================================================

/// Source of a DNS resolution record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsSource {
    /// System `getaddrinfo` resolver.
    System,
    /// DNS-over-HTTPS (`doh.rs`).
    Doh,
    /// Speculative `<link rel="dns-prefetch">` or hover/pointerdown prefetch.
    Prefetch,
    /// Manually seeded or `/etc/hosts` override.
    Manual,
}

/// Reason a negative DNS cache entry was recorded (RFC 2308).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegativeDnsReason {
    NxDomain,
    ServFail,
    Timeout,
    Refused,
}

/// Per-IP health and RTT tracking for Happy Eyeballs (RFC 8305) selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointHealth {
    pub addr: IpAddr,
    pub consecutive_failures: u32,
    pub last_rtt_ms: Option<u32>,
    pub last_failed_at_ms: Option<u64>,
}

impl EndpointHealth {
    fn new(addr: IpAddr) -> Self {
        Self {
            addr,
            consecutive_failures: 0,
            last_rtt_ms: None,
            last_failed_at_ms: None,
        }
    }
}

/// Cached DNS resolution record for a hostname.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub host: String,
    pub v4_addrs: Vec<Ipv4Addr>,
    pub v6_addrs: Vec<Ipv6Addr>,
    pub endpoints: Vec<EndpointHealth>,
    pub cname_chain: Vec<String>,
    pub source: DnsSource,
    pub resolved_at_ms: u64,
    pub ttl_ms: u64,
    pub expires_at_ms: u64,
    pub last_used_tick: u64,
    pub hit_count: u64,
}

impl DnsRecord {
    /// Returns `true` if this record is expired at `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }

    /// Returns `true` if remaining TTL is below 20% of original TTL (background refresh candidate).
    pub fn needs_background_refresh(&self, now_ms: u64) -> bool {
        if self.is_expired(now_ms) {
            return true;
        }
        let remaining = self.expires_at_ms.saturating_sub(now_ms);
        let threshold = self.ttl_ms / 5;
        remaining <= threshold
    }

    /// Returns resolved `SocketAddr`s ordered using RFC 8305 Happy Eyeballs interleaving
    /// (healthy IPv6 first, interleaved with IPv4, demoting failed endpoints).
    pub fn interleaved_socket_addrs(&self, port: u16) -> Vec<SocketAddr> {
        let mut healthy_v6 = Vec::new();
        let mut healthy_v4 = Vec::new();
        let mut degraded = Vec::new();

        for ep in &self.endpoints {
            if ep.consecutive_failures > 0 {
                degraded.push(ep);
                continue;
            }
            match ep.addr {
                IpAddr::V6(v6) => healthy_v6.push(v6),
                IpAddr::V4(v4) => healthy_v4.push(v4),
            }
        }

        let mut out = Vec::with_capacity(self.endpoints.len());
        let max_len = healthy_v6.len().max(healthy_v4.len());
        for i in 0..max_len {
            if let Some(&v6) = healthy_v6.get(i) {
                out.push(SocketAddr::new(IpAddr::V6(v6), port));
            }
            if let Some(&v4) = healthy_v4.get(i) {
                out.push(SocketAddr::new(IpAddr::V4(v4), port));
            }
        }

        degraded.sort_by_key(|ep| ep.consecutive_failures);
        for ep in degraded {
            out.push(SocketAddr::new(ep.addr, port));
        }

        out
    }
}

/// Negative DNS cache entry (RFC 2308).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegativeDnsEntry {
    pub host: String,
    pub reason: NegativeDnsReason,
    pub recorded_at_ms: u64,
    pub expires_at_ms: u64,
    pub last_used_tick: u64,
}

/// Result of looking up a hostname in [`DnsPrefetchCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsLookupResult {
    /// Fresh DNS hit with Happy-Eyeballs-ordered `SocketAddr`s.
    Hit {
        addrs: Vec<SocketAddr>,
        source: DnsSource,
        ttl_remaining_ms: u64,
    },
    /// Fresh DNS hit that is nearing expiration (<20% TTL remaining); caller may refresh asynchronously.
    HitNeedsRefresh {
        addrs: Vec<SocketAddr>,
        source: DnsSource,
        ttl_remaining_ms: u64,
    },
    /// Negative cache hit (recent NXDOMAIN/SERVFAIL).
    NegativeHit(NegativeDnsReason),
    /// No valid or unexpired entry.
    Miss,
}

/// Configuration for [`DnsPrefetchCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsCacheConfig {
    pub max_hosts: usize,
    pub min_ttl_ms: u64,
    pub max_ttl_ms: u64,
    pub negative_ttl_ms: u64,
    pub prefetch_enabled: bool,
    pub max_pending_prefetches: usize,
}

impl Default for DnsCacheConfig {
    fn default() -> Self {
        Self {
            max_hosts: DEFAULT_DNS_MAX_HOSTS,
            min_ttl_ms: DEFAULT_DNS_MIN_TTL_MS,
            max_ttl_ms: DEFAULT_DNS_MAX_TTL_MS,
            negative_ttl_ms: DEFAULT_NEGATIVE_DNS_TTL_MS,
            prefetch_enabled: true,
            max_pending_prefetches: 128,
        }
    }
}

/// Telemetry counters for [`DnsPrefetchCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DnsCacheStats {
    pub lookups: u64,
    pub hits: u64,
    pub refresh_hints: u64,
    pub negative_hits: u64,
    pub misses: u64,
    pub expirations: u64,
    pub insertions: u64,
    pub evictions: u64,
    pub prefetch_enqueued: u64,
    pub prefetch_deduped: u64,
    pub active_hosts: usize,
    pub active_negative_hosts: usize,
    pub pending_prefetch_queue: usize,
}

#[derive(Debug)]
struct DnsCacheInner {
    records: HashMap<String, DnsRecord>,
    negative: HashMap<String, NegativeDnsEntry>,
    prefetch_queue: VecDeque<String>,
    prefetch_in_queue: HashSet<String>,
    tick: u64,
    stats: DnsCacheStats,
}

impl DnsCacheInner {
    fn new() -> Self {
        Self {
            records: HashMap::new(),
            negative: HashMap::new(),
            prefetch_queue: VecDeque::new(),
            prefetch_in_queue: HashSet::new(),
            tick: 0,
            stats: DnsCacheStats::default(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }
}

/// Cross-navigation, TTL-aware DNS resolution & prefetch cache (`L-08`).
#[derive(Debug)]
pub struct DnsPrefetchCache {
    config: DnsCacheConfig,
    inner: Mutex<DnsCacheInner>,
}

impl Default for DnsPrefetchCache {
    fn default() -> Self {
        Self::new(DnsCacheConfig::default())
    }
}

impl DnsPrefetchCache {
    /// Creates a new [`DnsPrefetchCache`] with the given configuration.
    pub fn new(config: DnsCacheConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(DnsCacheInner::new()),
        }
    }

    /// Inserts or updates a resolved DNS record for `host`.
    pub fn insert(
        &self,
        host: &str,
        addrs: Vec<IpAddr>,
        ttl_ms: u64,
        source: DnsSource,
        cname_chain: Vec<String>,
        now_ms: u64,
    ) {
        if addrs.is_empty() {
            return;
        }
        let host_norm = host.to_ascii_lowercase();
        let clamped_ttl = ttl_ms.clamp(self.config.min_ttl_ms, self.config.max_ttl_ms);

        let mut v4_addrs = Vec::new();
        let mut v6_addrs = Vec::new();
        let mut endpoints = Vec::with_capacity(addrs.len());
        let mut seen = HashSet::with_capacity(addrs.len());

        for addr in addrs {
            if !seen.insert(addr) {
                continue;
            }
            match addr {
                IpAddr::V4(v4) => v4_addrs.push(v4),
                IpAddr::V6(v6) => v6_addrs.push(v6),
            }
            endpoints.push(EndpointHealth::new(addr));
        }

        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        inner.negative.remove(&host_norm);
        let tick = inner.next_tick();
        inner.stats.insertions += 1;

        let record = DnsRecord {
            host: host_norm.clone(),
            v4_addrs,
            v6_addrs,
            endpoints,
            cname_chain,
            source,
            resolved_at_ms: now_ms,
            ttl_ms: clamped_ttl,
            expires_at_ms: now_ms.saturating_add(clamped_ttl),
            last_used_tick: tick,
            hit_count: 0,
        };

        inner.records.insert(host_norm.clone(), record);
        inner.prefetch_in_queue.remove(&host_norm);

        // Enforce bounded capacity via expired-first then LRU eviction
        while inner.records.len() > self.config.max_hosts {
            let victim = inner
                .records
                .iter()
                .min_by_key(|(_, r)| (now_ms < r.expires_at_ms, r.last_used_tick))
                .map(|(k, _)| k.clone());
            if let Some(k) = victim {
                inner.records.remove(&k);
                inner.stats.evictions += 1;
            } else {
                break;
            }
        }
    }

    /// Inserts a negative DNS cache entry (e.g. NXDOMAIN) for `host`.
    pub fn insert_negative(&self, host: &str, reason: NegativeDnsReason, now_ms: u64) {
        let host_norm = host.to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        inner.records.remove(&host_norm);
        let tick = inner.next_tick();
        inner.negative.insert(
            host_norm.clone(),
            NegativeDnsEntry {
                host: host_norm,
                reason,
                recorded_at_ms: now_ms,
                expires_at_ms: now_ms.saturating_add(self.config.negative_ttl_ms),
                last_used_tick: tick,
            },
        );
    }

    /// Looks up `host` at `now_ms`, returning Happy-Eyeballs-ordered `SocketAddr`s for `port`.
    pub fn lookup(&self, host: &str, port: u16, now_ms: u64) -> DnsLookupResult {
        let host_norm = host.to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        inner.stats.lookups += 1;

        if let Some(neg) = inner.negative.get(&host_norm).cloned() {
            if now_ms < neg.expires_at_ms {
                let tick = inner.next_tick();
                if let Some(entry) = inner.negative.get_mut(&host_norm) {
                    entry.last_used_tick = tick;
                }
                inner.stats.negative_hits += 1;
                return DnsLookupResult::NegativeHit(neg.reason);
            }
            inner.negative.remove(&host_norm);
            inner.stats.expirations += 1;
        }

        if let Some(rec) = inner.records.get(&host_norm).cloned() {
            if rec.is_expired(now_ms) {
                inner.records.remove(&host_norm);
                inner.stats.expirations += 1;
                inner.stats.misses += 1;
                return DnsLookupResult::Miss;
            }

            let tick = inner.next_tick();
            if let Some(entry) = inner.records.get_mut(&host_norm) {
                entry.last_used_tick = tick;
                entry.hit_count += 1;
            }

            let addrs = rec.interleaved_socket_addrs(port);
            let ttl_remaining_ms = rec.expires_at_ms.saturating_sub(now_ms);
            inner.stats.hits += 1;

            if rec.needs_background_refresh(now_ms) {
                inner.stats.refresh_hints += 1;
                return DnsLookupResult::HitNeedsRefresh {
                    addrs,
                    source: rec.source,
                    ttl_remaining_ms,
                };
            }

            return DnsLookupResult::Hit {
                addrs,
                source: rec.source,
                ttl_remaining_ms,
            };
        }

        inner.stats.misses += 1;
        DnsLookupResult::Miss
    }

    /// Marks a specific IP endpoint as failed (demotes it in Happy Eyeballs ordering).
    pub fn mark_endpoint_failed(&self, host: &str, addr: IpAddr, now_ms: u64) {
        let host_norm = host.to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        if let Some(rec) = inner.records.get_mut(&host_norm)
            && let Some(ep) = rec.endpoints.iter_mut().find(|e| e.addr == addr)
        {
            ep.consecutive_failures = ep.consecutive_failures.saturating_add(1);
            ep.last_failed_at_ms = Some(now_ms);
        }
    }

    /// Marks a specific IP endpoint as healthy and records its observed RTT.
    pub fn mark_endpoint_succeeded(&self, host: &str, addr: IpAddr, rtt_ms: u32) {
        let host_norm = host.to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        if let Some(rec) = inner.records.get_mut(&host_norm)
            && let Some(ep) = rec.endpoints.iter_mut().find(|e| e.addr == addr)
        {
            ep.consecutive_failures = 0;
            ep.last_rtt_ms = Some(rtt_ms);
        }
    }

    /// Enqueues a hostname for speculative `dns-prefetch` if not already cached fresh or queued.
    /// Returns `true` if newly enqueued, `false` if deduplicated or disabled.
    pub fn enqueue_dns_prefetch(&self, host: &str, now_ms: u64) -> bool {
        if !self.config.prefetch_enabled || host.trim().is_empty() {
            return false;
        }
        let host_norm = host.trim().to_ascii_lowercase();
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");

        // Skip if already fresh and not needing refresh
        if let Some(rec) = inner.records.get(&host_norm)
            && !rec.needs_background_refresh(now_ms)
        {
            inner.stats.prefetch_deduped += 1;
            return false;
        }
        if let Some(neg) = inner.negative.get(&host_norm)
            && now_ms < neg.expires_at_ms
        {
            inner.stats.prefetch_deduped += 1;
            return false;
        }
        if inner.prefetch_in_queue.contains(&host_norm) {
            inner.stats.prefetch_deduped += 1;
            return false;
        }
        if inner.prefetch_queue.len() >= self.config.max_pending_prefetches {
            return false;
        }

        inner.prefetch_in_queue.insert(host_norm.clone());
        inner.prefetch_queue.push_back(host_norm);
        inner.stats.prefetch_enqueued += 1;
        true
    }

    /// Pops the next hostname from the DNS prefetch queue.
    pub fn pop_dns_prefetch(&self) -> Option<String> {
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        let host = inner.prefetch_queue.pop_front()?;
        inner.prefetch_in_queue.remove(&host);
        Some(host)
    }

    /// Purges all expired positive and negative DNS entries at `now_ms`.
    pub fn purge_expired(&self, now_ms: u64) -> usize {
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        let before = inner.records.len() + inner.negative.len();
        inner.records.retain(|_, r| !r.is_expired(now_ms));
        inner.negative.retain(|_, n| now_ms < n.expires_at_ms);
        let after = inner.records.len() + inner.negative.len();
        let removed = before.saturating_sub(after);
        inner.stats.expirations += removed as u64;
        removed
    }

    /// Clears all cached DNS records and pending prefetch requests.
    pub fn clear(&self) {
        let mut inner = self.inner.lock().expect("dns cache mutex poisoned");
        inner.records.clear();
        inner.negative.clear();
        inner.prefetch_queue.clear();
        inner.prefetch_in_queue.clear();
    }

    /// Returns a snapshot of DNS cache telemetry.
    pub fn stats(&self) -> DnsCacheStats {
        let inner = self.inner.lock().expect("dns cache mutex poisoned");
        let mut s = inner.stats;
        s.active_hosts = inner.records.len();
        s.active_negative_hosts = inner.negative.len();
        s.pending_prefetch_queue = inner.prefetch_queue.len();
        s
    }
}

// ============================================================================
// L-09: Preconnect Manager & L-06: HTTP/2 Multiplex Connection Reuse Telemetry
// ============================================================================

/// Transport protocol for a warm or active connection slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionProtocol {
    Http1_1,
    Http2,
    Http3,
}

/// Lifecycle state of a connection slot in [`PreconnectManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    /// TCP/TLS handshake in progress (preconnect warming).
    Connecting,
    /// Handshake complete, idle and ready for immediate request dispatch.
    WarmIdle,
    /// Actively serving one or more streams (HTTP/2 multiplexed or HTTP/1.1 in-flight).
    Active,
    /// Graceful shutdown (`GOAWAY` or `Connection: close`); no new streams allowed.
    Draining,
    /// Closed and eligible for removal.
    Closed,
}

/// A managed connection slot tracked by [`PreconnectManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmConnectionSlot {
    pub slot_id: u64,
    pub origin: OriginKey,
    pub endpoint: Option<SocketAddr>,
    pub protocol: ConnectionProtocol,
    pub state: SlotState,
    pub tls_session_resumed: bool,
    pub alpn: Option<String>,
    pub created_at_ms: u64,
    pub last_used_ms: u64,
    pub idle_timeout_ms: u64,
    pub max_concurrent_streams: u32,
    pub active_streams: u32,
    pub total_streams_served: u64,
    pub is_preconnect_warmed: bool,
}

impl WarmConnectionSlot {
    /// Returns `true` if this slot can accept at least one more concurrent stream.
    pub fn can_accept_stream(&self, now_ms: u64) -> bool {
        if matches!(self.state, SlotState::Draining | SlotState::Closed) {
            return false;
        }
        if self.state == SlotState::WarmIdle
            && now_ms.saturating_sub(self.last_used_ms) >= self.idle_timeout_ms
        {
            return false;
        }
        self.active_streams < self.max_concurrent_streams
    }

    /// Returns `true` if this slot is idle and past its idle timeout.
    pub fn is_idle_expired(&self, now_ms: u64) -> bool {
        self.state == SlotState::WarmIdle
            && self.active_streams == 0
            && now_ms.saturating_sub(self.last_used_ms) >= self.idle_timeout_ms
    }
}

/// Configuration for [`PreconnectManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreconnectConfig {
    pub max_h1_connections_per_origin: usize,
    pub max_global_connections: usize,
    pub h2_max_concurrent_streams: u32,
    pub idle_timeout_ms: u64,
}

impl Default for PreconnectConfig {
    fn default() -> Self {
        Self {
            max_h1_connections_per_origin: DEFAULT_MAX_H1_CONNECTIONS_PER_ORIGIN,
            max_global_connections: DEFAULT_MAX_GLOBAL_CONNECTIONS,
            h2_max_concurrent_streams: DEFAULT_H2_MAX_CONCURRENT_STREAMS,
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
        }
    }
}

/// Outcome of calling [`PreconnectManager::preconnect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreconnectOutcome {
    pub origin: OriginKey,
    pub slots_created: Vec<u64>,
    pub already_warm_slots: usize,
    pub h2_multiplex_available: bool,
}

/// Result of acquiring a connection slot for an HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionAcquireResult {
    /// Reused an existing HTTP/2 (or HTTP/3) multiplexed connection.
    ReusedMultiplexed {
        slot_id: u64,
        protocol: ConnectionProtocol,
        active_streams: u32,
    },
    /// Claimed a pre-warmed idle preconnect slot (0-RTT / zero handshake wait).
    ReusedWarmPreconnect {
        slot_id: u64,
        protocol: ConnectionProtocol,
    },
    /// Reused an idle HTTP/1.1 keep-alive connection.
    ReusedKeepAlive { slot_id: u64 },
    /// Opened a brand-new connection slot.
    NewConnectionAllocated {
        slot_id: u64,
        protocol: ConnectionProtocol,
    },
    /// Per-origin or global connection limit reached; caller should queue.
    PoolLimitReached,
}

/// Per-page / per-navigation network telemetry (`L-06`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageNetworkTelemetry {
    pub page_id: u64,
    pub page_url: String,
    pub started_at_ms: u64,
    pub total_requests: u64,
    pub new_connections_opened: u64,
    pub warm_preconnect_hits: u64,
    pub h2_multiplexed_reuses: u64,
    pub h1_keepalive_reuses: u64,
    pub dns_cache_hits: u64,
    pub dns_cache_misses: u64,
    pub speculative_prefetches_started: u64,
    pub speculative_prefetches_used: u64,
    pub speculative_prefetches_cancelled: u64,
}

impl PageNetworkTelemetry {
    /// Creates a new telemetry tracker for `page_id`.
    pub fn new(page_id: u64, page_url: String, started_at_ms: u64) -> Self {
        Self {
            page_id,
            page_url,
            started_at_ms,
            total_requests: 0,
            new_connections_opened: 0,
            warm_preconnect_hits: 0,
            h2_multiplexed_reuses: 0,
            h1_keepalive_reuses: 0,
            dns_cache_hits: 0,
            dns_cache_misses: 0,
            speculative_prefetches_started: 0,
            speculative_prefetches_used: 0,
            speculative_prefetches_cancelled: 0,
        }
    }

    /// Average new connections opened per request on this page (lower is better;
    /// e.g., 1 connection for 20 H2 requests = 0.05).
    pub fn connections_per_request(&self) -> f64 {
        if self.total_requests == 0 {
            return 0.0;
        }
        self.new_connections_opened as f64 / self.total_requests as f64
    }

    /// Total new connections opened during this page load (`L-06`).
    pub fn connections_per_page(&self) -> u64 {
        self.new_connections_opened
    }

    /// Ratio of requests served via HTTP/2 (or H3) multiplexed stream reuse (`L-06`).
    pub fn h2_stream_reuse_ratio(&self) -> f64 {
        if self.total_requests == 0 {
            return 0.0;
        }
        self.h2_multiplexed_reuses as f64 / self.total_requests as f64
    }

    /// Overall connection reuse ratio (H2 multiplex + H1 keep-alive + warm preconnect).
    pub fn connection_reuse_ratio(&self) -> f64 {
        if self.total_requests == 0 {
            return 0.0;
        }
        let reused = self.h2_multiplexed_reuses
            + self.h1_keepalive_reuses
            + self.warm_preconnect_hits;
        reused as f64 / self.total_requests as f64
    }

    /// DNS cache hit ratio for this page.
    pub fn dns_hit_ratio(&self) -> f64 {
        let total = self.dns_cache_hits + self.dns_cache_misses;
        if total == 0 {
            return 0.0;
        }
        self.dns_cache_hits as f64 / total as f64
    }

    /// Speculative prefetch utilization ratio (`used / started`).
    pub fn speculative_hit_ratio(&self) -> f64 {
        if self.speculative_prefetches_started == 0 {
            return 0.0;
        }
        self.speculative_prefetches_used as f64 / self.speculative_prefetches_started as f64
    }
}

/// Global aggregate telemetry across all pages and connection pool lifetime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreconnectPoolStats {
    pub active_slots: usize,
    pub warm_idle_slots: usize,
    pub total_preconnect_calls: u64,
    pub total_slots_warmed: u64,
    pub total_acquires: u64,
    pub h2_multiplex_reuses: u64,
    pub warm_preconnect_reuses: u64,
    pub h1_keepalive_reuses: u64,
    pub new_connections_opened: u64,
    pub idle_evictions: u64,
}

#[derive(Debug)]
struct PreconnectInner {
    slots: HashMap<u64, WarmConnectionSlot>,
    by_origin: HashMap<OriginKey, Vec<u64>>,
    next_slot_id: u64,
    stats: PreconnectPoolStats,
}

impl PreconnectInner {
    fn new() -> Self {
        Self {
            slots: HashMap::new(),
            by_origin: HashMap::new(),
            next_slot_id: 1,
            stats: PreconnectPoolStats::default(),
        }
    }

    fn alloc_slot_id(&mut self) -> u64 {
        let id = self.next_slot_id;
        self.next_slot_id += 1;
        id
    }

    fn remove_slot(&mut self, slot_id: u64) -> Option<WarmConnectionSlot> {
        let slot = self.slots.remove(&slot_id)?;
        if let Some(list) = self.by_origin.get_mut(&slot.origin) {
            list.retain(|&id| id != slot_id);
            if list.is_empty() {
                self.by_origin.remove(&slot.origin);
            }
        }
        Some(slot)
    }

    fn evict_one_idle(&mut self, now_ms: u64) -> bool {
        let victim = self
            .slots
            .iter()
            .filter(|(_, s)| s.active_streams == 0)
            .min_by_key(|(_, s)| (!s.is_idle_expired(now_ms), s.last_used_ms))
            .map(|(&id, _)| id);
        if let Some(id) = victim {
            self.remove_slot(id);
            self.stats.idle_evictions += 1;
            true
        } else {
            false
        }
    }
}

/// Manages warm preconnected socket slots (`L-09`) and HTTP/2 multiplex reuse (`L-06`).
#[derive(Debug)]
pub struct PreconnectManager {
    config: PreconnectConfig,
    inner: Mutex<PreconnectInner>,
}

impl Default for PreconnectManager {
    fn default() -> Self {
        Self::new(PreconnectConfig::default())
    }
}

impl PreconnectManager {
    /// Creates a new [`PreconnectManager`] with the given configuration.
    pub fn new(config: PreconnectConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(PreconnectInner::new()),
        }
    }

    /// Pre-warms up to `requested_slots` connection slots for `origin` (`<link rel="preconnect">`).
    /// For HTTP/2 or HTTP/3, at most 1 multiplexed slot is needed unless none exist.
    pub fn preconnect(
        &self,
        origin: OriginKey,
        protocol_hint: ConnectionProtocol,
        requested_slots: usize,
        now_ms: u64,
    ) -> PreconnectOutcome {
        let mut inner = self.inner.lock().expect("preconnect mutex poisoned");
        inner.stats.total_preconnect_calls += 1;

        let target_slots = match protocol_hint {
            ConnectionProtocol::Http2 | ConnectionProtocol::Http3 => 1,
            ConnectionProtocol::Http1_1 => requested_slots
                .max(1)
                .min(self.config.max_h1_connections_per_origin),
        };

        let existing_ids = inner.by_origin.get(&origin).cloned().unwrap_or_default();
        let mut already_warm = 0usize;
        let mut h2_multiplex_available = false;

        for id in existing_ids {
            if let Some(slot) = inner.slots.get(&id)
                && !matches!(slot.state, SlotState::Draining | SlotState::Closed)
                && !slot.is_idle_expired(now_ms)
            {
                already_warm += 1;
                if matches!(
                    slot.protocol,
                    ConnectionProtocol::Http2 | ConnectionProtocol::Http3
                ) && slot.can_accept_stream(now_ms)
                {
                    h2_multiplex_available = true;
                }
            }
        }

        if h2_multiplex_available || already_warm >= target_slots {
            return PreconnectOutcome {
                origin,
                slots_created: Vec::new(),
                already_warm_slots: already_warm,
                h2_multiplex_available,
            };
        }

        let to_create = target_slots.saturating_sub(already_warm);
        let mut created = Vec::with_capacity(to_create);

        for _ in 0..to_create {
            if inner.slots.len() >= self.config.max_global_connections
                && !inner.evict_one_idle(now_ms)
            {
                break;
            }
            let slot_id = inner.alloc_slot_id();
            let max_streams = match protocol_hint {
                ConnectionProtocol::Http2 | ConnectionProtocol::Http3 => {
                    self.config.h2_max_concurrent_streams
                }
                ConnectionProtocol::Http1_1 => 1,
            };
            let slot = WarmConnectionSlot {
                slot_id,
                origin: origin.clone(),
                endpoint: None,
                protocol: protocol_hint,
                state: SlotState::WarmIdle,
                tls_session_resumed: false,
                alpn: match protocol_hint {
                    ConnectionProtocol::Http2 => Some("h2".to_string()),
                    ConnectionProtocol::Http3 => Some("h3".to_string()),
                    ConnectionProtocol::Http1_1 => Some("http/1.1".to_string()),
                },
                created_at_ms: now_ms,
                last_used_ms: now_ms,
                idle_timeout_ms: self.config.idle_timeout_ms,
                max_concurrent_streams: max_streams,
                active_streams: 0,
                total_streams_served: 0,
                is_preconnect_warmed: true,
            };
            inner.slots.insert(slot_id, slot);
            inner
                .by_origin
                .entry(origin.clone())
                .or_default()
                .push(slot_id);
            inner.stats.total_slots_warmed += 1;
            created.push(slot_id);
        }

        PreconnectOutcome {
            origin,
            slots_created: created,
            already_warm_slots: already_warm,
            h2_multiplex_available: matches!(
                protocol_hint,
                ConnectionProtocol::Http2 | ConnectionProtocol::Http3
            ),
        }
    }

    /// Acquires a connection slot for `origin`, preferring:
    /// 1. Active or idle HTTP/2 / HTTP/3 multiplexed connection (`ReusedMultiplexed`)
    /// 2. Pre-warmed preconnect slot (`ReusedWarmPreconnect`)
    /// 3. Idle HTTP/1.1 keep-alive slot (`ReusedKeepAlive`)
    /// 4. New connection slot (`NewConnectionAllocated`) if within per-origin & global limits.
    pub fn acquire_connection(
        &self,
        origin: &OriginKey,
        preferred_protocol: ConnectionProtocol,
        now_ms: u64,
    ) -> ConnectionAcquireResult {
        let mut inner = self.inner.lock().expect("preconnect mutex poisoned");
        inner.stats.total_acquires += 1;

        let slot_ids = inner.by_origin.get(origin).cloned().unwrap_or_default();

        // 1. Prefer H2/H3 multiplexed slot (even if already serving other streams!)
        for &id in &slot_ids {
            if let Some(slot) = inner.slots.get_mut(&id)
                && matches!(
                    slot.protocol,
                    ConnectionProtocol::Http2 | ConnectionProtocol::Http3
                )
                && slot.can_accept_stream(now_ms)
                && slot.total_streams_served > 0
            {
                slot.active_streams += 1;
                slot.total_streams_served += 1;
                slot.state = SlotState::Active;
                slot.last_used_ms = now_ms;
                let active = slot.active_streams;
                let proto = slot.protocol;
                inner.stats.h2_multiplex_reuses += 1;
                return ConnectionAcquireResult::ReusedMultiplexed {
                    slot_id: id,
                    protocol: proto,
                    active_streams: active,
                };
            }
        }

        // 2. Claim a pre-warmed idle preconnect slot
        for &id in &slot_ids {
            if let Some(slot) = inner.slots.get_mut(&id)
                && slot.state == SlotState::WarmIdle
                && slot.is_preconnect_warmed
                && slot.total_streams_served == 0
                && slot.can_accept_stream(now_ms)
            {
                slot.active_streams += 1;
                slot.total_streams_served += 1;
                slot.state = SlotState::Active;
                slot.last_used_ms = now_ms;
                let proto = slot.protocol;
                inner.stats.warm_preconnect_reuses += 1;
                return ConnectionAcquireResult::ReusedWarmPreconnect {
                    slot_id: id,
                    protocol: proto,
                };
            }
        }

        // 3. Reuse an idle HTTP/1.1 keep-alive connection
        for &id in &slot_ids {
            if let Some(slot) = inner.slots.get_mut(&id)
                && slot.protocol == ConnectionProtocol::Http1_1
                && slot.state == SlotState::WarmIdle
                && slot.active_streams == 0
                && slot.can_accept_stream(now_ms)
            {
                slot.active_streams = 1;
                slot.total_streams_served += 1;
                slot.state = SlotState::Active;
                slot.last_used_ms = now_ms;
                inner.stats.h1_keepalive_reuses += 1;
                return ConnectionAcquireResult::ReusedKeepAlive { slot_id: id };
            }
        }

        // 4. Allocate a new connection slot if per-origin and global limits allow
        let live_for_origin = slot_ids
            .iter()
            .filter(|id| {
                inner
                    .slots
                    .get(id)
                    .is_some_and(|s| !matches!(s.state, SlotState::Closed))
            })
            .count();

        let origin_limit = match preferred_protocol {
            ConnectionProtocol::Http2 | ConnectionProtocol::Http3 => {
                self.config.max_h1_connections_per_origin.max(1)
            }
            ConnectionProtocol::Http1_1 => self.config.max_h1_connections_per_origin,
        };

        if live_for_origin >= origin_limit {
            return ConnectionAcquireResult::PoolLimitReached;
        }

        if inner.slots.len() >= self.config.max_global_connections
            && !inner.evict_one_idle(now_ms)
        {
            return ConnectionAcquireResult::PoolLimitReached;
        }

        let slot_id = inner.alloc_slot_id();
        let max_streams = match preferred_protocol {
            ConnectionProtocol::Http2 | ConnectionProtocol::Http3 => {
                self.config.h2_max_concurrent_streams
            }
            ConnectionProtocol::Http1_1 => 1,
        };
        let slot = WarmConnectionSlot {
            slot_id,
            origin: origin.clone(),
            endpoint: None,
            protocol: preferred_protocol,
            state: SlotState::Active,
            tls_session_resumed: false,
            alpn: None,
            created_at_ms: now_ms,
            last_used_ms: now_ms,
            idle_timeout_ms: self.config.idle_timeout_ms,
            max_concurrent_streams: max_streams,
            active_streams: 1,
            total_streams_served: 1,
            is_preconnect_warmed: false,
        };
        inner.slots.insert(slot_id, slot);
        inner
            .by_origin
            .entry(origin.clone())
            .or_default()
            .push(slot_id);
        inner.stats.new_connections_opened += 1;

        ConnectionAcquireResult::NewConnectionAllocated {
            slot_id,
            protocol: preferred_protocol,
        }
    }

    /// Updates a slot's resolved endpoint, negotiated ALPN, and TLS session resumption flag.
    pub fn mark_slot_connected(
        &self,
        slot_id: u64,
        protocol: ConnectionProtocol,
        alpn: Option<String>,
        endpoint: Option<SocketAddr>,
        tls_session_resumed: bool,
        now_ms: u64,
    ) -> bool {
        let mut inner = self.inner.lock().expect("preconnect mutex poisoned");
        let Some(slot) = inner.slots.get_mut(&slot_id) else {
            return false;
        };
        slot.protocol = protocol;
        slot.alpn = alpn;
        slot.endpoint = endpoint;
        slot.tls_session_resumed = tls_session_resumed;
        slot.max_concurrent_streams = match protocol {
            ConnectionProtocol::Http2 | ConnectionProtocol::Http3 => {
                self.config.h2_max_concurrent_streams
            }
            ConnectionProtocol::Http1_1 => 1,
        };
        if slot.state == SlotState::Connecting {
            slot.state = if slot.active_streams > 0 {
                SlotState::Active
            } else {
                SlotState::WarmIdle
            };
        }
        slot.last_used_ms = now_ms;
        true
    }

    /// Releases a stream on `slot_id`. If `keep_alive` is `false`, transitions to `Closed`
    /// and removes the slot when `active_streams` reaches 0.
    pub fn release_stream(&self, slot_id: u64, keep_alive: bool, now_ms: u64) -> bool {
        let mut inner = self.inner.lock().expect("preconnect mutex poisoned");
        let Some(slot) = inner.slots.get_mut(&slot_id) else {
            return false;
        };
        slot.active_streams = slot.active_streams.saturating_sub(1);
        slot.last_used_ms = now_ms;

        if !keep_alive {
            if slot.active_streams == 0 {
                inner.remove_slot(slot_id);
            } else {
                slot.state = SlotState::Draining;
            }
            return true;
        }

        if slot.active_streams == 0 && slot.state != SlotState::Draining {
            slot.state = SlotState::WarmIdle;
        }
        true
    }

    /// Evicts all idle connection slots whose idle timeout has elapsed at `now_ms`.
    pub fn evict_idle(&self, now_ms: u64) -> usize {
        let mut inner = self.inner.lock().expect("preconnect mutex poisoned");
        let expired: Vec<u64> = inner
            .slots
            .iter()
            .filter(|(_, s)| s.is_idle_expired(now_ms))
            .map(|(&id, _)| id)
            .collect();
        let count = expired.len();
        for id in expired {
            inner.remove_slot(id);
            inner.stats.idle_evictions += 1;
        }
        count
    }

    /// Returns all currently tracked slots for `origin`.
    pub fn slots_for_origin(&self, origin: &OriginKey) -> Vec<WarmConnectionSlot> {
        let inner = self.inner.lock().expect("preconnect mutex poisoned");
        let Some(ids) = inner.by_origin.get(origin) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| inner.slots.get(id).cloned())
            .collect()
    }

    /// Returns a snapshot of connection pool telemetry.
    pub fn stats(&self) -> PreconnectPoolStats {
        let inner = self.inner.lock().expect("preconnect mutex poisoned");
        let mut s = inner.stats;
        s.active_slots = inner.slots.len();
        s.warm_idle_slots = inner
            .slots
            .values()
            .filter(|slot| slot.state == SlotState::WarmIdle)
            .count();
        s
    }
}

// ============================================================================
// L-19: Speculative Prefetch Queue (Touch-Down Link Prefetch + Cancel-on-Release)
// ============================================================================

/// Priority level for speculative link prefetching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PrefetchPriority {
    /// Viewport or `<link rel="prefetch">` hint.
    Low = 1,
    /// Hover intent (`mouseover` dwell).
    Medium = 2,
    /// Touch-down / pointer-down (`pointerdown` / `touchstart`).
    High = 3,
    /// Explicit prerender / critical next-navigation hint.
    Critical = 4,
}

/// Lifecycle state of a speculative prefetch request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchState {
    Queued,
    InFlight,
    Completed,
    Cancelled,
    Failed,
    Expired,
    Committed,
}

/// Reason a speculative prefetch was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancellationReason {
    /// User released pointer / lifted finger without triggering a click (`L-19`).
    PointerReleaseWithoutClick,
    /// User moved pointer away or scrolled before click.
    PointerCancelOrScroll,
    /// Navigation started to a different URL.
    NavigatedElsewhere,
    /// Queue capacity eviction.
    QueueEvicted,
    /// Explicit caller cancellation.
    Explicit,
}

/// Opaque handle identifying a speculative prefetch entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PrefetchToken(pub u64);

/// Entry tracked inside [`SpeculativePrefetchQueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeculativePrefetchEntry {
    pub token: PrefetchToken,
    pub url: String,
    pub origin: Option<OriginKey>,
    pub initiator_origin: Option<OriginKey>,
    pub priority: PrefetchPriority,
    pub state: PrefetchState,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub expires_at_ms: u64,
    pub sequence_no: u64,
    pub bytes_prefetched: usize,
    pub cancellation_reason: Option<CancellationReason>,
    pub failure_reason: Option<String>,
}

/// Result of committing a speculative prefetch on `click`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefetchCommitResult {
    /// Prefetch already finished; caller can use the prefetched payload immediately.
    CompletedHit {
        url: String,
        bytes_prefetched: usize,
    },
    /// Prefetch is currently in-flight; caller should attach to the active request.
    InFlightAttach { url: String },
    /// Prefetch was still queued; caller should promote it to a foreground navigation.
    PromotedFromQueue { url: String },
    /// Token was cancelled, expired, failed, or unknown; caller must issue a fresh fetch.
    NotUsable(Option<PrefetchState>),
}

/// Configuration for [`SpeculativePrefetchQueue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeculativePrefetchConfig {
    pub max_concurrent_in_flight: usize,
    pub max_per_origin_in_flight: usize,
    pub max_queued: usize,
    pub prefetch_ttl_ms: u64,
    pub max_retained_history: usize,
}

impl Default for SpeculativePrefetchConfig {
    fn default() -> Self {
        Self {
            max_concurrent_in_flight: DEFAULT_MAX_CONCURRENT_PREFETCHES,
            max_per_origin_in_flight: 2,
            max_queued: DEFAULT_MAX_QUEUED_PREFETCHES,
            prefetch_ttl_ms: DEFAULT_PREFETCH_TTL_MS,
            max_retained_history: 256,
        }
    }
}

/// Telemetry counters for [`SpeculativePrefetchQueue`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpeculativePrefetchStats {
    pub enqueued: u64,
    pub deduped: u64,
    pub started: u64,
    pub completed: u64,
    pub cancelled: u64,
    pub cancelled_on_release: u64,
    pub failed: u64,
    pub expired: u64,
    pub committed_hits: u64,
    pub queued_count: usize,
    pub in_flight_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeapItem {
    priority: PrefetchPriority,
    sequence_no: u64,
    token: PrefetchToken,
}

impl Ord for HeapItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| other.sequence_no.cmp(&self.sequence_no))
    }
}

impl PartialOrd for HeapItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug)]
struct PrefetchQueueInner {
    entries: HashMap<PrefetchToken, SpeculativePrefetchEntry>,
    active_by_url: HashMap<String, PrefetchToken>,
    heap: BinaryHeap<HeapItem>,
    history_order: VecDeque<PrefetchToken>,
    next_token: u64,
    next_seq: u64,
    stats: SpeculativePrefetchStats,
}

impl PrefetchQueueInner {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            active_by_url: HashMap::new(),
            heap: BinaryHeap::new(),
            history_order: VecDeque::new(),
            next_token: 1,
            next_seq: 1,
            stats: SpeculativePrefetchStats::default(),
        }
    }

    fn alloc_token(&mut self) -> PrefetchToken {
        let t = PrefetchToken(self.next_token);
        self.next_token += 1;
        t
    }

    fn alloc_seq(&mut self) -> u64 {
        let s = self.next_seq;
        self.next_seq += 1;
        s
    }

    fn in_flight_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.state == PrefetchState::InFlight)
            .count()
    }

    fn in_flight_for_origin(&self, origin: &OriginKey) -> usize {
        self.entries
            .values()
            .filter(|e| e.state == PrefetchState::InFlight && e.origin.as_ref() == Some(origin))
            .count()
    }

    fn queued_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.state == PrefetchState::Queued)
            .count()
    }

    fn prune_history(&mut self, max_retained: usize) {
        while self.entries.len() > max_retained {
            let Some(old_tok) = self.history_order.pop_front() else {
                break;
            };
            let is_terminal = self.entries.get(&old_tok).is_some_and(|e| {
                matches!(
                    e.state,
                    PrefetchState::Cancelled
                        | PrefetchState::Failed
                        | PrefetchState::Expired
                        | PrefetchState::Committed
                )
            });
            if is_terminal {
                if let Some(removed) = self.entries.remove(&old_tok)
                    && self.active_by_url.get(&removed.url) == Some(&old_tok)
                {
                    self.active_by_url.remove(&removed.url);
                }
            } else {
                self.history_order.push_back(old_tok);
                break;
            }
        }
    }
}

/// Priority-ordered speculative link prefetch queue (`L-19`) supporting `pointerdown`
/// prefetching and immediate `cancel_on_release` when a pointer/touch release is not a click.
#[derive(Debug)]
pub struct SpeculativePrefetchQueue {
    config: SpeculativePrefetchConfig,
    inner: Mutex<PrefetchQueueInner>,
}

impl Default for SpeculativePrefetchQueue {
    fn default() -> Self {
        Self::new(SpeculativePrefetchConfig::default())
    }
}

impl SpeculativePrefetchQueue {
    /// Creates a new [`SpeculativePrefetchQueue`] with the given configuration.
    pub fn new(config: SpeculativePrefetchConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(PrefetchQueueInner::new()),
        }
    }

    /// Enqueues a speculative prefetch on `pointerdown` / `touchstart` (or lower priority hint).
    /// If the URL is already queued, in-flight, or completed & unexpired, promotes its priority
    /// if needed and returns the existing [`PrefetchToken`].
    pub fn enqueue(
        &self,
        url: &str,
        initiator_origin: Option<OriginKey>,
        priority: PrefetchPriority,
        now_ms: u64,
    ) -> PrefetchToken {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");

        if let Some(&existing_tok) = inner.active_by_url.get(url) {
            let still_usable = inner.entries.get(&existing_tok).is_some_and(|e| {
                match e.state {
                    PrefetchState::Queued | PrefetchState::InFlight => true,
                    PrefetchState::Completed => now_ms < e.expires_at_ms,
                    _ => false,
                }
            });
            if still_usable {
                let mut promoted = false;
                if let Some(entry) = inner.entries.get_mut(&existing_tok)
                    && priority > entry.priority
                    && entry.state == PrefetchState::Queued
                {
                    entry.priority = priority;
                    entry.updated_at_ms = now_ms;
                    promoted = true;
                }
                if promoted {
                    let seq = inner.alloc_seq();
                    if let Some(entry) = inner.entries.get_mut(&existing_tok) {
                        entry.sequence_no = seq;
                    }
                    inner.heap.push(HeapItem {
                        priority,
                        sequence_no: seq,
                        token: existing_tok,
                    });
                }
                inner.stats.deduped += 1;
                return existing_tok;
            }
            inner.active_by_url.remove(url);
        }

        // Enforce queue limit by evicting lowest-priority queued item if full.
        if inner.queued_count() >= self.config.max_queued {
            let lowest_queued = inner
                .entries
                .values()
                .filter(|e| e.state == PrefetchState::Queued)
                .min_by_key(|e| (e.priority, std::cmp::Reverse(e.sequence_no)))
                .map(|e| e.token);
            if let Some(vic_tok) = lowest_queued
                && let Some(vic) = inner.entries.get_mut(&vic_tok)
            {
                vic.state = PrefetchState::Cancelled;
                vic.cancellation_reason = Some(CancellationReason::QueueEvicted);
                vic.updated_at_ms = now_ms;
                let vic_url = vic.url.clone();
                inner.active_by_url.remove(&vic_url);
                inner.stats.cancelled += 1;
            }
        }

        let token = inner.alloc_token();
        let seq = inner.alloc_seq();
        let origin = OriginKey::from_url(url);
        let entry = SpeculativePrefetchEntry {
            token,
            url: url.to_string(),
            origin,
            initiator_origin,
            priority,
            state: PrefetchState::Queued,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(self.config.prefetch_ttl_ms),
            sequence_no: seq,
            bytes_prefetched: 0,
            cancellation_reason: None,
            failure_reason: None,
        };

        inner.entries.insert(token, entry);
        inner.active_by_url.insert(url.to_string(), token);
        inner.heap.push(HeapItem {
            priority,
            sequence_no: seq,
            token,
        });
        inner.history_order.push_back(token);
        inner.stats.enqueued += 1;
        inner.prune_history(self.config.max_retained_history);

        token
    }

    /// Pops the highest-priority ready entry and transitions it to [`PrefetchState::InFlight`],
    /// respecting global and per-origin concurrency limits.
    pub fn pop_next_ready(&self, now_ms: u64) -> Option<SpeculativePrefetchEntry> {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        if inner.in_flight_count() >= self.config.max_concurrent_in_flight {
            return None;
        }

        let mut deferred = Vec::new();
        let mut selected: Option<SpeculativePrefetchEntry> = None;

        while let Some(item) = inner.heap.pop() {
            let Some(entry) = inner.entries.get(&item.token).cloned() else {
                continue;
            };
            // Skip stale heap entries from priority promotions or cancelled/completed items
            if entry.state != PrefetchState::Queued || entry.sequence_no != item.sequence_no {
                continue;
            }
            if now_ms >= entry.expires_at_ms {
                if let Some(e) = inner.entries.get_mut(&item.token) {
                    e.state = PrefetchState::Expired;
                    e.updated_at_ms = now_ms;
                }
                inner.active_by_url.remove(&entry.url);
                inner.stats.expired += 1;
                continue;
            }
            if let Some(ref origin) = entry.origin
                && inner.in_flight_for_origin(origin) >= self.config.max_per_origin_in_flight
            {
                deferred.push(item);
                continue;
            }

            if let Some(e) = inner.entries.get_mut(&item.token) {
                e.state = PrefetchState::InFlight;
                e.updated_at_ms = now_ms;
                selected = Some(e.clone());
            }
            inner.stats.started += 1;
            break;
        }

        for item in deferred {
            inner.heap.push(item);
        }

        selected
    }

    /// Marks an in-flight prefetch as completed. Returns `false` if it was already cancelled.
    pub fn mark_completed(&self, token: PrefetchToken, bytes_prefetched: usize, now_ms: u64) -> bool {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let Some(entry) = inner.entries.get_mut(&token) else {
            return false;
        };
        if entry.state != PrefetchState::InFlight {
            return false;
        }
        entry.state = PrefetchState::Completed;
        entry.bytes_prefetched = bytes_prefetched;
        entry.updated_at_ms = now_ms;
        entry.expires_at_ms = now_ms.saturating_add(self.config.prefetch_ttl_ms);
        inner.stats.completed += 1;
        true
    }

    /// Marks an in-flight prefetch as failed.
    pub fn mark_failed(&self, token: PrefetchToken, reason: &str, now_ms: u64) -> bool {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let url_to_remove = {
            let Some(entry) = inner.entries.get_mut(&token) else {
                return false;
            };
            if !matches!(entry.state, PrefetchState::Queued | PrefetchState::InFlight) {
                return false;
            }
            entry.state = PrefetchState::Failed;
            entry.failure_reason = Some(reason.to_string());
            entry.updated_at_ms = now_ms;
            entry.url.clone()
        };
        inner.active_by_url.remove(&url_to_remove);
        inner.stats.failed += 1;
        true
    }

    /// Cancels a speculative prefetch on pointer/touch release without click (`L-19`).
    /// Returns `true` if the prefetch was active (`Queued` or `InFlight`) and is now cancelled.
    pub fn cancel_on_release(&self, token: PrefetchToken, now_ms: u64) -> bool {
        self.cancel(token, CancellationReason::PointerReleaseWithoutClick, now_ms)
    }

    /// Cancels a speculative prefetch with the specified [`CancellationReason`].
    pub fn cancel(
        &self,
        token: PrefetchToken,
        reason: CancellationReason,
        now_ms: u64,
    ) -> bool {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let url_to_remove = {
            let Some(entry) = inner.entries.get_mut(&token) else {
                return false;
            };
            if !matches!(entry.state, PrefetchState::Queued | PrefetchState::InFlight) {
                return false;
            }
            entry.state = PrefetchState::Cancelled;
            entry.cancellation_reason = Some(reason);
            entry.updated_at_ms = now_ms;
            entry.url.clone()
        };
        if inner.active_by_url.get(&url_to_remove) == Some(&token) {
            inner.active_by_url.remove(&url_to_remove);
        }
        inner.stats.cancelled += 1;
        if reason == CancellationReason::PointerReleaseWithoutClick {
            inner.stats.cancelled_on_release += 1;
        }
        true
    }

    /// Cancels all queued and in-flight speculative prefetches (e.g. when navigating elsewhere).
    pub fn cancel_all(&self, reason: CancellationReason, now_ms: u64) -> usize {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let tokens: Vec<PrefetchToken> = inner
            .entries
            .iter()
            .filter(|(_, e)| matches!(e.state, PrefetchState::Queued | PrefetchState::InFlight))
            .map(|(&t, _)| t)
            .collect();
        let count = tokens.len();
        for tok in tokens {
            if let Some(entry) = inner.entries.get_mut(&tok) {
                entry.state = PrefetchState::Cancelled;
                entry.cancellation_reason = Some(reason);
                entry.updated_at_ms = now_ms;
                let url = entry.url.clone();
                if inner.active_by_url.get(&url) == Some(&tok) {
                    inner.active_by_url.remove(&url);
                }
                inner.stats.cancelled += 1;
                if reason == CancellationReason::PointerReleaseWithoutClick {
                    inner.stats.cancelled_on_release += 1;
                }
            }
        }
        count
    }

    /// Commits a speculative prefetch when the user completes a `click` on the link.
    pub fn commit_on_click(&self, token: PrefetchToken, now_ms: u64) -> PrefetchCommitResult {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let Some(entry) = inner.entries.get(&token).cloned() else {
            return PrefetchCommitResult::NotUsable(None);
        };

        if now_ms >= entry.expires_at_ms
            && matches!(entry.state, PrefetchState::Queued | PrefetchState::Completed)
        {
            if let Some(e) = inner.entries.get_mut(&token) {
                e.state = PrefetchState::Expired;
                e.updated_at_ms = now_ms;
            }
            inner.active_by_url.remove(&entry.url);
            inner.stats.expired += 1;
            return PrefetchCommitResult::NotUsable(Some(PrefetchState::Expired));
        }

        match entry.state {
            PrefetchState::Completed => {
                if let Some(e) = inner.entries.get_mut(&token) {
                    e.state = PrefetchState::Committed;
                    e.updated_at_ms = now_ms;
                }
                inner.active_by_url.remove(&entry.url);
                inner.stats.committed_hits += 1;
                PrefetchCommitResult::CompletedHit {
                    url: entry.url,
                    bytes_prefetched: entry.bytes_prefetched,
                }
            }
            PrefetchState::InFlight => {
                inner.stats.committed_hits += 1;
                PrefetchCommitResult::InFlightAttach { url: entry.url }
            }
            PrefetchState::Queued => {
                if let Some(e) = inner.entries.get_mut(&token) {
                    e.state = PrefetchState::Committed;
                    e.updated_at_ms = now_ms;
                }
                inner.active_by_url.remove(&entry.url);
                inner.stats.committed_hits += 1;
                PrefetchCommitResult::PromotedFromQueue { url: entry.url }
            }
            other => PrefetchCommitResult::NotUsable(Some(other)),
        }
    }

    /// Returns `true` if `token` has been cancelled (in-flight workers poll this to abort early).
    pub fn is_cancelled(&self, token: PrefetchToken) -> bool {
        let inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        inner
            .entries
            .get(&token)
            .is_some_and(|e| e.state == PrefetchState::Cancelled)
    }

    /// Returns a snapshot of the entry for `token`.
    pub fn get(&self, token: PrefetchToken) -> Option<SpeculativePrefetchEntry> {
        let inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        inner.entries.get(&token).cloned()
    }

    /// Expires all queued/completed prefetches whose TTL has elapsed at `now_ms`.
    pub fn purge_expired(&self, now_ms: u64) -> usize {
        let mut inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let expired_tokens: Vec<PrefetchToken> = inner
            .entries
            .iter()
            .filter(|(_, e)| {
                matches!(e.state, PrefetchState::Queued | PrefetchState::Completed)
                    && now_ms >= e.expires_at_ms
            })
            .map(|(&t, _)| t)
            .collect();
        let count = expired_tokens.len();
        for tok in expired_tokens {
            if let Some(e) = inner.entries.get_mut(&tok) {
                e.state = PrefetchState::Expired;
                e.updated_at_ms = now_ms;
                let url = e.url.clone();
                if inner.active_by_url.get(&url) == Some(&tok) {
                    inner.active_by_url.remove(&url);
                }
                inner.stats.expired += 1;
            }
        }
        count
    }

    /// Returns a snapshot of speculative prefetch queue telemetry.
    pub fn stats(&self) -> SpeculativePrefetchStats {
        let inner = self.inner.lock().expect("prefetch queue mutex poisoned");
        let mut s = inner.stats;
        s.queued_count = inner.queued_count();
        s.in_flight_count = inner.in_flight_count();
        s
    }
}

// ============================================================================
// Unified NavigationPredictor Coordinator
// ============================================================================

/// Link hint parsed from HTML `<link rel="...">` or HTTP `Link:` headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceHint {
    DnsPrefetch(String),
    Preconnect {
        url: String,
        cross_origin: bool,
    },
    Prefetch(String),
}

/// Coordinates [`DnsPrefetchCache`], [`PreconnectManager`], [`SpeculativePrefetchQueue`],
/// and [`PageNetworkTelemetry`] across page navigations.
#[derive(Debug)]
pub struct NavigationPredictor {
    pub dns_cache: DnsPrefetchCache,
    pub preconnect_manager: PreconnectManager,
    pub prefetch_queue: SpeculativePrefetchQueue,
    current_page: Mutex<Option<PageNetworkTelemetry>>,
    next_page_id: Mutex<u64>,
}

impl Default for NavigationPredictor {
    fn default() -> Self {
        Self::new(
            DnsCacheConfig::default(),
            PreconnectConfig::default(),
            SpeculativePrefetchConfig::default(),
        )
    }
}

impl NavigationPredictor {
    /// Creates a new [`NavigationPredictor`] with custom component configurations.
    pub fn new(
        dns_config: DnsCacheConfig,
        preconnect_config: PreconnectConfig,
        prefetch_config: SpeculativePrefetchConfig,
    ) -> Self {
        Self {
            dns_cache: DnsPrefetchCache::new(dns_config),
            preconnect_manager: PreconnectManager::new(preconnect_config),
            prefetch_queue: SpeculativePrefetchQueue::new(prefetch_config),
            current_page: Mutex::new(None),
            next_page_id: Mutex::new(1),
        }
    }

    /// Begins tracking telemetry for a new page navigation.
    pub fn begin_navigation(&self, page_url: &str, now_ms: u64) -> u64 {
        let page_id = {
            let mut id_guard = self.next_page_id.lock().expect("page id mutex poisoned");
            let id = *id_guard;
            *id_guard += 1;
            id
        };
        let mut page_guard = self.current_page.lock().expect("page telemetry mutex poisoned");
        *page_guard = Some(PageNetworkTelemetry::new(
            page_id,
            page_url.to_string(),
            now_ms,
        ));
        page_id
    }

    /// Processes `<link rel="dns-prefetch">`, `<link rel="preconnect">`, and `<link rel="prefetch">` hints.
    pub fn process_link_hints(
        &self,
        hints: &[ResourceHint],
        initiator_origin: Option<&OriginKey>,
        now_ms: u64,
    ) {
        for hint in hints {
            match hint {
                ResourceHint::DnsPrefetch(url_or_host) => {
                    let host = OriginKey::from_url(url_or_host)
                        .map(|o| o.host)
                        .unwrap_or_else(|| url_or_host.clone());
                    self.dns_cache.enqueue_dns_prefetch(&host, now_ms);
                }
                ResourceHint::Preconnect { url, .. } => {
                    if let Some(origin) = OriginKey::from_url(url) {
                        self.dns_cache.enqueue_dns_prefetch(&origin.host, now_ms);
                        self.preconnect_manager.preconnect(
                            origin,
                            ConnectionProtocol::Http2,
                            1,
                            now_ms,
                        );
                    }
                }
                ResourceHint::Prefetch(url) => {
                    if let Some(origin) = OriginKey::from_url(url) {
                        self.dns_cache.enqueue_dns_prefetch(&origin.host, now_ms);
                    }
                    self.prefetch_queue.enqueue(
                        url,
                        initiator_origin.cloned(),
                        PrefetchPriority::Low,
                        now_ms,
                    );
                }
            }
        }
    }

    /// Handles a `pointerdown` / `touchstart` event on a link: warms DNS, preconnects origin,
    /// and enqueues a high-priority speculative prefetch (`L-19`).
    pub fn on_pointer_down(
        &self,
        url: &str,
        initiator_origin: Option<OriginKey>,
        now_ms: u64,
    ) -> PrefetchToken {
        if let Some(origin) = OriginKey::from_url(url) {
            self.dns_cache.enqueue_dns_prefetch(&origin.host, now_ms);
            self.preconnect_manager
                .preconnect(origin, ConnectionProtocol::Http2, 1, now_ms);
        }
        let token = self
            .prefetch_queue
            .enqueue(url, initiator_origin, PrefetchPriority::High, now_ms);
        if let Some(ref mut page) = *self.current_page.lock().expect("page telemetry mutex poisoned") {
            page.speculative_prefetches_started += 1;
        }
        token
    }

    /// Handles pointer/touch release without click (`L-19`), cancelling the speculative prefetch.
    pub fn on_pointer_release_without_click(&self, token: PrefetchToken, now_ms: u64) -> bool {
        let cancelled = self.prefetch_queue.cancel_on_release(token, now_ms);
        if cancelled
            && let Some(ref mut page) =
                *self.current_page.lock().expect("page telemetry mutex poisoned")
        {
            page.speculative_prefetches_cancelled += 1;
        }
        cancelled
    }

    /// Handles a `click` navigation on a previously pointer-downed link.
    pub fn on_click_navigate(&self, token: PrefetchToken, now_ms: u64) -> PrefetchCommitResult {
        let res = self.prefetch_queue.commit_on_click(token, now_ms);
        if matches!(
            res,
            PrefetchCommitResult::CompletedHit { .. }
                | PrefetchCommitResult::InFlightAttach { .. }
                | PrefetchCommitResult::PromotedFromQueue { .. }
        ) && let Some(ref mut page) =
            *self.current_page.lock().expect("page telemetry mutex poisoned")
        {
            page.speculative_prefetches_used += 1;
        }
        res
    }

    /// Dispatches a subresource request for the current page, updating DNS, connection reuse,
    /// and `L-06` telemetry (`connections_per_page`, `h2_stream_reuse_ratio`).
    pub fn acquire_for_request(
        &self,
        origin: &OriginKey,
        preferred_protocol: ConnectionProtocol,
        now_ms: u64,
    ) -> (DnsLookupResult, ConnectionAcquireResult) {
        let dns_res = self.dns_cache.lookup(&origin.host, origin.port, now_ms);
        let conn_res =
            self.preconnect_manager
                .acquire_connection(origin, preferred_protocol, now_ms);

        if let Some(ref mut page) = *self.current_page.lock().expect("page telemetry mutex poisoned") {
            page.total_requests += 1;
            match dns_res {
                DnsLookupResult::Hit { .. } | DnsLookupResult::HitNeedsRefresh { .. } => {
                    page.dns_cache_hits += 1;
                }
                DnsLookupResult::NegativeHit(_) | DnsLookupResult::Miss => {
                    page.dns_cache_misses += 1;
                }
            }
            match conn_res {
                ConnectionAcquireResult::ReusedMultiplexed { .. } => {
                    page.h2_multiplexed_reuses += 1;
                }
                ConnectionAcquireResult::ReusedWarmPreconnect { .. } => {
                    page.warm_preconnect_hits += 1;
                }
                ConnectionAcquireResult::ReusedKeepAlive { .. } => {
                    page.h1_keepalive_reuses += 1;
                }
                ConnectionAcquireResult::NewConnectionAllocated { .. } => {
                    page.new_connections_opened += 1;
                }
                ConnectionAcquireResult::PoolLimitReached => {}
            }
        }

        (dns_res, conn_res)
    }

    /// Returns a snapshot of the current page's network telemetry (`L-06`).
    pub fn current_page_telemetry(&self) -> Option<PageNetworkTelemetry> {
        self.current_page
            .lock()
            .expect("page telemetry mutex poisoned")
            .clone()
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_key_parses_ipv4_ipv6_and_default_ports() {
        let o1 = OriginKey::from_url("https://Example.COM/app.js").unwrap();
        assert_eq!(o1.scheme, "https");
        assert_eq!(o1.host, "example.com");
        assert_eq!(o1.port, 443);

        let o2 = OriginKey::from_url("http://[::1]:8080/test").unwrap();
        assert_eq!(o2.host, "::1");
        assert_eq!(o2.port, 8080);
    }

    #[test]
    fn happy_eyeballs_interleaves_v6_and_v4() {
        let cache = DnsPrefetchCache::default();
        cache.insert(
            "dual.example",
            vec![
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                IpAddr::V6(Ipv6Addr::new(0x2606, 0x2800, 0x220, 1, 0, 0, 0, 1)),
            ],
            60_000,
            DnsSource::Doh,
            vec![],
            1_000,
        );

        match cache.lookup("dual.example", 443, 2_000) {
            DnsLookupResult::Hit { addrs, .. } => {
                assert_eq!(addrs.len(), 2);
                assert!(addrs[0].is_ipv6());
                assert!(addrs[1].is_ipv4());
            }
            other => panic!("expected Hit, got {other:?}"),
        }
    }
}
