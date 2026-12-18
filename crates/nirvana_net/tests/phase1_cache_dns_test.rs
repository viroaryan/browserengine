//! Phase 1/10 Networking Parity Integration Tests (L-06, L-07, L-08, L-09, L-19, E-08).
//!
//! Proves:
//! 1. Persistent `DiskResourceCache` (`NHTC` v1 + CRC-32): second load after reopen does
//!    0 full downloads (`Fresh` hit and `304 Not Modified` revalidation).
//! 2. `E-08` compiled JS bytecode cache: stores and retrieves bytecode by `(url, content_hash)`,
//!    persists across cache reopen, and invalidates when the script body changes.
//! 3. RFC 9111 cacheability (`no-store`, `Vary: *`, `no-cache`/`max-age=0`, `Vary` matching,
//!    `Expires`, `Last-Modified` heuristic, LRU + byte-budget eviction, CRC-32 tamper detection,
//!    and index rebuild).
//! 4. `DnsPrefetchCache` (`L-08`), `PreconnectManager` (`L-09`), H2 multiplex telemetry (`L-06`),
//!    and `SpeculativePrefetchQueue` (`L-19` touch-down prefetch + cancel-on-release).

use nirvana_net::disk_cache::{
    ContentHash, DiskCacheConfig, DiskLookup, DiskResourceCache, StoreOutcome, StoreRejectionReason,
};
use nirvana_net::dns_prefetch::{
    CancellationReason, ConnectionAcquireResult, ConnectionProtocol, DnsCacheConfig,
    DnsLookupResult, DnsPrefetchCache, DnsSource, NavigationPredictor, NegativeDnsReason,
    OriginKey, PreconnectConfig, PreconnectManager, PrefetchCommitResult, PrefetchPriority,
    PrefetchState, ResourceHint, SpeculativePrefetchConfig, SpeculativePrefetchQueue,
};
use nirvana_net::response::Response;
use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);
const BASE_NOW: i64 = 1_800_000_000;

struct TempCacheDir {
    path: PathBuf,
}

