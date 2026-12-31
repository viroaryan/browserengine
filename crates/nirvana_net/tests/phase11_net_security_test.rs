use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use nirvana_net::doh::{
    base64url_decode, base64url_encode, decode_domain_name, DnsCache, DnsError, DnsMessage,
    DnsRcode, DnsRdata, DnsResourceRecord, DohHttpRequest, DohMethod, DohResolver, DohUpstream,
    LocalZoneDohTransport, RecordType, SoaRecord, SvcParam, SvcbRecord,
};
use nirvana_net::web_security::{
    check_corp_access, compute_sri_hash, cors_needs_preflight, is_cross_origin_isolated, sha256,
    sha384, sha512, verify_sri, ChipsCookieJar, CoepPolicy, CookieRejectReason,
    CookieRequestContext, CoopPolicy, CorpPolicy, CorsError, CorsEvaluator, CorsRequest,
    CorsResponseHeaders, CredentialsMode, CspDirectiveName, CspDisposition, CspPolicy3, HstsStore,
    SiteKey, SriAlgorithm, SriResult, SseParser,
};

// ============================================================================
// 1. DNS Wire Format (RFC 1035), SVCB/HTTPS (RFC 9460), and DoH (RFC 8484)
// ============================================================================

#[test]
fn test_dns_wire_roundtrip_all_record_types_and_compression() {
    let query = DnsMessage::new_query(0x1234, "www.example.com", RecordType::A);
    let mut resp = DnsMessage::new_response(&query, DnsRcode::NoError);
    resp.answers.push(DnsResourceRecord::new(
        "www.example.com",
        300,
        DnsRdata::Cname("cdn.example.com".into()),
    ));
    resp.answers.push(DnsResourceRecord::new(
        "cdn.example.com",
        120,
        DnsRdata::A(Ipv4Addr::new(93, 184, 216, 34)),
    ));
    resp.answers.push(DnsResourceRecord::new(
        "cdn.example.com",
        120,
        DnsRdata::Aaaa("2606:2800:220:1:248:1893:25c8:1946".parse::<Ipv6Addr>().unwrap()),
    ));
    resp.answers.push(DnsResourceRecord::new(
        "example.com",
        600,
        DnsRdata::Mx {
            preference: 10,
            exchange: "mail.example.com".into(),
        },
    ));
    resp.answers.push(DnsResourceRecord::new(
        "example.com",
        600,
        DnsRdata::Txt(vec![b"v=spf1 -all".to_vec()]),
    ));
    resp.answers.push(DnsResourceRecord::new(
        "_https._tcp.example.com",
        300,
        DnsRdata::Srv {
            priority: 1,
            weight: 5,
            port: 443,
            target: "cdn.example.com".into(),
        },
    ));
    resp.answers.push(DnsResourceRecord::new(
        "example.com",
        300,
        DnsRdata::Https(SvcbRecord {
            priority: 1,
            target_name: String::new(),
            params: vec![
                SvcParam::Alpn(vec!["h3".into(), "h2".into()]),
                SvcParam::Port(443),
                SvcParam::Ipv4Hint(vec![Ipv4Addr::new(93, 184, 216, 34)]),
                SvcParam::Ipv6Hint(vec!["2606:2800:220:1::1".parse().unwrap()]),
            ],
        }),
    ));

    let raw = resp.encode().unwrap();
    let compressed = resp.encode_compressed().unwrap();
    assert!(
        compressed.len() < raw.len(),
        "compressed DNS ({}) should be smaller than uncompressed ({})",
        compressed.len(),
        raw.len()
    );

    let decoded = DnsMessage::decode(&compressed).unwrap();
    assert_eq!(decoded.header.id, 0x1234);
    assert_eq!(decoded.a_records(), vec![Ipv4Addr::new(93, 184, 216, 34)]);
    assert_eq!(decoded.aaaa_records().len(), 1);
    assert_eq!(decoded.cname_records(), vec!["cdn.example.com"]);
    assert_eq!(decoded.mx_records(), vec![(10, "mail.example.com")]);
    assert_eq!(decoded.txt_records(), vec!["v=spf1 -all"]);
    assert_eq!(decoded.srv_records(), vec![(1, 5, 443, "cdn.example.com")]);

    let https = decoded.https_records();
    assert_eq!(https.len(), 1);
    assert!(https[0].supports_h3());
    assert!(https[0].supports_h2());
    assert_eq!(https[0].port(), Some(443));
    assert_eq!(https[0].ipv4_hints(), &[Ipv4Addr::new(93, 184, 216, 34)]);
}

#[test]
fn test_dns_compression_pointer_loop_rejected() {
    // Self-referential pointer at offset 0 pointing to offset 0 (0xC0 0x00).
    let malicious = [0xC0u8, 0x00u8];
    let err = decode_domain_name(&malicious, 0).unwrap_err();
    assert!(matches!(err, DnsError::InvalidCompressionPointer(0)));
}

