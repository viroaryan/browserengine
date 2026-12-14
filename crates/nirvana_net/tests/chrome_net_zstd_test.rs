#![forbid(unsafe_code)]

use nirvana_net::chrome_net_zstd::{
    chrome_grease_brand, classify_fetch_site, compress_zstd, decode_zstd, encode_sct_list,
    etld_plus_one, format_accept_language, parse_accept_ch, parse_hsts_header, parse_sct_list,
    rfc6125_hostname_matches, sha256, verify_merkle_audit_path, xxhash64, CertSignatureAlg,
    ChromeHeaderBuilder, ClientHintToken, ClientHintsProfile, CtLogInfo, CtLogState,
    CtPolicyFailure, CtSctVerifier, FetchDestination, FetchMetadata, FetchMode, FetchSite,
    FseTable, HstsStore, KeyExchangeGroup, LeafCertInfo, MixedContentCategory,
    MixedContentDecision, MixedContentPolicy, MixedContentReason, ParsedOrigin, PublicSuffixTable,
    ReferrerPolicy, SctHashAlgorithm, SctOrigin, SctParseError, SctRecord, SctSignatureAlgorithm,
    TlsConnectionInfo, TlsSecurityAudit, TlsSecurityLevel, TlsVersion, XxHash64, ZstdDecoder,
    ZstdError, ZstdFrameBuilder, ZstdFrameHeader, ZstdHuffmanTable, ZstdSequence,
};
use nirvana_net::client::decode_body;

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

// ============================================================================
// G-01..G-04: Chrome-Aligned Headers, Client Hints, Fetch Metadata, eTLD+1
// ============================================================================

#[test]
fn g01_public_suffix_etld_plus_one_and_fetch_site_classification() {
    let psl = PublicSuffixTable::default();

    assert_eq!(etld_plus_one("www.example.com").as_deref(), Some("example.com"));
    assert_eq!(etld_plus_one("a.b.bbc.co.uk").as_deref(), Some("bbc.co.uk"));
    assert_eq!(etld_plus_one("co.uk"), None);
    // Private suffix isolation (github.io)
    assert_eq!(etld_plus_one("alice.github.io").as_deref(), Some("alice.github.io"));
    assert_eq!(etld_plus_one("sub.alice.github.io").as_deref(), Some("alice.github.io"));
    // Wildcard & exception rules (*.ck, !www.ck)
    assert_eq!(psl.etld_plus_one("www.ck").as_deref(), Some("www.ck"));
    assert_eq!(psl.etld_plus_one("foo.bar.ck").as_deref(), Some("foo.bar.ck"));

    let a_https = ParsedOrigin::parse("https://app.example.co.uk/home").unwrap();
    let b_https = ParsedOrigin::parse("https://api.example.co.uk/v1").unwrap();
    let a_http = ParsedOrigin::parse("http://app.example.co.uk/home").unwrap();
    let other = ParsedOrigin::parse("https://cdn.other.org/x.js").unwrap();
    let gh_a = ParsedOrigin::parse("https://alice.github.io/site").unwrap();
    let gh_b = ParsedOrigin::parse("https://bob.github.io/site").unwrap();

    assert_eq!(classify_fetch_site(Some(&a_https), &a_https, &psl), FetchSite::SameOrigin);
    assert_eq!(classify_fetch_site(Some(&a_https), &b_https, &psl), FetchSite::SameSite);
    // Schemeful SameSite: http vs https on same host is CrossSite
    assert_eq!(classify_fetch_site(Some(&a_http), &a_https, &psl), FetchSite::CrossSite);
    assert_eq!(classify_fetch_site(Some(&a_https), &other, &psl), FetchSite::CrossSite);
    // Private suffix sites are cross-site with each other
    assert_eq!(classify_fetch_site(Some(&gh_a), &gh_b, &psl), FetchSite::CrossSite);
    // Direct navigation (no initiator)
    assert_eq!(classify_fetch_site(None, &a_https, &psl), FetchSite::None);
}

