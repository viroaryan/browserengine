use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use nirvana_net::doh::{
    base64url_decode, base64url_encode, decode_domain_name, DnsCache, DnsError, DnsMessage,
    DnsRcode, DnsRdata, DnsResourceRecord, DohHttpRequest, DohMethod, DohResolver, DohUpstream,
    LocalZoneDohTransport, RecordType, SoaRecord, SvcParam, SvcbRecord,
};
use nirvana_net::quic_h3::{
    decode_packet_number, decode_varint, encode_varint, tls_san_matches_host, AckRange,
    ActiveConnection, CoalesceOrigin, ConnectionCoalescer, ConnectionId, EcnCounts, H3ErrorCode,
    H3Frame, H3Settings, LongHeader, LongHeaderType, LossDetector, QpackCodec, QuicConnection,
    QuicFrame, QuicH3Error, QuicPacketHeader, QuicTransportParams, SentPacket, ShortHeader,
    StreamId, TlsSan, MAX_VARINT, QPACK_STATIC_TABLE, QUIC_VERSION_1,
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
// 2. QUIC (RFC 9000), RFC 9002, HTTP/3 (RFC 9114), QPACK (RFC 9204), Coalescer
// ============================================================================

#[test]
fn test_quic_varint_headers_frames_and_streams() {
    for &val in &[0u64, 63, 64, 16383, 16384, (1 << 30) - 1, 1 << 30, MAX_VARINT] {
        let mut buf = Vec::new();
        let written = encode_varint(val, &mut buf).unwrap();
        let (decoded, read) = decode_varint(&buf).unwrap();
        assert_eq!(decoded, val);
        assert_eq!(written, read);
    }
    assert!(matches!(
        encode_varint(MAX_VARINT + 1, &mut Vec::new()),
        Err(QuicH3Error::VarIntOverflow(_))
    ));

    // Long Initial header roundtrip
    let dcid = ConnectionId::new(vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    let scid = ConnectionId::new(vec![9, 10, 11, 12]).unwrap();
    let initial = QuicPacketHeader::Long(LongHeader {
        packet_type: LongHeaderType::Initial,
        version: QUIC_VERSION_1,
        dcid: dcid.clone(),
        scid: scid.clone(),
        token: vec![0xAA, 0xBB],
        payload_length: 120,
        packet_number: 42,
        pn_len: 2,
        retry_token: Vec::new(),
        retry_integrity_tag: [0; 16],
    });
    let mut hdr_buf = Vec::new();
    initial.encode(&mut hdr_buf).unwrap();
    let (decoded_hdr, used) = QuicPacketHeader::decode(&hdr_buf, 8).unwrap();
    assert_eq!(used, hdr_buf.len());
    assert_eq!(decoded_hdr, initial);

    // Short 1-RTT header roundtrip
    let short = QuicPacketHeader::Short(ShortHeader {
        spin_bit: true,
        key_phase: true,
        dcid: dcid.clone(),
        packet_number: 0x1234,
        pn_len: 2,
    });
    let mut short_buf = Vec::new();
    short.encode(&mut short_buf).unwrap();
    let (decoded_short, _) = QuicPacketHeader::decode(&short_buf, dcid.len()).unwrap();
    assert_eq!(decoded_short, short);

    // Packet number reconstruction (RFC 9000 Appendix A.3 example)
    assert_eq!(decode_packet_number(0xa82f30ea, 0x9b32, 16), 0xa82f9b32);

    // QUIC frames roundtrip
    let frames = vec![
        QuicFrame::Ping,
        QuicFrame::Ack {
            largest_acked: 100,
            ack_delay: 5,
            first_ack_range: 4,
            ranges: vec![AckRange {
                gap: 1,
                ack_range_len: 2,
            }],
            ecn: Some(EcnCounts {
                ect0: 10,
                ect1: 0,
                ecn_ce: 1,
            }),
        },
        QuicFrame::Stream {
            stream_id: 4,
            offset: 12,
            fin: true,
            data: b"hello quic".to_vec(),
        },
        QuicFrame::MaxData(2_097_152),
        QuicFrame::HandshakeDone,
    ];
    let mut fbuf = Vec::new();
    for f in &frames {
        f.encode(&mut fbuf).unwrap();
    }
    assert_eq!(QuicFrame::decode_all(&fbuf).unwrap(), frames);

    // Out-of-order stream reassembly & flow control
    let mut conn = QuicConnection::new(true, QuicTransportParams::default());
    let sid = conn.open_stream(true).unwrap();
    assert_eq!(sid, StreamId(0));
    conn.handle_frame(&QuicFrame::Stream {
        stream_id: 0,
        offset: 6,
        fin: true,
        data: b"world!".to_vec(),
    })
    .unwrap();
    conn.handle_frame(&QuicFrame::Stream {
        stream_id: 0,
        offset: 0,
        fin: false,
        data: b"hello ".to_vec(),
    })
    .unwrap();
    let (data, _) = conn.streams.get_mut(&sid).unwrap().read(64);
    assert_eq!(data, b"hello world!");

    // Transport params TLV roundtrip
    let params = QuicTransportParams {
        max_idle_timeout_ms: 45_000,
        disable_active_migration: true,
        initial_source_connection_id: Some(scid),
        ..QuicTransportParams::default()
    };
    let encoded_params = params.encode().unwrap();
    assert_eq!(QuicTransportParams::decode(&encoded_params).unwrap(), params);
}

#[test]
fn test_rfc9002_loss_detection_and_rtt() {
    let mut ld = LossDetector::default();
    // Space packets by 1ms (100..=104ms) so at t=200ms RTT=96ms and loss_delay=108ms:
    // none are time-lost yet, so ONLY packets 0 and 1 are declared lost by kPacketThreshold = 3.
    for pn in 0..5u64 {
        ld.on_packet_sent(SentPacket {
            pn,
            sent_time_ms: 100 + pn,
            sent_bytes: 1200,
            ack_eliciting: true,
            in_flight: true,
        });
    }
    let initial_cwnd = ld.cc.cwnd;
    let lost = ld.on_ack_received(&[4], 5, 200, true);
    let lost_pns: Vec<u64> = lost.iter().map(|p| p.pn).collect();
    assert_eq!(lost_pns, vec![0, 1]);
    assert_eq!(ld.rtt.latest_rtt, Duration::from_millis(96));
    assert!(ld.cc.cwnd < initial_cwnd, "loss must halve cwnd");

    // Advance time past loss_delay (103 + 108 = 211ms) -> packets 2 and 3 are now lost by time threshold!
    let time_lost = ld.detect_lost_packets(220);
    let time_lost_pns: Vec<u64> = time_lost.iter().map(|p| p.pn).collect();
    assert_eq!(time_lost_pns, vec![2, 3]);
}

#[test]
fn test_http3_frames_qpack_99_static_table_and_coalescer() {
    assert_eq!(QPACK_STATIC_TABLE.len(), 99);
    assert_eq!(QPACK_STATIC_TABLE[17], (":method", "GET"));
    assert_eq!(QPACK_STATIC_TABLE[25], (":status", "200"));
    assert_eq!(QPACK_STATIC_TABLE[98], ("x-frame-options", "sameorigin"));

    let mut qpack = QpackCodec::new(4096);
    qpack
        .dynamic_table
        .insert("x-nirvana-engine".into(), "phase11".into())
        .unwrap();

    let headers = vec![
        (":method".into(), "GET".into()),
        (":scheme".into(), "https".into()),
        (":authority".into(), "example.com".into()),
        (":path".into(), "/index.html".into()),
        ("accept".into(), "*/*".into()),
        ("x-nirvana-engine".into(), "phase11".into()),
        ("x-custom-trace".into(), "abc-123".into()),
    ];
    let encoded = qpack.encode_field_section(&headers, true).unwrap();
    let decoded = qpack.decode_field_section(&encoded).unwrap();
    assert_eq!(decoded, headers);

    // HTTP/3 SETTINGS & HEADERS & DATA & GOAWAY roundtrip
    let settings = H3Settings {
        qpack_max_table_capacity: Some(4096),
        max_field_section_size: Some(65536),
        qpack_blocked_streams: Some(16),
        enable_connect_protocol: Some(true),
        h3_datagram: Some(true),
        unknown: Vec::new(),
    };
    let h3_frames = vec![
        H3Frame::Settings(settings),
        H3Frame::Headers(encoded),
        H3Frame::Data(b"body payload".to_vec()),
        H3Frame::MaxPushId(8),
        H3Frame::Goaway(4),
    ];
    for frame in &h3_frames {
        let mut buf = Vec::new();
        frame.encode(&mut buf).unwrap();
        let (dec, used) = H3Frame::decode(&buf).unwrap();
        assert_eq!(used, buf.len());
        assert_eq!(dec, *frame);
    }

    // Forbidden HTTP/2 frame type 0x02 (PRIORITY) must error with H3_FRAME_UNEXPECTED
    let bad_h2_frame = [0x02u8, 0x00u8];
    assert!(matches!(
        H3Frame::decode(&bad_h2_frame),
        Err(QuicH3Error::H3Error(H3ErrorCode::FrameUnexpected, _))
    ));

    // Connection Coalescer (DNS IP overlap + TLS SAN wildcard + 421 exclusion)
    assert!(tls_san_matches_host(
        &TlsSan::DnsName("*.example.com".into()),
        "api.example.com"
    ));
    assert!(!tls_san_matches_host(
        &TlsSan::DnsName("*.example.com".into()),
        "deep.api.example.com"
    ));

    let ip1: IpAddr = "93.184.216.34".parse().unwrap();
    let ip2: IpAddr = "198.51.100.7".parse().unwrap();
    let mut coalescer = ConnectionCoalescer::new();
    coalescer.register_connection(ActiveConnection {
        connection_id: 1,
        scheme: "https".into(),
        port: 443,
        remote_ip: ip1,
        resolved_ips: HashSet::from([ip1]),
        cert_sans: vec![
            TlsSan::DnsName("example.com".into()),
            TlsSan::DnsName("*.example.com".into()),
        ],
        uses_client_cert: false,
        is_h3: true,
    });

    let target = CoalesceOrigin::new("https", "cdn.example.com", 443);
    assert_eq!(
        coalescer.find_coalescable(&target, &HashSet::from([ip1])),
        Some(1)
    );
    // Different IP => no coalescing
    assert_eq!(
        coalescer.find_coalescable(&target, &HashSet::from([ip2])),
        None
    );
    // 421 Misdirected Request permanently excludes this origin on conn 1
    coalescer.mark_misdirected(1, target.clone());
    assert_eq!(
        coalescer.find_coalescable(&target, &HashSet::from([ip1])),
        None
    );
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