#[test]
fn test_doh_base64url_and_post_get_framing() {
    let query = DnsMessage::new_doh_query("nirvana.dev", RecordType::Https, true);
    let wire = query.encode().unwrap();

    let b64 = base64url_encode(&wire);
    assert!(!b64.contains('='));
    assert!(!b64.contains('+'));
    assert!(!b64.contains('/'));
    assert_eq!(base64url_decode(&b64).unwrap(), wire);

    let req_post = DohHttpRequest::build(&DohUpstream::cloudflare(DohMethod::Post), &wire);
    assert_eq!(req_post.extract_dns_wire().unwrap(), wire);
    let h1_post = String::from_utf8_lossy(&req_post.to_http1_bytes()).into_owned();
    assert!(h1_post.starts_with("POST /dns-query HTTP/1.1\r\n"));

    let req_get = DohHttpRequest::build(&DohUpstream::google(DohMethod::Get), &wire);
    assert!(req_get.path_and_query.starts_with("/dns-query?dns="));
    assert_eq!(req_get.extract_dns_wire().unwrap(), wire);
}

#[test]
fn test_doh_resolver_cache_negative_soa_and_failover() {
    let mut transport = LocalZoneDohTransport::new();

    // Primary fails for example.org, secondary succeeds.
    transport.fail_upstream(
        "cloudflare",
        "example.org",
        RecordType::A,
        DnsError::TransportError("simulated timeout".into()),
    );

    let q_a = DnsMessage::new_doh_query("example.org", RecordType::A, false);
    let mut resp_a = DnsMessage::new_response(&q_a, DnsRcode::NoError);
    resp_a.answers.push(DnsResourceRecord::new(
        "example.org",
        60,
        DnsRdata::A(Ipv4Addr::new(93, 184, 216, 34)),
    ));
    transport.add_upstream_record("google", "example.org", RecordType::A, resp_a);

    // HTTPS record advertising H3.
    let q_https = DnsMessage::new_doh_query("example.org", RecordType::Https, false);
    let mut resp_https = DnsMessage::new_response(&q_https, DnsRcode::NoError);
    resp_https.answers.push(DnsResourceRecord::new(
        "example.org",
        120,
        DnsRdata::Https(SvcbRecord {
            priority: 1,
            target_name: String::new(),
            params: vec![SvcParam::Alpn(vec!["h3".into(), "h2".into()])],
        }),
    ));
    transport.add_record("example.org", RecordType::Https, resp_https);

    // NXDOMAIN with SOA for negative caching.
    let q_nx = DnsMessage::new_doh_query("missing.example.org", RecordType::A, false);
    let mut resp_nx = DnsMessage::new_response(&q_nx, DnsRcode::NxDomain);
    resp_nx.authorities.push(DnsResourceRecord::new(
        "example.org",
        300,
        DnsRdata::Soa(SoaRecord {
            mname: "ns1.example.org".into(),
            rname: "hostmaster.example.org".into(),
            serial: 20260101,
            refresh: 3600,
            retry: 600,
            expire: 86400,
            minimum: 45,
        }),
    ));
    transport.add_record("missing.example.org", RecordType::A, resp_nx);

    let upstreams = vec![
        DohUpstream::cloudflare(DohMethod::Post),
        DohUpstream::google(DohMethod::Get),
    ];
    let mut resolver =
        DohResolver::new(upstreams, transport).with_cache(DnsCache::new(64).with_ttl_bounds(5, 3600));

    let t0 = Instant::now();
    let endpoints = resolver.resolve_host_at("example.org", t0).unwrap();
    assert_eq!(endpoints.ipv4, vec![Ipv4Addr::new(93, 184, 216, 34)]);
    assert!(endpoints.supports_h3);
    assert!(endpoints.supports_h2);
    assert_eq!(resolver.upstream_health()[0].total_failures, 1);

    // Second query hits positive cache.
    let cached = resolver.query_at("example.org", RecordType::A, t0 + Duration::from_secs(10)).unwrap();
    assert_eq!(cached.a_records(), vec![Ipv4Addr::new(93, 184, 216, 34)]);
    assert_eq!(resolver.cache().stats().positive_hits, 1);

    // Negative SOA cache test.
    let nx1 = resolver.query_at("missing.example.org", RecordType::A, t0).unwrap();
    assert_eq!(nx1.header.rcode, DnsRcode::NxDomain);
    let nx2 = resolver
        .query_at("missing.example.org", RecordType::A, t0 + Duration::from_secs(20))
        .unwrap();
    assert_eq!(nx2.header.rcode, DnsRcode::NxDomain);
    assert_eq!(resolver.cache().stats().negative_hits, 1);
}