#[test]
fn g02_fetch_metadata_navigation_subresource_and_redirect_downgrade() {
    let psl = PublicSuffixTable::default();
    let origin_a = ParsedOrigin::parse("https://www.example.com").unwrap();
    let origin_sub = ParsedOrigin::parse("https://cdn.example.com").unwrap();
    let origin_ext = ParsedOrigin::parse("https://tracker.thirdparty.net").unwrap();

    let mut meta = FetchMetadata::top_level_navigation(Some(&origin_a), &origin_a, true, &psl);
    assert_eq!(meta.site, FetchSite::SameOrigin);
    let hdrs = meta.to_headers(&origin_a);
    assert_eq!(find_header(&hdrs, "Sec-Fetch-Site"), Some("same-origin"));
    assert_eq!(find_header(&hdrs, "Sec-Fetch-Mode"), Some("navigate"));
    assert_eq!(find_header(&hdrs, "Sec-Fetch-User"), Some("?1"));
    assert_eq!(find_header(&hdrs, "Sec-Fetch-Dest"), Some("document"));

    // Redirect through same-site, then cross-site, then back to same-origin stays cross-site
    meta.apply_redirect(Some(&origin_a), &origin_sub, &psl);
    assert_eq!(meta.site, FetchSite::SameSite);
    meta.apply_redirect(Some(&origin_a), &origin_ext, &psl);
    assert_eq!(meta.site, FetchSite::CrossSite);
    meta.apply_redirect(Some(&origin_a), &origin_a, &psl);
    assert_eq!(meta.site, FetchSite::CrossSite);

    // Non-trustworthy HTTP origin omits Sec-Fetch-* headers
    let insecure = ParsedOrigin::parse("http://insecure.example.com").unwrap();
    assert!(meta.to_headers(&insecure).is_empty());
}

#[test]
fn g03_client_hints_grease_and_accept_ch_high_entropy_opt_in() {
    let profile = ClientHintsProfile::chrome_windows(131);
    let grease = chrome_grease_brand(131, false);
    assert!(grease.brand.starts_with("Not"));
    assert!(grease.brand.ends_with("Brand"));

    let sec_ch_ua = profile.sec_ch_ua();
    assert!(sec_ch_ua.contains("\"Chromium\";v=\"131\""));
    assert!(sec_ch_ua.contains("\"Google Chrome\";v=\"131\""));
    assert_eq!(profile.sec_ch_ua_mobile(), "?0");
    assert_eq!(profile.sec_ch_ua_platform(), "\"Windows\"");

    let mut builder = ChromeHeaderBuilder::new(profile);
    let target = ParsedOrigin::parse("https://app.example.com/dashboard").unwrap();

    // Before Accept-CH, high-entropy hints are not sent
    let hdrs_before = builder
        .build_headers(
            "GET",
            "https://app.example.com/dashboard",
            None,
            FetchDestination::Document,
            FetchMode::Navigate,
            true,
            &[],
        )
        .unwrap();
    assert!(find_header(&hdrs_before, "Sec-CH-UA").is_some());
    assert!(find_header(&hdrs_before, "Sec-CH-UA-Arch").is_none());
    assert!(find_header(&hdrs_before, "Sec-CH-UA-Platform-Version").is_none());

    // After server sends Accept-CH, high-entropy hints are included
    let parsed_ch = parse_accept_ch("Sec-CH-UA-Arch, Sec-CH-UA-Bitness, Sec-CH-UA-Platform-Version");
    assert!(parsed_ch.contains(&ClientHintToken::SecChUaArch));
    builder.hints_cache_mut().update_from_response(
        &target,
        "Sec-CH-UA-Arch, Sec-CH-UA-Bitness, Sec-CH-UA-Platform-Version",
    );

    let hdrs_after = builder
        .build_headers(
            "GET",
            "https://app.example.com/dashboard",
            None,
            FetchDestination::Document,
            FetchMode::Navigate,
            true,
            &[],
        )
        .unwrap();
    assert_eq!(find_header(&hdrs_after, "Sec-CH-UA-Arch"), Some("\"x86\""));
    assert_eq!(find_header(&hdrs_after, "Sec-CH-UA-Bitness"), Some("\"64\""));
    assert_eq!(
        find_header(&hdrs_after, "Sec-CH-UA-Platform-Version"),
        Some("\"15.0.0\"")
    );
}