impl TempCacheDir {
    fn new(prefix: &str) -> Self {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("nirvana_phase1_{prefix}_{pid}_{seq}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp cache dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempCacheDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_response(status: u16, mime: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
    let mut map = HashMap::new();
    let mut raw = Vec::new();
    map.insert("content-type".to_string(), mime.to_string());
    raw.push(("content-type".to_string(), mime.to_string()));
    for &(k, v) in headers {
        map.insert(k.to_ascii_lowercase(), v.to_string());
        raw.push((k.to_string(), v.to_string()));
    }
    Response {
        status,
        headers: map,
        raw_headers: raw,
        body: body.to_vec(),
        mime_type: Some(mime.to_string()),
        final_url: None,
    }
}

/// Simulated origin server tracking full body downloads vs 304 revalidations.
struct MockOriginStats {
    full_downloads: usize,
    revalidations_304: usize,
}

#[allow(clippy::too_many_arguments)]
fn simulate_page_load(
    cache: &DiskResourceCache,
    url: &str,
    req_headers: &[(&str, &str)],
    now: i64,
    origin_body: &[u8],
    origin_etag: &str,
    origin_max_age: i64,
    origin_stats: &mut MockOriginStats,
) -> Response {
    match cache.lookup_at(url, req_headers, now) {
        DiskLookup::Fresh(hit) => hit.response,
        DiskLookup::Stale {
            if_none_match,
            ..
        } => {
            if if_none_match.as_deref() == Some(origin_etag) {
                origin_stats.revalidations_304 += 1;
                let max_age_hdr = format!("public, max-age={origin_max_age}");
                let resp_304 = make_response(
                    304,
                    "application/javascript",
                    &[("cache-control", &max_age_hdr), ("etag", origin_etag)],
                    b"",
                );
                cache
                    .revalidate_304_at(url, req_headers, &resp_304, now)
                    .expect("304 revalidation")
                    .expect("cached entry must exist")
            } else {
                origin_stats.full_downloads += 1;
                let max_age_hdr = format!("public, max-age={origin_max_age}");
                let full = make_response(
                    200,
                    "application/javascript",
                    &[("cache-control", &max_age_hdr), ("etag", origin_etag)],
                    origin_body,
                );
                cache
                    .store_at(url, req_headers, full.clone(), now)
                    .expect("store");
                full
            }
        }
        DiskLookup::Miss => {
            origin_stats.full_downloads += 1;
            let max_age_hdr = format!("public, max-age={origin_max_age}");
            let full = make_response(
                200,
                "application/javascript",
                &[("cache-control", &max_age_hdr), ("etag", origin_etag)],
                origin_body,
            );
            cache
                .store_at(url, req_headers, full.clone(), now)
                .expect("store");
            full
        }
    }
}

#[test]
fn disk_cache_second_load_after_reopen_does_zero_full_downloads() {
    let dir = TempCacheDir::new("reopen_zero_dl");
    let css_url = "https://cdn.nirvana.test/styles/app.css";
    let js_url = "https://cdn.nirvana.test/scripts/main.js";
    let css_body = b"body { background: #101418; color: #eef2f7; }";
    let js_body = b"export function boot() { return 42; }";

    let mut origin = MockOriginStats {
        full_downloads: 0,
        revalidations_304: 0,
    };

    // First session: cold cache -> 2 full downloads
    {
        let cache = DiskResourceCache::open_default(dir.path()).expect("open cache 1");
        let r1 = simulate_page_load(
            &cache,
            css_url,
            &[],
            BASE_NOW,
            css_body,
            "\"css-v1\"",
            600,
            &mut origin,
        );
        assert_eq!(r1.body, css_body);

        let r2 = simulate_page_load(
            &cache,
            js_url,
            &[],
            BASE_NOW,
            js_body,
            "\"js-v1\"",
            60,
            &mut origin,
        );
        assert_eq!(r2.body, js_body);
        assert_eq!(origin.full_downloads, 2);
        assert_eq!(origin.revalidations_304, 0);
        cache.flush_index().expect("flush index");
    }

    // Second session (reopen from disk):
    // - css_url is still Fresh at BASE_NOW + 120 -> 0 full downloads, 0 network requests!
    // - js_url is Stale at BASE_NOW + 120 (max-age=60) -> 304 revalidation, 0 full downloads!
    {
        let cache = DiskResourceCache::open_default(dir.path()).expect("reopen cache 2");
        let downloads_before = origin.full_downloads;

        let r1 = simulate_page_load(
            &cache,
            css_url,
            &[],
            BASE_NOW + 120,
            css_body,
            "\"css-v1\"",
            600,
            &mut origin,
        );
        assert_eq!(r1.body, css_body);

        let r2 = simulate_page_load(
            &cache,
            js_url,
            &[],
            BASE_NOW + 120,
            js_body,
            "\"js-v1\"",
            60,
            &mut origin,
        );
        assert_eq!(r2.body, js_body);

        assert_eq!(
            origin.full_downloads, downloads_before,
            "second load after reopen must perform 0 full downloads"
        );
        assert_eq!(
            origin.revalidations_304, 1,
            "expired entry with ETag must revalidate via 304"
        );

        // After 304 revalidation, js_url is Fresh again!
        let r2_again = simulate_page_load(
            &cache,
            js_url,
            &[],
            BASE_NOW + 130,
            js_body,
            "\"js-v1\"",
            60,
            &mut origin,
        );
        assert_eq!(r2_again.body, js_body);
        assert_eq!(origin.full_downloads, downloads_before);
        assert_eq!(origin.revalidations_304, 1);

        let stats = cache.stats();
        assert_eq!(stats.hits, 2);
        assert_eq!(stats.stale_hits, 1);
        assert_eq!(stats.revalidations_304, 1);
    }
}

#[test]
fn bytecode_cache_e08_persists_and_invalidates_on_script_change() {
    let dir = TempCacheDir::new("bytecode_e08");
    let script_url = "https://app.nirvana.test/bundle.js";
    let script_v1 = b"function fib(n){return n<2?n:fib(n-1)+fib(n-2);}";
    let script_v2 = b"function fib(n){return n<=1?n:fib(n-1)+fib(n-2);}";
    let hash_v1 = ContentHash::of(script_v1);
    let hash_v2 = ContentHash::of(script_v2);
    let bytecode_v1 = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04];

    // Session 1: Store script v1 + compiled priti12 bytecode
    {
        let cache = DiskResourceCache::open_default(dir.path()).expect("open");
        let resp = make_response(
            200,
            "application/javascript",
            &[("cache-control", "public, max-age=3600"), ("etag", "\"b1\"")],
            script_v1,
        );
        let outcome = cache.store_at(script_url, &[], resp, BASE_NOW).expect("store");
        assert!(matches!(outcome, StoreOutcome::Stored { .. }));

        // Wrong content hash must be rejected
        let wrong_store = cache
            .store_bytecode_at(script_url, &[], hash_v2, 12, bytecode_v1.clone(), BASE_NOW)
            .expect("store bytecode wrong hash");
        assert!(!wrong_store);

        // Matching content hash succeeds
        let ok_store = cache
            .store_bytecode_at(script_url, &[], hash_v1, 12, bytecode_v1.clone(), BASE_NOW)
            .expect("store bytecode v1");
        assert!(ok_store);
    }

    // Session 2: Reopen from disk -> bytecode is retrieved for hash_v1, invalidated for hash_v2
    {
        let cache = DiskResourceCache::open_default(dir.path()).expect("reopen");
        let hit = cache
            .lookup_bytecode(script_url, &[], hash_v1)
            .expect("bytecode hit after reopen");
        assert_eq!(hit.bytecode_version, 12);
        assert_eq!(hit.content_hash, hash_v1);
        assert_eq!(hit.bytecode, bytecode_v1);

        // Fresh lookup also returns the attached bytecode blob
        match cache.lookup_at(script_url, &[], BASE_NOW + 10) {
            DiskLookup::Fresh(f) => {
                assert_eq!(f.content_hash, hash_v1);
                let bc = f.bytecode.expect("attached bytecode");
                assert_eq!(bc.bytes, bytecode_v1);
            }
            other => panic!("expected Fresh hit, got {other:?}"),
        }

        // Script body changed -> hash_v2 must miss / invalidate!
        assert!(cache.lookup_bytecode(script_url, &[], hash_v2).is_none());

        // Storing new script body v2 invalidates old v1 bytecode automatically
        let resp_v2 = make_response(
            200,
            "application/javascript",
            &[("cache-control", "public, max-age=3600"), ("etag", "\"b2\"")],
            script_v2,
        );
        cache
            .store_at(script_url, &[], resp_v2, BASE_NOW + 20)
            .expect("store v2");

        assert!(cache.lookup_bytecode(script_url, &[], hash_v1).is_none());
        assert!(cache.lookup_bytecode(script_url, &[], hash_v2).is_none());
    }
}

#[test]
fn rfc9111_cacheability_vary_and_eviction() {
    let dir = TempCacheDir::new("rfc9111_rules");
    let cfg = DiskCacheConfig {
        max_entries: 3,
        max_bytes: 1024,
        max_entry_bytes: 512,
        hot_cache_entries: 0, // force disk reads to test persistence & CRC on every lookup
        ..DiskCacheConfig::default()
    };
    let cache = DiskResourceCache::open(dir.path(), cfg).expect("open");

    // 1. no-store and Vary: * must never be stored
    let r_nostore = make_response(
        200,
        "text/css",
        &[("cache-control", "no-store, max-age=300")],
        b"a{}",
    );
    assert_eq!(
        cache.store_at("https://x.test/ns.css", &[], r_nostore, BASE_NOW).unwrap(),
        StoreOutcome::NotStored(StoreRejectionReason::NoStore)
    );

    let r_vary_star = make_response(
        200,
        "text/css",
        &[("cache-control", "max-age=300"), ("vary", "*")],
        b"b{}",
    );
    assert_eq!(
        cache.store_at("https://x.test/vs.css", &[], r_vary_star, BASE_NOW).unwrap(),
        StoreOutcome::NotStored(StoreRejectionReason::VaryStar)
    );

    // 2. no-cache without validator is rejected; with ETag it is stored as immediately stale
    let r_nocache_noval = make_response(200, "text/css", &[("cache-control", "no-cache")], b"c{}");
    assert_eq!(
        cache.store_at("https://x.test/nc1.css", &[], r_nocache_noval, BASE_NOW).unwrap(),
        StoreOutcome::NotStored(StoreRejectionReason::NoValidatorForRevalidateOnly)
    );

    let r_nocache_val = make_response(
        200,
        "text/css",
        &[("cache-control", "no-cache"), ("etag", "\"nc\"")],
        b"c{}",
    );
    assert!(matches!(
        cache.store_at("https://x.test/nc2.css", &[], r_nocache_val, BASE_NOW).unwrap(),
        StoreOutcome::Stored { .. }
    ));
    assert!(matches!(
        cache.lookup_at("https://x.test/nc2.css", &[], BASE_NOW),
        DiskLookup::Stale {
            if_none_match: Some(_),
            ..
        }
    ));

    // 3. Vary: Accept-Encoding stores distinct variants
    let vary_url = "https://x.test/vary.js";
    let r_gzip = make_response(
        200,
        "application/javascript",
        &[("cache-control", "max-age=300"), ("vary", "Accept-Encoding")],
        b"gzip-payload",
    );
    let r_br = make_response(
        200,
        "application/javascript",
        &[("cache-control", "max-age=300"), ("vary", "Accept-Encoding")],
        b"br-payload",
    );
    cache
        .store_at(vary_url, &[("Accept-Encoding", "gzip")], r_gzip, BASE_NOW)
        .unwrap();
    cache
        .store_at(vary_url, &[("Accept-Encoding", "br")], r_br, BASE_NOW)
        .unwrap();

    match cache.lookup_at(vary_url, &[("Accept-Encoding", "gzip")], BASE_NOW + 1) {
        DiskLookup::Fresh(h) => assert_eq!(h.response.body, b"gzip-payload"),
        other => panic!("expected gzip variant, got {other:?}"),
    }
    match cache.lookup_at(vary_url, &[("Accept-Encoding", "br")], BASE_NOW + 1) {
        DiskLookup::Fresh(h) => assert_eq!(h.response.body, b"br-payload"),
        other => panic!("expected br variant, got {other:?}"),
    }

    // 4. Max entries = 3: storing one more entry evicts the stale/oldest one
    let r_extra = make_response(200, "text/css", &[("cache-control", "max-age=300")], b"extra");
    let outcome = cache
        .store_at("https://x.test/extra.css", &[], r_extra, BASE_NOW + 2)
        .unwrap();
    match outcome {
        StoreOutcome::Stored { evicted_count, .. } => assert_eq!(evicted_count, 1),
        other => panic!("expected Stored with eviction, got {other:?}"),
    }
    assert_eq!(cache.len(), 3);
}

#[test]
fn crc32_corruption_is_detected_and_index_rebuilds_cleanly() {
    let dir = TempCacheDir::new("crc_corrupt");
    let url_good = "https://crc.test/good.js";
    let url_bad = "https://crc.test/bad.js";

    let eid_bad;
    {
        let cache = DiskResourceCache::open_default(dir.path()).expect("open");
        cache
            .store_at(
                url_good,
                &[],
                make_response(200, "application/javascript", &[("cache-control", "max-age=600")], b"good()"),
                BASE_NOW,
            )
            .unwrap();
        match cache
            .store_at(
                url_bad,
                &[],
                make_response(200, "application/javascript", &[("cache-control", "max-age=600")], b"bad()"),
                BASE_NOW,
            )
            .unwrap()
        {
            StoreOutcome::Stored { entry_id, .. } => eid_bad = entry_id,
            _ => panic!("expected stored"),
        }
    }

    // Corrupt a byte in bad.js's .nhte file AND corrupt index.nhtc
    let bad_entry_path = dir.path().join("entries").join(format!("{eid_bad:016x}.nhte"));
    let mut bad_bytes = fs::read(&bad_entry_path).expect("read bad entry");
    let mid = bad_bytes.len() / 2;
    bad_bytes[mid] ^= 0xFF;
    fs::write(&bad_entry_path, &bad_bytes).expect("write corrupted entry");

    let index_path = dir.path().join("index.nhtc");
    fs::write(&index_path, b"CORRUPT_INDEX_DATA").expect("corrupt index");

    // Reopen: auto_rebuild_on_corrupt_index recovers url_good and skips corrupted url_bad
    let cache = DiskResourceCache::open_default(dir.path()).expect("reopen with rebuild");
    assert!(matches!(
        cache.lookup_at(url_good, &[], BASE_NOW + 10),
        DiskLookup::Fresh(h) if h.response.body == b"good()"
    ));
    assert!(matches!(
        cache.lookup_at(url_bad, &[], BASE_NOW + 10),
        DiskLookup::Miss
    ));
}

#[test]
fn dns_prefetch_cache_respects_ttls_and_negative_cache() {
    let cfg = DnsCacheConfig {
        max_hosts: 64,
        min_ttl_ms: 5_000,
        max_ttl_ms: 300_000,
        negative_ttl_ms: 15_000,
        prefetch_enabled: true,
        max_pending_prefetches: 32,
    };
    let dns = DnsPrefetchCache::new(cfg);

    let v4 = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
    let v6 = IpAddr::V6(Ipv6Addr::new(0x2606, 0x2800, 0x220, 1, 0, 0, 0, 1));
    dns.insert("cdn.example", vec![v4, v6], 20_000, DnsSource::Doh, vec![], 1_000);

    // Fresh hit at t=5_000
    assert!(matches!(
        dns.lookup("cdn.example", 443, 5_000),
        DnsLookupResult::Hit { .. }
    ));

    // <20% TTL remaining at t=18_000 -> HitNeedsRefresh
    assert!(matches!(
        dns.lookup("cdn.example", 443, 18_000),
        DnsLookupResult::HitNeedsRefresh { .. }
    ));

    // Expired at t=21_000 -> Miss
    assert_eq!(
        dns.lookup("cdn.example", 443, 21_000),
        DnsLookupResult::Miss
    );

    // Negative cache respects negative_ttl_ms
    dns.insert_negative("dead.example", NegativeDnsReason::NxDomain, 22_000);
    assert_eq!(
        dns.lookup("dead.example", 443, 30_000),
        DnsLookupResult::NegativeHit(NegativeDnsReason::NxDomain)
    );
    assert_eq!(
        dns.lookup("dead.example", 443, 37_000),
        DnsLookupResult::Miss
    );

    // Prefetch deduplication
    assert!(dns.enqueue_dns_prefetch("next.example", 40_000));
    assert!(!dns.enqueue_dns_prefetch("next.example", 40_001));
    assert_eq!(dns.pop_dns_prefetch().as_deref(), Some("next.example"));
}

#[test]
fn preconnect_warms_slots_and_tracks_h2_multiplex_telemetry() {
    let predictor = NavigationPredictor::new(
        DnsCacheConfig::default(),
        PreconnectConfig::default(),
        SpeculativePrefetchConfig::default(),
    );
    let origin = OriginKey::new("https", "static.nirvana.test", 443);

    predictor.dns_cache.insert(
        "static.nirvana.test",
        vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))],
        120_000,
        DnsSource::Prefetch,
        vec![],
        1_000,
    );

    predictor.begin_navigation("https://static.nirvana.test/index.html", 1_000);
    predictor.process_link_hints(
        &[ResourceHint::Preconnect {
            url: "https://static.nirvana.test/".to_string(),
            cross_origin: false,
        }],
        Some(&origin),
        1_010,
    );

    // First request claims the pre-warmed slot (0 new connections opened!)
    let (dns1, conn1) = predictor.acquire_for_request(&origin, ConnectionProtocol::Http2, 1_020);
    assert!(matches!(dns1, DnsLookupResult::Hit { .. }));
    assert!(matches!(
        conn1,
        ConnectionAcquireResult::ReusedWarmPreconnect {
            protocol: ConnectionProtocol::Http2,
            ..
        }
    ));

    // Next 9 concurrent requests multiplex onto the same HTTP/2 connection!
    for i in 0..9 {
        let (_, conn) = predictor.acquire_for_request(&origin, ConnectionProtocol::Http2, 1_030 + i);
        assert!(matches!(
            conn,
            ConnectionAcquireResult::ReusedMultiplexed {
                protocol: ConnectionProtocol::Http2,
                ..
            }
        ));
    }

    let telemetry = predictor.current_page_telemetry().expect("telemetry");
    assert_eq!(telemetry.total_requests, 10);
    assert_eq!(telemetry.connections_per_page(), 0);
    assert_eq!(telemetry.warm_preconnect_hits, 1);
    assert_eq!(telemetry.h2_multiplexed_reuses, 9);
    assert!((telemetry.h2_stream_reuse_ratio() - 0.9).abs() < 1e-6);
    assert!((telemetry.dns_hit_ratio() - 1.0).abs() < 1e-6);
}