// ============================================================================
// 3. Web Security: SHA, CHIPS, HSTS, SRI, CSP3, CORS, COOP/COEP/CORP, SSE
// ============================================================================

#[test]
fn test_fips180_4_sha_and_sri() {
    // NIST SHA-256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
    let d256 = sha256(b"abc");
    assert_eq!(d256[0], 0xba);
    assert_eq!(d256[1], 0x78);
    assert_eq!(d256[31], 0xad);
    assert_eq!(sha384(b"abc")[0], 0xcb);
    assert_eq!(sha512(b"abc")[0], 0xdd);

    let payload = b"console.log('nirvana');";
    let h256 = compute_sri_hash(SriAlgorithm::Sha256, payload);
    let h384 = compute_sri_hash(SriAlgorithm::Sha384, payload);
    let h512 = compute_sri_hash(SriAlgorithm::Sha512, payload);

    assert!(matches!(
        verify_sri(&h256, payload),
        SriResult::Verified {
            algorithm: SriAlgorithm::Sha256,
            ..
        }
    ));
    assert!(matches!(
        verify_sri(&format!("{h256} {h384} {h512}"), payload),
        SriResult::Verified {
            algorithm: SriAlgorithm::Sha512,
            ..
        }
    ));
    // Strongest algorithm (sha512) has a bad digest even though sha256 matches -> MUST fail!
    let mixed_bad = format!("{h256} sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==");
    assert!(matches!(
        verify_sri(&mixed_bad, payload),
        SriResult::Mismatch {
            strongest_algorithm: SriAlgorithm::Sha512,
            ..
        }
    ));
}

#[test]
fn test_chips_partitioned_cookies_and_prefixes() {
    let mut jar = ChipsCookieJar::new();
    let now = Instant::now();

    let ctx_site_a = CookieRequestContext {
        scheme: "https".into(),
        host: "embed.widget.com".into(),
        path: "/frame".into(),
        top_level_site: SiteKey::from_scheme_host("https", "news.site-a.com"),
        is_top_level_navigation: false,
        is_safe_method: true,
        is_http_api: true,
    };
    let ctx_site_b = CookieRequestContext {
        top_level_site: SiteKey::from_scheme_host("https", "shop.site-b.com"),
        ..ctx_site_a.clone()
    };

    // Partitioned cookie set on Site A must NOT leak to Site B.
    jar.set_cookie(
        "__Host-part=valA; Secure; Path=/; SameSite=None; Partitioned",
        &ctx_site_a,
        now,
    )
    .unwrap();
    assert_eq!(
        jar.cookie_header(&ctx_site_a, now).as_deref(),
        Some("__Host-part=valA")
    );
    assert_eq!(jar.cookie_header(&ctx_site_b, now), None);

    // Partitioned without Secure is rejected.
    assert_eq!(
        jar.set_cookie("p=1; Partitioned", &ctx_site_a, now),
        Err(CookieRejectReason::PartitionedRequiresSecure)
    );
    // __Host- with Domain attribute is rejected.
    assert_eq!(
        jar.set_cookie(
            "__Host-bad=1; Secure; Path=/; Domain=widget.com",
            &ctx_site_a,
            now
        ),
        Err(CookieRejectReason::HostPrefixViolation)
    );
}

#[test]
fn test_hsts_store_and_preload() {
    let mut hsts = HstsStore::new();
    let now = Instant::now();

    // Built-in preload
    assert!(hsts.should_upgrade("github.com", now));
    assert!(hsts.should_upgrade("api.github.com", now));
    assert_eq!(
        hsts.upgrade_url("http://github.com/nirvana", now),
        "https://github.com/nirvana"
    );

    // Dynamic HSTS with includeSubDomains
    assert!(hsts.process_header(
        "nirvana.example",
        true,
        "max-age=3600; includeSubDomains",
        now
    ));
    assert!(hsts.should_upgrade("sub.nirvana.example", now));
    assert!(!hsts.should_upgrade("sub.nirvana.example", now + Duration::from_secs(4000)));

    // Non-HTTPS or IP literal must be ignored
    assert!(!hsts.process_header("insecure.example", false, "max-age=3600", now));
    assert!(!hsts.process_header("127.0.0.1", true, "max-age=3600", now));
}