#[test]
fn g04_chrome_header_builder_accept_encoding_referrer_and_injection_guard() {
    let builder = ChromeHeaderBuilder::new(ClientHintsProfile::chrome_windows(131))
        .with_languages(&["en-US", "en", "fr"])
        .with_referrer_policy(ReferrerPolicy::StrictOriginWhenCrossOrigin);

    assert_eq!(
        format_accept_language(&["en-US", "en", "fr"]),
        "en-US,en;q=0.9,fr;q=0.8"
    );

    // Cross-origin HTTPS image request
    let hdrs = builder
        .build_headers(
            "GET",
            "https://cdn.images.org/pic.avif",
            Some("https://news.example.com/article/42?secret=1#top"),
            FetchDestination::Image,
            FetchMode::NoCors,
            false,
            &[],
        )
        .unwrap();

    assert_eq!(
        find_header(&hdrs, "Accept"),
        Some("image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8")
    );
    assert_eq!(
        find_header(&hdrs, "Accept-Encoding"),
        Some("gzip, deflate, br, zstd")
    );
    assert_eq!(
        find_header(&hdrs, "Accept-Language"),
        Some("en-US,en;q=0.9,fr;q=0.8")
    );
    assert_eq!(find_header(&hdrs, "Sec-Fetch-Site"), Some("cross-site"));
    assert_eq!(find_header(&hdrs, "Sec-Fetch-Dest"), Some("image"));
    assert_eq!(
        find_header(&hdrs, "Referer"),
        Some("https://news.example.com/")
    );
    assert!(find_header(&hdrs, "Upgrade-Insecure-Requests").is_none());

    // Plain HTTP request omits br/zstd and Sec-Fetch-*
    let http_hdrs = builder
        .build_headers(
            "GET",
            "http://legacy.example.org/page",
            Some("https://news.example.com/article/42"),
            FetchDestination::Document,
            FetchMode::Navigate,
            true,
            &[],
        )
        .unwrap();
    assert_eq!(find_header(&http_hdrs, "Accept-Encoding"), Some("gzip, deflate"));
    assert_eq!(find_header(&http_hdrs, "Upgrade-Insecure-Requests"), Some("1"));
    // HTTPS -> HTTP strips Referer under strict-origin-when-cross-origin
    assert!(find_header(&http_hdrs, "Referer").is_none());

    // CRLF injection rejected
    let err = builder.build_headers(
        "GET",
        "https://example.com/",
        None,
        FetchDestination::Document,
        FetchMode::Navigate,
        true,
        &[("X-Test".into(), "ok\r\nEvil: injected".into())],
    );
    assert!(err.is_err());
}

// ============================================================================
// G-05..G-08: HSTS, Mixed-Content Policy, Strict TLS Audit, CT SCT Verifier
// ============================================================================

#[test]
fn g05_hsts_preload_and_dynamic_directives() {
    let mut store = HstsStore::with_chrome_preloads();
    let now = 1_750_000_000u64;

    // Preloaded domain + subdomain
    assert!(store.should_upgrade("github.com", now));
    assert!(store.should_upgrade("api.github.com", now));
    assert!(store.should_upgrade("anything.dev", now));
    assert!(!store.should_upgrade("random-unpinned.example", now));

    // Parse RFC 6797 header & apply dynamically
    let dir = parse_hsts_header("max-age=31536000; includeSubDomains; preload").unwrap();
    assert_eq!(dir.max_age_secs, 31_536_000);
    assert!(dir.include_subdomains);
    assert!(dir.preload);
    assert!(parse_hsts_header("includeSubDomains").is_none()); // missing max-age
    assert!(parse_hsts_header("max-age=10; max-age=20").is_none()); // duplicate max-age

    store.apply_header("bank.example", "max-age=3600; includeSubDomains", now);
    assert!(store.should_upgrade("bank.example", now + 100));
    assert!(store.should_upgrade("login.bank.example", now + 100));
    assert!(!store.should_upgrade("bank.example", now + 3601));

    // max-age=0 removes dynamic pin
    store.apply_header("bank.example", "max-age=0", now + 10);
    assert!(!store.should_upgrade("bank.example", now + 20));
}

#[test]
fn g06_mixed_content_passive_upgrade_active_block_and_hsts() {
    let mut policy = MixedContentPolicy::new();
    let now = 1_750_000_000u64;
    let doc = "https://secure.example.com/page";

    // Passive media (`image`, `audio`, `video`) auto-upgrades http -> https
    for dest in [
        FetchDestination::Image,
        FetchDestination::Audio,
        FetchDestination::Video,
    ] {
        let dec = policy.evaluate(doc, "http://media.cdn.example:80/asset.bin", dest, now);
        assert_eq!(
            dec,
            MixedContentDecision::Upgrade {
                upgraded_url: "https://media.cdn.example/asset.bin".to_string(),
                category: MixedContentCategory::Upgradeable,
                reason: MixedContentReason::PassiveAutoUpgrade,
            }
        );
    }

    // Active mixed content (`script`, `iframe`, `empty`/fetch, `style`) is blocked
    for dest in [
        FetchDestination::Script,
        FetchDestination::Iframe,
        FetchDestination::Empty,
        FetchDestination::Style,
    ] {
        let dec = policy.evaluate(doc, "http://untrusted.example/app.js", dest, now);
        assert!(dec.is_blocked());
        assert_eq!(
            dec,
            MixedContentDecision::Block {
                category: MixedContentCategory::Blockable,
                reason: MixedContentReason::ActiveMixedContentBlocked,
            }
        );
    }

    // HSTS-preloaded host upgrades even for active script before mixed-content blocking
    let hsts_dec = policy.evaluate(
        doc,
        "http://raw.github.com/org/repo/main.js",
        FetchDestination::Script,
        now,
    );
    assert_eq!(
        hsts_dec,
        MixedContentDecision::Upgrade {
            upgraded_url: "https://raw.github.com/org/repo/main.js".to_string(),
            category: MixedContentCategory::Blockable,
            reason: MixedContentReason::HstsUpgrade { preloaded: true },
        }
    );

    // Localhost is potentially trustworthy and allowed
    let local_dec = policy.evaluate(
        doc,
        "http://127.0.0.1:8080/dev.js",
        FetchDestination::Script,
        now,
    );
    assert_eq!(
        local_dec,
        MixedContentDecision::Allow {
            reason: MixedContentReason::AlreadyTrustworthy,
        }
    );
    assert!(policy.audit_log().len() >= 9);
}