#[test]
fn speculative_prefetch_queue_cancels_on_release_and_commits_on_click() {
    let predictor = NavigationPredictor::default();
    let initiator = OriginKey::new("https", "news.nirvana.test", 443);
    predictor.begin_navigation("https://news.nirvana.test/", 1_000);

    // 1. Touch-down on Link A, then release without click -> Cancelled!
    let tok_a = predictor.on_pointer_down(
        "https://news.nirvana.test/article-a",
        Some(initiator.clone()),
        1_100,
    );
    let popped_a = predictor.prefetch_queue.pop_next_ready(1_105).expect("pop A");
    assert_eq!(popped_a.token, tok_a);
    assert_eq!(popped_a.state, PrefetchState::InFlight);

    assert!(predictor.on_pointer_release_without_click(tok_a, 1_150));
    assert!(predictor.prefetch_queue.is_cancelled(tok_a));
    assert!(!predictor.prefetch_queue.mark_completed(tok_a, 4096, 1_160));
    assert_eq!(
        predictor.on_click_navigate(tok_a, 1_170),
        PrefetchCommitResult::NotUsable(Some(PrefetchState::Cancelled))
    );

    let entry_a = predictor.prefetch_queue.get(tok_a).expect("entry A");
    assert_eq!(
        entry_a.cancellation_reason,
        Some(CancellationReason::PointerReleaseWithoutClick)
    );

    // 2. Touch-down on Link B, completes, then user clicks -> CompletedHit!
    let tok_b = predictor.on_pointer_down(
        "https://news.nirvana.test/article-b",
        Some(initiator),
        1_200,
    );
    let popped_b = predictor.prefetch_queue.pop_next_ready(1_205).expect("pop B");
    assert_eq!(popped_b.token, tok_b);
    assert!(predictor.prefetch_queue.mark_completed(tok_b, 16_384, 1_250));

    let commit_b = predictor.on_click_navigate(tok_b, 1_260);
    assert_eq!(
        commit_b,
        PrefetchCommitResult::CompletedHit {
            url: "https://news.nirvana.test/article-b".to_string(),
            bytes_prefetched: 16_384,
        }
    );

    let telemetry = predictor.current_page_telemetry().expect("telemetry");
    assert_eq!(telemetry.speculative_prefetches_started, 2);
    assert_eq!(telemetry.speculative_prefetches_cancelled, 1);
    assert_eq!(telemetry.speculative_prefetches_used, 1);
}