#[test]
fn test_csp3_evaluation_strict_dynamic_and_violation_report() {
    let policy = CspPolicy3::parse(
        "default-src 'self'; script-src 'nonce-xyz123' 'strict-dynamic' https://ignored.example.com; img-src https://*.cdn.example.com data:; upgrade-insecure-requests",
        CspDisposition::Enforce,
    );

    let doc = "https://app.example.com/index.html";
    assert_eq!(
        policy.maybe_upgrade_url("http://app.example.com/a.png"),
        "https://app.example.com/a.png"
    );

    // Nonce allows script
    assert!(policy
        .check_url(
            &CspDirectiveName::ScriptSrc,
            doc,
            "https://other.example.com/s.js",
            Some("xyz123"),
            true
        )
        .is_ok());
    // 'strict-dynamic' allows non-parser-inserted scripts
    assert!(policy
        .check_url(
            &CspDirectiveName::ScriptSrc,
            doc,
            "https://anything.example.net/dyn.js",
            None,
            false
        )
        .is_ok());
    // 'strict-dynamic' ignores host allowlists for parser-inserted scripts without nonce
    let report = policy
        .check_url(
            &CspDirectiveName::ScriptSrcElem,
            doc,
            "https://ignored.example.com/s.js",
            None,
            true,
        )
        .unwrap_err();
    assert_eq!(report.violated_directive, "script-src");
    assert_eq!(report.effective_directive, "script-src-elem");
    assert!(report.to_json().contains("\"csp-report\""));

    // Wildcard img-src & data:
    assert!(policy
        .check_url(
            &CspDirectiveName::ImgSrc,
            doc,
            "https://static.cdn.example.com/logo.png",
            None,
            true
        )
        .is_ok());
    assert!(policy
        .check_url(&CspDirectiveName::ImgSrc, doc, "data:image/png;base64,AA==", None, true)
        .is_ok());
}

#[test]
fn test_cors_preflight_cache_and_coop_coep_corp() {
    let mut cors = CorsEvaluator::new();
    let now = Instant::now();

    let req = CorsRequest {
        origin: "https://app.example.com".into(),
        url: "https://api.other.com/v1/items".into(),
        method: "PUT".into(),
        headers: vec![("X-Custom-Auth".into(), "token".into())],
        credentials: CredentialsMode::Include,
    };
    assert!(cors_needs_preflight(&req));

    let preflight = cors.prepare_preflight(&req, now).unwrap();
    assert_eq!(preflight.access_control_request_method, "PUT");
    assert_eq!(preflight.access_control_request_headers, vec!["x-custom-auth"]);

    // Wildcard ACAO with CredentialsMode::Include must fail!
    let bad_resp = CorsResponseHeaders::from_headers(&[(
        "Access-Control-Allow-Origin".into(),
        "*".into(),
    )]);
    assert_eq!(
        cors.validate_preflight(&req, &bad_resp, now),
        Err(CorsError::WildcardWithCredentials)
    );

    // Valid preflight response populates cache
    let good_resp = CorsResponseHeaders::from_headers(&[
        ("Access-Control-Allow-Origin".into(), "https://app.example.com".into()),
        ("Access-Control-Allow-Credentials".into(), "true".into()),
        ("Access-Control-Allow-Methods".into(), "GET, PUT, DELETE".into()),
        ("Access-Control-Allow-Headers".into(), "X-Custom-Auth".into()),
        ("Access-Control-Max-Age".into(), "600".into()),
    ]);
    cors.validate_preflight(&req, &good_resp, now).unwrap();
    // Subsequent call within TTL skips preflight!
    assert!(cors
        .prepare_preflight(&req, now + Duration::from_secs(100))
        .is_none());

    // COOP + COEP crossOriginIsolated
    assert!(is_cross_origin_isolated(
        CoopPolicy::parse("same-origin"),
        CoepPolicy::parse("require-corp")
    ));
    assert!(!is_cross_origin_isolated(
        CoopPolicy::UnsafeNone,
        CoepPolicy::RequireCorp
    ));
    assert!(!check_corp_access(
        "https://app.example.com",
        "https://cdn.other.com/img.png",
        None,
        CoepPolicy::RequireCorp,
        false
    ));
    assert!(check_corp_access(
        "https://app.example.com",
        "https://cdn.other.com/img.png",
        Some(CorpPolicy::CrossOrigin),
        CoepPolicy::RequireCorp,
        false
    ));
}

#[test]
fn test_sse_incremental_parser() {
    let mut sse = SseParser::new();
    // Feed BOM + chunk split right across \r\n + comment + custom event + multi-line data + id + retry
    let chunk1 = b"\xEF\xBB\xBF: heartbeat comment\r\nretry: 5000\r\nid: 42\r";
    let chunk2 = b"\nevent: update\ndata: line 1\ndata: line 2\n\n";

    assert!(sse.feed(chunk1).is_empty());
    let events = sse.feed(chunk2);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "update");
    assert_eq!(events[0].data, "line 1\nline 2");
    assert_eq!(events[0].last_event_id, "42");
    assert_eq!(sse.reconnection_time_ms(), 5000);
    assert_eq!(
        sse.reconnect_headers().get("Last-Event-ID").map(String::as_str),
        Some("42")
    );
}