#[test]
fn g07_strict_tls_security_audit_modern_vs_obsolete() {
    let now = 1_750_000_000u64;

    assert!(rfc6125_hostname_matches("*.example.com", "api.example.com"));
    assert!(!rfc6125_hostname_matches("*.example.com", "a.b.example.com"));
    assert!(!rfc6125_hostname_matches("*.com", "example.com"));

    let strong_conn = TlsConnectionInfo {
        hostname: "app.example.com".to_string(),
        version: TlsVersion::Tls13,
        cipher_suite: "TLS_AES_128_GCM_SHA256".to_string(),
        key_exchange: KeyExchangeGroup::X25519MlKem768,
        leaf_cert: LeafCertInfo {
            san_dns_names: vec!["*.example.com".to_string()],
            not_before_secs: now - 86_400 * 30,
            not_after_secs: now + 86_400 * 60,
            key_algorithm: "ECDSA".to_string(),
            key_bits: 256,
            signature_alg: CertSignatureAlg::EcdsaSha256,
            trusted_root: true,
            self_signed: false,
        },
        ocsp_stapled_good: true,
        alpn_protocol: Some("h2".to_string()),
    };
    let strong_audit = TlsSecurityAudit::evaluate(&strong_conn, now);
    assert_eq!(strong_audit.level, TlsSecurityLevel::Secure);
    assert!(strong_audit.acceptable);
    assert_eq!(strong_audit.score, 100);

    // Weak TLS 1.0 + RC4 + SHA-1 + expired + >398 day cert + hostname mismatch
    let weak_conn = TlsConnectionInfo {
        hostname: "other.org".to_string(),
        version: TlsVersion::Tls10,
        cipher_suite: "TLS_RSA_WITH_RC4_128_SHA".to_string(),
        key_exchange: KeyExchangeGroup::RsaStatic,
        leaf_cert: LeafCertInfo {
            san_dns_names: vec!["example.com".to_string()],
            not_before_secs: now - 86_400 * 500,
            not_after_secs: now - 10,
            key_algorithm: "RSA".to_string(),
            key_bits: 1024,
            signature_alg: CertSignatureAlg::Sha1WithRsa,
            trusted_root: false,
            self_signed: true,
        },
        ocsp_stapled_good: false,
        alpn_protocol: None,
    };
    let weak_audit = TlsSecurityAudit::evaluate(&weak_conn, now);
    assert_eq!(weak_audit.level, TlsSecurityLevel::Insecure);
    assert!(!weak_audit.acceptable);
    assert_eq!(weak_audit.score, 0);
    assert!(weak_audit.findings.len() >= 7);
}