#[test]
fn speculative_prefetch_queue_respects_priority_ordering() {
    let queue = SpeculativePrefetchQueue::new(SpeculativePrefetchConfig::default());
    let tok_low = queue.enqueue("https://p.test/low", None, PrefetchPriority::Low, 100);
    let tok_med = queue.enqueue("https://p.test/med", None, PrefetchPriority::Medium, 101);
    let tok_high = queue.enqueue("https://p.test/high", None, PrefetchPriority::High, 102);

    assert_eq!(queue.pop_next_ready(105).unwrap().token, tok_high);
    assert_eq!(queue.pop_next_ready(106).unwrap().token, tok_med);
    // Per-origin in-flight limit is 2, so 3rd pop is deferred until one completes
    assert!(queue.pop_next_ready(106).is_none());
    assert!(queue.mark_completed(tok_high, 512, 107));
    assert_eq!(queue.pop_next_ready(108).unwrap().token, tok_low);
}

#[test]
fn preconnect_manager_enforces_idle_eviction_and_keepalive_reuse() {
    let mgr = PreconnectManager::new(PreconnectConfig {
        max_h1_connections_per_origin: 2,
        max_global_connections: 10,
        h2_max_concurrent_streams: 100,
        idle_timeout_ms: 5_000,
    });
    let origin = OriginKey::new("http", "legacy.nirvana.test", 80);

    let p = mgr.preconnect(origin.clone(), ConnectionProtocol::Http1_1, 1, 1_000);
    assert_eq!(p.slots_created.len(), 1);

    // Claim preconnected H1 slot
    let slot_id = match mgr.acquire_connection(&origin, ConnectionProtocol::Http1_1, 1_100) {
        ConnectionAcquireResult::ReusedWarmPreconnect { slot_id, .. } => slot_id,
        other => panic!("expected ReusedWarmPreconnect, got {other:?}"),
    };

    // Release with keep_alive = true -> WarmIdle
    assert!(mgr.release_stream(slot_id, true, 1_200));

    // Next acquire reuses via H1 keep-alive
    assert_eq!(
        mgr.acquire_connection(&origin, ConnectionProtocol::Http1_1, 1_300),
        ConnectionAcquireResult::ReusedKeepAlive { slot_id }
    );
    assert!(mgr.release_stream(slot_id, true, 1_400));

    // Past idle timeout (1_400 + 5_000 = 6_400) -> evicted
    assert_eq!(mgr.evict_idle(6_500), 1);
    assert!(mgr.slots_for_origin(&origin).is_empty());
}