#[test]
fn g08_ct_sct_binary_parser_merkle_proof_and_chrome_operator_diversity_policy() {
    let now_ms = 1_750_000_000_000u64;
    let verifier = CtSctVerifier::with_chrome_default_logs();

    let google_argon_id = sha256(b"Google 'Argon2026h1'");
    let google_xenon_id = sha256(b"Google 'Xenon2026h1'");
    let cf_nimbus_id = sha256(b"Cloudflare 'Nimbus2026'");
    let dc_wyvern_id = sha256(b"DigiCert 'Wyvern2026h1'");

    let mk_sct = |log_id: [u8; 32], ts_ms: u64, origin: SctOrigin| SctRecord {
        version: 0,
        log_id,
        timestamp_ms: ts_ms,
        extensions: vec![],
        hash_alg: SctHashAlgorithm::Sha256,
        sig_alg: SctSignatureAlgorithm::Ecdsa,
        signature: vec![0x30, 0x45, 0x02, 0x21, 0xAA, 0xBB, 0xCC, 0xDD],
        origin,
    };

    // Binary RFC 6962 roundtrip for SignedCertificateTimestampList
    let sct_a = mk_sct(google_argon_id, now_ms - 10_000, SctOrigin::EmbeddedInCert);
    let sct_b = mk_sct(cf_nimbus_id, now_ms - 9_000, SctOrigin::EmbeddedInCert);
    let sct_c = mk_sct(dc_wyvern_id, now_ms - 8_000, SctOrigin::EmbeddedInCert);
    let encoded_list = encode_sct_list(&[sct_a.clone(), sct_b.clone(), sct_c.clone()]);
    let parsed_list = parse_sct_list(&encoded_list, SctOrigin::EmbeddedInCert).unwrap();
    assert_eq!(parsed_list, vec![sct_a.clone(), sct_b.clone(), sct_c.clone()]);

    // Reject unsupported SCT version
    let mut bad_ver = sct_a.encode_v1();
    bad_ver[0] = 2;
    assert_eq!(
        SctRecord::parse_v1(&bad_ver, SctOrigin::TlsExtension),
        Err(SctParseError::UnsupportedVersion(2))
    );

    // 90-day cert with 2 SCTs from 2 distinct operators -> COMPLIANT
    let rep_ok_short = verifier.verify_policy(&[sct_a.clone(), sct_b.clone()], 90, now_ms);
    assert!(rep_ok_short.compliant);
    assert_eq!(rep_ok_short.distinct_operators.len(), 2);

    // 90-day cert with 2 SCTs from the SAME operator (Google Argon + Google Xenon) -> FAILS diversity
    let sct_google2 = mk_sct(google_xenon_id, now_ms - 5_000, SctOrigin::EmbeddedInCert);
    let rep_same_op = verifier.verify_policy(&[sct_a.clone(), sct_google2], 90, now_ms);
    assert!(!rep_same_op.compliant);
    assert!(rep_same_op.failures.contains(&CtPolicyFailure::InsufficientOperatorDiversity {
        required_operators: 2,
        actual_operators: 1,
    }));

    // 365-day cert (> 180 days) with only 2 embedded SCTs -> FAILS count (needs 3)
    let rep_long_2 = verifier.verify_policy(&[sct_a.clone(), sct_b.clone()], 365, now_ms);
    assert!(!rep_long_2.compliant);
    assert!(rep_long_2.failures.contains(&CtPolicyFailure::InsufficientValidScts {
        required: 3,
        actual: 2,
    }));

    // 365-day cert with 3 embedded SCTs across 3 operators -> COMPLIANT
    let rep_long_3 = verifier.verify_policy(&parsed_list, 365, now_ms);
    assert!(rep_long_3.compliant);
    assert_eq!(rep_long_3.valid_sct_count, 3);

    // Retired log check: only valid if SCT timestamp < retired_at_ms
    let mut custom_verifier = CtSctVerifier::empty();
    let retired_id = sha256(b"RetiredLog");
    custom_verifier.register_log(CtLogInfo {
        description: "RetiredLog".into(),
        operator: "OpA".into(),
        log_id: retired_id,
        state: CtLogState::Retired {
            retired_at_ms: now_ms - 50_000,
        },
    });
    let late_sct = mk_sct(retired_id, now_ms - 1_000, SctOrigin::TlsExtension);
    let rep_retired = custom_verifier.verify_policy(&[late_sct], 90, now_ms);
    assert!(!rep_retired.compliant);
    assert_eq!(rep_retired.rejected_sct_count, 1);

    // Verify RFC 6962 Merkle Tree audit path for a 2-leaf tree
    let leaf0 = b"cert-entry-0";
    let leaf1 = b"cert-entry-1";
    let h0 = sha256(&[&[0x00u8][..], leaf0].concat());
    let h1 = sha256(&[&[0x00u8][..], leaf1].concat());
    let root = sha256(&[&[0x01u8][..], &h0[..], &h1[..]].concat());
    assert!(verify_merkle_audit_path(leaf0, 0, 2, &[h1], &root));
    assert!(verify_merkle_audit_path(leaf1, 1, 2, &[h0], &root));
    assert!(!verify_merkle_audit_path(b"tampered", 0, 2, &[h1], &root));
}

// ============================================================================
// G-09..G-11: Pure-Rust RFC 8878 zstd Decompressor, xxHash64, & Frame Builder
// ============================================================================

#[test]
fn g09_xxhash64_known_reference_vectors_and_streaming_equivalence() {
    // Official Yann Collet xxHash64 reference test vectors (seed = 0)
    assert_eq!(xxhash64(b"", 0), 0xEF46_DB37_51D8_E999);
    assert_eq!(xxhash64(b"a", 0), 0xD24E_C4F1_A98C_6E5B);
    assert_eq!(xxhash64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
    assert_eq!(
        xxhash64(b"Nobody inspects the spammish repetition", 0),
        0xFBCE_A83C_8A37_8BF1
    );

    // Streaming equivalence over >32 bytes (stripe boundary)
    let big: Vec<u8> = (0..512u32).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect();
    let one_shot = xxhash64(&big, 0);
    let mut hasher = XxHash64::new(0);
    for chunk in big.chunks(17) {
        hasher.update(chunk);
    }
    assert_eq!(hasher.finish(), one_shot);
}

#[test]
fn g10_zstd_raw_rle_skippable_and_multi_frame_roundtrip() {
    let mut b1 = ZstdFrameBuilder::new().with_checksum(true);
    b1.add_raw_block(b"Hello, Nirvana ");
    b1.add_rle_block(b'Z', 64);
    let frame1 = b1.finish();

    let header = ZstdFrameHeader::parse(&frame1).unwrap();
    assert!(header.content_checksum);
    assert_eq!(header.content_size, Some(15 + 64));

    let skip = ZstdFrameBuilder::build_skippable_frame(3, b"metadata-skip-me");

    let mut b2 = ZstdFrameBuilder::new()
        .with_single_segment(false)
        .with_content_size(false)
        .with_checksum(true);
    b2.add_raw_block(b" World!");
    let frame2 = b2.finish();

    let mut combined = Vec::new();
    combined.extend_from_slice(&frame1);
    combined.extend_from_slice(&skip);
    combined.extend_from_slice(&frame2);

    let decoder = ZstdDecoder::new(1024 * 1024);
    let (decoded, stats) = decoder.decode_with_stats(&combined).unwrap();

    let mut expected = b"Hello, Nirvana ".to_vec();
    expected.resize(expected.len() + 64, b'Z');
    expected.extend_from_slice(b" World!");

    assert_eq!(decoded, expected);
    assert_eq!(stats.frames_decoded, 2);
    assert_eq!(stats.skippable_frames_skipped, 1);
    assert_eq!(stats.raw_blocks, 2);
    assert_eq!(stats.rle_blocks, 1);
    assert_eq!(stats.checksums_verified, 2);
}

#[test]
fn g10_zstd_fse_predefined_tables_and_huffman_direct_roundtrip() {
    let ll = FseTable::predefined_literals_length().unwrap();
    let ml = FseTable::predefined_match_length().unwrap();
    let of = FseTable::predefined_offset().unwrap();
    assert_eq!(ll.table_size(), 64);
    assert_eq!(ml.table_size(), 64);
    assert_eq!(of.table_size(), 32);

    // Huffman direct header + backward stream roundtrip
    let sample = b"the quick brown fox jumps over the lazy dog and the quick brown fox";
    let huff = ZstdHuffmanTable::build_for_literals(sample).unwrap();
    let hdr = huff.encode_direct_header().unwrap();
    let (parsed_huff, consumed) = ZstdHuffmanTable::decode_header(&hdr).unwrap();
    assert_eq!(consumed, hdr.len());

    let stream = huff.encode_stream(sample).unwrap();
    let mut decoded = Vec::new();
    parsed_huff
        .decode_stream(&stream, Some(sample.len()), &mut decoded)
        .unwrap();
    assert_eq!(decoded, sample);
}

#[test]
fn g11_zstd_compressed_block_predefined_fse_huffman_and_repeat_offsets() {
    // Manually construct a compressed block exercising literal copy, new offset,
    // overlapping RLE-style match copy, and repeat offset (offset_value=1).
    let expected = b"ABCDABCDABCD----ABCDABCD";
    // Sequence 1: lit="ABCD" (4), dist=4 -> offset_value=7 (dist+3), match=8 -> "ABCDABCD" (total "ABCDABCDABCD")
    // Sequence 2: lit="----" (4), repeat_offset[0]=4 -> offset_value=1, match=4 -> "----"? No, rep[0]=4 copies "----"!
    // Wait: let's build an exact sequence for "ABCDABCDABCDXYABCD":
    //   Seq 1: lit="ABCD" (4), offset_value=7 (dist=4), match=8 -> "ABCDABCDABCD" (rep=[4, 1, 4])
    //   Seq 2: lit="XY"   (2), offset_value=1 (rep[0]=4), match=4 -> copies "CDXY" -> "ABCDABCDABCDXYCDXY"
    let literals = b"ABCDXY";
    let seqs = [
        ZstdSequence {
            lit_len: 4,
            offset_value: 7, // actual offset = 4
            match_len: 8,
        },
        ZstdSequence {
            lit_len: 2,
            offset_value: 1, // repeat_offsets[0] = 4
            match_len: 4,
        },
    ];
    let expected_seq_out = b"ABCDABCDABCDXYCDXY";
    let _ = expected;

    let mut builder = ZstdFrameBuilder::new().with_checksum(true);
    builder
        .add_compressed_block(literals, &seqs, expected_seq_out, false)
        .unwrap();
    let frame = builder.finish();

    let (decoded, stats) = ZstdDecoder::new(65_536).decode_with_stats(&frame).unwrap();
    assert_eq!(decoded, expected_seq_out);
    assert_eq!(stats.compressed_blocks, 1);
    assert_eq!(stats.sequences_executed, 2);
    assert_eq!(stats.checksums_verified, 1);
}

#[test]
fn g11_zstd_compress_and_decompress_large_html_payload_roundtrip() {
    let mut html = String::new();
    html.push_str("<!DOCTYPE html><html><head><title>Nirvana Zstd Test</title></head><body>");
    for i in 0..120 {
        html.push_str(&format!(
            "<article class=\"card\" data-id=\"{i}\"><h2>Headline {i}</h2><p>The quick brown fox jumps over the lazy dog repeatedly in Chrome zstd responses.</p></article>"
        ));
    }
    html.push_str("</body></html>");
    let raw = html.as_bytes();

    let compressed = compress_zstd(raw, true).unwrap();
    // Should achieve meaningful compression on repetitive HTML
    assert!(
        compressed.len() < raw.len() / 2,
        "expected >2x compression, got {} vs {} bytes",
        compressed.len(),
        raw.len()
    );

    let (decoded, stats) = ZstdDecoder::new(1024 * 1024)
        .decode_with_stats(&compressed)
        .unwrap();
    assert_eq!(decoded, raw);
    assert!(stats.compressed_blocks >= 1);
    assert!(stats.sequences_executed > 50);
    assert_eq!(stats.checksums_verified, 1);
}

#[test]
fn g11_zstd_corruption_and_security_limit_rejection() {
    let payload = b"Sensitive HTTP response body verified by xxHash64 checksum!";
    let mut frame = compress_zstd(payload, true).unwrap();

    // 1. Corrupt last byte (checksum) -> ChecksumMismatch
    let last = frame.len() - 1;
    frame[last] ^= 0xFF;
    let err = decode_zstd(&frame, 1024 * 1024).unwrap_err();
    assert!(matches!(err, ZstdError::ChecksumMismatch { .. }));

    // 2. Restore checksum, corrupt magic -> InvalidMagic
    frame[last] ^= 0xFF;
    let mut bad_magic = frame.clone();
    bad_magic[0] ^= 0x01;
    assert!(matches!(
        decode_zstd(&bad_magic, 1024 * 1024),
        Err(ZstdError::InvalidMagic(_))
    ));

    // 3. Output limit enforcement (zip-bomb defense)
    let mut bomb = ZstdFrameBuilder::new().with_checksum(false);
    bomb.add_rle_block(b'A', 100_000);
    let bomb_frame = bomb.finish();
    assert!(matches!(
        decode_zstd(&bomb_frame, 4096),
        Err(ZstdError::OutputLimitExceeded { limit: 4096 })
    ));

    // 4. Truncated stream -> UnexpectedEof
    assert!(matches!(
        decode_zstd(&frame[..6], 1024 * 1024),
        Err(ZstdError::UnexpectedEof(_))
    ));
}

#[test]
fn g11_client_decode_body_handles_content_encoding_zstd() {
    let original = b"{\"engine\":\"nirvana\",\"encoding\":\"zstd\",\"phase\":\"9/10\",\"ok\":true,\"repeat\":\"nirvana nirvana nirvana nirvana\"}";
    let compressed = compress_zstd(original, true).unwrap();

    let headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("content-encoding".to_string(), "zstd".to_string()),
    ];
    let decoded = decode_body(&headers, compressed.clone(), 1024 * 1024).unwrap();
    assert_eq!(decoded, original);

    // Case-insensitive header name also works
    let headers_upper = vec![("Content-Encoding".to_string(), "ZSTD".to_string())];
    let decoded2 = decode_body(&headers_upper, compressed, 1024 * 1024).unwrap();
    assert_eq!(decoded2, original);

    // Corrupt zstd body surfaces ClientError::Protocol
    let bad = decode_body(&headers, vec![0xDE, 0xAD, 0xBE, 0xEF], 1024 * 1024);
    assert!(bad.is_err());
}

#[test]
fn g03_all_platform_profiles_emit_valid_client_hints() {
    let profiles = [
        (ClientHintsProfile::chrome_windows(131), "\"Windows\"", "?0"),
        (ClientHintsProfile::chrome_macos(131), "\"macOS\"", "?0"),
        (ClientHintsProfile::chrome_linux(131), "\"Linux\"", "?0"),
        (ClientHintsProfile::chrome_android(131), "\"Android\"", "?1"),
    ];
    for (p, expected_platform, expected_mobile) in profiles {
        assert_eq!(p.sec_ch_ua_platform(), expected_platform);
        assert_eq!(p.sec_ch_ua_mobile(), expected_mobile);
        assert!(p.user_agent.contains("Chrome/131.0.0.0"));
        assert!(p.sec_ch_ua_full_version_list().contains("131.0.0.0"));
    }
}

#[test]
fn g04_referrer_policy_all_modes_and_userinfo_fragment_stripping() {
    let from = "https://user:pass@app.example.com/secret/page?token=1#frag";
    let same = ParsedOrigin::parse("https://app.example.com/other").unwrap();
    let cross_https = ParsedOrigin::parse("https://other.org/landing").unwrap();
    let cross_http = ParsedOrigin::parse("http://other.org/landing").unwrap();

    assert_eq!(ReferrerPolicy::NoReferrer.compute_referer(from, &same), None);
    assert_eq!(
        ReferrerPolicy::SameOrigin.compute_referer(from, &same).as_deref(),
        Some("https://app.example.com/secret/page?token=1")
    );
    assert_eq!(ReferrerPolicy::SameOrigin.compute_referer(from, &cross_https), None);
    assert_eq!(
        ReferrerPolicy::Origin.compute_referer(from, &cross_http).as_deref(),
        Some("https://app.example.com/")
    );
    assert_eq!(
        ReferrerPolicy::StrictOrigin.compute_referer(from, &cross_https).as_deref(),
        Some("https://app.example.com/")
    );
    assert_eq!(ReferrerPolicy::StrictOrigin.compute_referer(from, &cross_http), None);
    assert_eq!(
        ReferrerPolicy::UnsafeUrl.compute_referer(from, &cross_http).as_deref(),
        Some("https://app.example.com/secret/page?token=1")
    );
    assert_eq!(
        ReferrerPolicy::parse("no-referrer, strict-origin-when-cross-origin"),
        Some(ReferrerPolicy::StrictOriginWhenCrossOrigin)
    );
}

#[test]
fn g06_mixed_content_csp_directives_and_https_first_mode() {
    let now = 1_750_000_000u64;
    let mut policy = MixedContentPolicy::new();
    policy.block_all_mixed_content = true;

    // Even passive image is blocked when block-all-mixed-content is set
    let dec = policy.evaluate(
        "https://secure.example.com/",
        "http://img.example.org/banner.png",
        FetchDestination::Image,
        now,
    );
    assert!(dec.is_blocked());

    // CSP upgrade-insecure-requests upgrades active scripts
    policy.block_all_mixed_content = false;
    policy.csp_upgrade_insecure_requests = true;
    let dec_up = policy.evaluate(
        "https://secure.example.com/",
        "http://scripts.example.org/app.js",
        FetchDestination::Script,
        now,
    );
    assert_eq!(
        dec_up.upgraded_url(),
        Some("https://scripts.example.org/app.js")
    );

    // HTTPS-First upgrades top-level document navigation
    policy.https_first_mode = true;
    let nav_up = policy.evaluate(
        "about:blank",
        "http://plain.example.org/index.html",
        FetchDestination::Document,
        now,
    );
    assert_eq!(
        nav_up.upgraded_url(),
        Some("https://plain.example.org/index.html")
    );
}

#[test]
fn g11_zstd_empty_frame_and_rle_only_compression_roundtrip() {
    let empty_compressed = compress_zstd(b"", true).unwrap();
    let empty_decoded = decode_zstd(&empty_compressed, 1024).unwrap();
    assert!(empty_decoded.is_empty());

    let repeated = vec![0x42u8; 4096];
    let rle_compressed = compress_zstd(&repeated, true).unwrap();
    assert!(rle_compressed.len() < 32);
    let (rle_decoded, stats) = ZstdDecoder::new(16_384)
        .decode_with_stats(&rle_compressed)
        .unwrap();
    assert_eq!(rle_decoded, repeated);
    assert_eq!(stats.rle_blocks, 1);
    assert_eq!(stats.checksums_verified, 1);
}
