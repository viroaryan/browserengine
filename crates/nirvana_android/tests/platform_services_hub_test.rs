//! Brutal Cross-Crate Integration, Concurrency & Fuzz Stress Test Suite
//! for `nirvana_engine::platform_services_hub::PlatformServicesHub`.
//!
//! Exercises ALL Phases 1–9 wired subsystems end-to-end:
//! - Privacy Shield + MV3 DNR + Content Scripts + Faraday Anti-Fingerprinting
//! - Encrypted Vault + Autofill + TOTP + FTS5 Omnibox + CRDT Cross-Device Sync
//! - Multi-Page PDF Viewer + LRU Raster Cache + Full-Doc Text Search
//! - WebRTC (SDP + ICE + STUN + RTP) + WebCodecs (`VideoDecoder` + `AdaptiveJitterBuffer` + `AvSyncClock`)
//! - Rich-Text Editor (`RichEditor`) + HTML5 Form Validation (`FormValidator`, `FormDataSet`, `SlotAssignmentEngine`)
//! - GPU Atlas (`GpuAtlasFrameOrchestrator`) + RenderGraph + VRAM Pressure Reclamation
//! - Multi-Profile Isolation, Permissions, Site Engagement, Concurrency & Hostile Input Fuzzing

#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::thread;

use nirvana_adblock::privacy_shield::FingerprintTier;
use nirvana_dom::rich_edit_selection::EditCommand;
use nirvana_dom::{DomTree, NodeId};
use nirvana_engine::platform_services_hub::{
    BeforeInputPolicy, BrowserProfileConfig, DomainShieldOverride, EngagementLevel,
    EngagementSignal, FormSubmissionEncoding, HubBootstrapConfig, HubEventBus, HubEventKind,
    InterceptionAction, NavigationRequest, OmniboxInputIntent, OriginPermissionStore, PdfRotation,
    PdfZoomMode, PermissionDecision, PlatformHubError, PlatformHubMetricsDiff, PlatformServicesHub,
    PressureLevel, ProfileId, ProfileManager, ResourceKind, SecurityPreset, SiteDataClearScope,
    SiteEngagementTracker, SitePermissionKind, SubresourceRequest, SubsystemHealthStatus,
    WebRtcCallInit, classify_omnibox_input, export_diagnostic_bundle_json,
};
use nirvana_gpu::texture_atlas_glyphs::{
    FrameIndex, GlyphAtlasKey, GlyphFormat, GlyphMetrics, GlyphRasterInput, SubpixelPhase,
};
use nirvana_html::forms_custom_elements::{FormDataSet, InputConstraintSpec, InputType};
use nirvana_ipc::extensions_mv3::{
    DnrAction, DnrCondition, DnrRule, ModifyHeaderInfo, ResourceType as Mv3ResourceType,
};
use nirvana_media::av_codecs_pipeline::{PlayoutAction, SyncDecision, VideoDecoderConfig};
use nirvana_net::webrtc_transport::{
    CandidateTransport, CandidateType, DtlsRole, IceCandidate, IceRole, RtpPacket as NetRtpPacket,
};
use nirvana_storage::vault_fts_history::{
    BookmarkTree, PasswordEntry, SyncReplicaId, VaultState, VisitType,
};

// ============================================================================
// Test Helpers: Minimal Valid Multi-Page PDF Builder & MV3 Manifest Builder
// ============================================================================

/// Builds a valid, spec-compliant ISO 32000-1 multi-page PDF with real text streams.
fn build_minimal_multipage_pdf(page_texts: &[&str]) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets: Vec<usize> = Vec::new();
    // Object 1: Catalog
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Object 2: Pages
    let page_count = page_texts.len();
    // Font is object 3; each page uses 2 objects: page dict (4 + 2*i) and content stream (5 + 2*i).
    let mut kids = String::new();
    for i in 0..page_count {
        let page_obj = 4 + 2 * i;
        kids.push_str(&format!("{page_obj} 0 R "));
    }
    offsets.push(pdf.len());
    pdf.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {kids}] /Count {page_count} >>\nendobj\n"
        )
        .as_bytes(),
    );

    // Object 3: Type1 Helvetica Font
    offsets.push(pdf.len());
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    // Page & Content objects
    for (i, text) in page_texts.iter().enumerate() {
        let page_obj = 4 + 2 * i;
        let content_obj = 5 + 2 * i;
        let escaped = text.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let stream_body = format!("BT /F1 18 Tf 72 700 Td ({escaped}) Tj ET\n");

        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{page_obj} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );

        offsets.push(pdf.len());
        pdf.extend_from_slice(
            format!(
                "{content_obj} 0 obj\n<< /Length {} >>\nstream\n{stream_body}endstream\nendobj\n",
                stream_body.len()
            )
            .as_bytes(),
        );
    }

    let xref_offset = pdf.len();
    let total_objs = offsets.len() + 1;
    pdf.extend_from_slice(format!("xref\n0 {total_objs}\n").as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {total_objs} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

/// Returns a valid Chrome Manifest V3 extension JSON with DNR + content scripts + host permissions.
fn sample_mv3_manifest_json() -> &'static str {
    r#"{
        "manifest_version": 3,
        "name": "Nirvana Guard Extension",
        "version": "1.2.0",
        "permissions": ["declarativeNetRequest", "storage", "scripting"],
        "host_permissions": ["https://*.example.com/*", "http://*.example.com/*", "https://ads.tracker.test/*"],
        "background": {
            "service_worker": "bg.js"
        },
        "content_scripts": [
            {
                "matches": ["https://*.example.com/*"],
                "js": ["content_inject.js"],
                "css": ["clean_ui.css"],
                "run_at": "document_end"
            }
        ]
    }"#
}

/// Builds a simple editable `DomTree` with a `<div contenteditable="true">` and a `<p>` text node.
fn build_editable_dom() -> (DomTree, NodeId, NodeId) {
    let mut tree = DomTree::new();
    let doc = tree.root_id();
    let html = tree.create_element("html");
    let body = tree.create_element("body");
    let editor_div = tree.create_element("div");
    let _ = tree.set_attribute(editor_div, "contenteditable", "true");
    let p = tree.create_element("p");
    let text = tree.create_text("Hello ");
    let _ = tree.append_child(doc, html);
    let _ = tree.append_child(html, body);
    let _ = tree.append_child(body, editor_div);
    let _ = tree.append_child(editor_div, p);
    let _ = tree.append_child(p, text);
    (tree, editor_div, text)
}

fn sample_sdp_offer() -> &'static str {
    concat!(
        "v=0\r\n",
        "o=- 4611731400430051336 2 IN IP4 127.0.0.1\r\n",
        "s=-\r\n",
        "t=0 0\r\n",
        "a=group:BUNDLE 0 1\r\n",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=mid:0\r\n",
        "a=ice-ufrag:ufragOfferA\r\n",
        "a=ice-pwd:passwordOfferAAAAAAAAAAAAAAAA\r\n",
        "a=setup:actpass\r\n",
        "a=sendrecv\r\n",
        "a=rtpmap:111 opus/48000/2\r\n",
        "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n",
        "c=IN IP4 0.0.0.0\r\n",
        "a=mid:1\r\n",
        "a=ice-ufrag:ufragOfferA\r\n",
        "a=ice-pwd:passwordOfferAAAAAAAAAAAAAAAA\r\n",
        "a=setup:actpass\r\n",
        "a=sendrecv\r\n",
        "a=rtpmap:96 VP9/90000\r\n",
    )
}

fn make_ice_candidate(foundation: &str, ip: [u8; 4], port: u16, priority: u32) -> IceCandidate {
    IceCandidate {
        foundation: foundation.to_string(),
        component: 1,
        transport: CandidateTransport::Udp,
        priority,
        address: SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port),
        candidate_type: CandidateType::Host,
        related_address: None,
        ufrag: None,
        generation: Some(0),
    }
}

// ============================================================================
// Tests 01–25: End-to-End Cross-Crate, Concurrency & Fuzz Stress Tests
// ============================================================================

#[test]
fn test_01_bootstrap_with_strict_preset_and_health_json() {
    let hub = PlatformServicesHub::with_defaults().expect("hub init");
    let boot_cfg = HubBootstrapConfig {
        security_preset: SecurityPreset::Strict,
        extra_filter_lists: vec!["||evil-beacon.test^$third-party".to_string()],
        initial_cname_mappings: vec![(
            "metrics.shop.example".to_string(),
            "tracker.doubleclick.net".to_string(),
            300,
        )],
        initial_mv3_manifests: vec![sample_mv3_manifest_json().to_string()],
        initial_bookmarks: vec![(
            "Nirvana Docs".to_string(),
            "https://docs.nirvana.example/guide".to_string(),
            vec!["docs".to_string(), "rust".to_string()],
        )],
        vault_master_password: Some("SuperSecretMasterPass!42".to_string()),
        vault_deterministic_seed: Some([0x11; 32]),
        warmup_viewport: Some((1080, 1920)),
    };

    let report = hub.bootstrap(&boot_cfg, 10_000).expect("bootstrap");
    assert_eq!(report.preset, SecurityPreset::Strict);
    assert!(report.network_rules_loaded >= 15);
    assert!(report.cosmetic_rules_loaded >= 4);
    assert_eq!(report.cname_mappings_registered, 1);
    assert_eq!(report.extensions_installed.len(), 1);
    assert_eq!(report.bookmarks_seeded, 1);
    assert!(report.vault_initialized);
    assert!(report.gpu_warmup_passes >= 4);

    let health = hub.health_report(10_500).expect("health");
    assert_eq!(health.overall_status, SubsystemHealthStatus::Healthy);
    assert_eq!(health.vault_state, Some(VaultState::Unlocked));
    assert_eq!(health.fts_stats.bookmark_entries, 1);

    let json = health.to_json();
    assert!(json.starts_with('{') && json.ends_with('}'));
    assert!(json.contains("\"profile_name\":\"Default\""));
    assert!(json.contains("\"vault_state\":\"unlocked\""));
    assert!(json.contains("\"installed_extensions\":1"));

    let summary = health.to_diagnostic_summary();
    assert!(summary.contains("Profile 'Default'"));
}

#[test]
fn test_02_privacy_shield_removeparam_surrogate_and_cname_uncloaking() {
    let hub = PlatformServicesHub::with_defaults().expect("hub init");
    let (net_n, cos_n) = hub
        .load_filter_list(SecurityPreset::Standard.builtin_filter_rules())
        .expect("load rules");
    assert!(net_n > 0 && cos_n > 0);
    hub.register_cname_mapping("stats.news.example", "collector.doubleclick.net", 600)
        .expect("cname");

    // 1. Tracking query param stripping (utm_source, fbclid)
    let clean_req = SubresourceRequest::new(
        1,
        10,
        1,
        "https://news.example/article?id=99&utm_source=newsletter&fbclid=abc123",
        "news.example",
        ResourceKind::XmlHttpRequest,
        1_000,
    );
    let clean_res = hub.intercept_subresource(&clean_req).expect("intercept");
    assert_eq!(clean_res.action, InterceptionAction::Allow);
    assert!(clean_res.url_was_rewritten());
    assert!(!clean_res.final_url.contains("utm_source"));
    assert!(!clean_res.final_url.contains("fbclid"));
    assert!(clean_res.final_url.contains("id=99"));
    assert!(!clean_res.stripped_tracking_params.is_empty());

    // 2. $redirect= surrogate neutralization for Google Analytics
    let ga_req = SubresourceRequest::new(
        2,
        10,
        1,
        "https://www.google-analytics.com/analytics.js",
        "news.example",
        ResourceKind::Script,
        1_100,
    );
    let ga_res = hub.intercept_subresource(&ga_req).expect("ga intercept");
    assert!(matches!(ga_res.action, InterceptionAction::ServeSurrogate { .. }));
    assert!(ga_res.surrogate.is_some());

    // 3. CNAME uncloaking blocks first-party alias pointing to doubleclick.net
    let cname_req = SubresourceRequest::new(
        3,
        10,
        1,
        "https://stats.news.example/collect",
        "news.example",
        ResourceKind::Script,
        1_200,
    );
    let cname_res = hub.intercept_subresource(&cname_req).expect("cname intercept");
    assert!(
        matches!(
            cname_res.action,
            InterceptionAction::BlockByShield {
                cname_cloaked: true,
                ..
            }
        ),
        "expected CNAME-cloaked block, got {:?}",
        cname_res.action
    );
}

#[test]
fn test_03_mv3_dnr_block_redirect_upgrade_and_modify_headers() {
    let hub = PlatformServicesHub::with_defaults().expect("hub init");
    let ext_id = hub
        .install_mv3_extension(sample_mv3_manifest_json(), 1_000)
        .expect("install ext");

    // Register dynamic DNR rules: block ads.tracker.test, upgrade http -> https on example.com,
    // and inject X-Nirvana-Guard request header.
    hub.with_network_mut(|net| {
        let block_rule = DnrRule {
            id: 101,
            priority: 10,
            action: DnrAction::Block,
            condition: DnrCondition {
                url_filter: Some("||ads.tracker.test^".to_string()),
                resource_types: vec![Mv3ResourceType::Script],
                ..DnrCondition::default()
            },
        };
        let upgrade_rule = DnrRule {
            id: 102,
            priority: 5,
            action: DnrAction::UpgradeScheme,
            condition: DnrCondition {
                url_filter: Some("http://shop.example.com/".to_string()),
                resource_types: vec![Mv3ResourceType::MainFrame],
                ..DnrCondition::default()
            },
        };
        let header_rule = DnrRule {
            id: 103,
            priority: 1,
            action: DnrAction::ModifyHeaders {
                request_headers: vec![ModifyHeaderInfo::set("X-Nirvana-Guard", "active")],
                response_headers: Vec::new(),
            },
            condition: DnrCondition {
                url_filter: Some("||shop.example.com/".to_string()),
                resource_types: vec![Mv3ResourceType::MainFrame, Mv3ResourceType::XmlHttpRequest],
                ..DnrCondition::default()
            },
        };
        net.mv3
            .dnr
            .update_dynamic_rules(&ext_id, &[], vec![block_rule, upgrade_rule, header_rule])?;
        Ok(())
    })
    .expect("add dnr rules");

    // 1. Block by DNR
    let blk_req = SubresourceRequest::new(
        10,
        1,
        1,
        "https://ads.tracker.test/pixel.js",
        "shop.example.com",
        ResourceKind::Script,
        2_000,
    );
    let blk_res = hub.intercept_subresource(&blk_req).expect("block");
    assert!(matches!(
        blk_res.action,
        InterceptionAction::BlockByDnr { rule_id: 101, .. }
    ));

    // 2. Navigation triggers UpgradeScheme + ModifyHeaders + ContentScriptInjectionPlan
    let nav = hub
        .evaluate_navigation(&NavigationRequest {
            request_id: 11,
            tab_id: 1,
            frame_id: 1,
            parent_frame_id: None,
            url: "http://shop.example.com/cart".to_string(),
            page_title: "Shop Cart".to_string(),
            visit_type: VisitType::Typed,
            record_in_history: true,
            now_ms: 2_100,
        })
        .expect("nav");
    assert!(nav.allowed);
    assert!(nav.upgraded_to_https);
    assert_eq!(nav.final_url, "https://shop.example.com/cart");
    assert!(
        nav.modified_request_headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-nirvana-guard") && v == "active")
    );
    assert_eq!(nav.content_script_plan.document_end.len(), 1);
    assert_eq!(
        nav.content_script_plan.document_end[0].js_files,
        vec!["content_inject.js".to_string()]
    );
}

#[test]
fn test_04_domain_shield_override_and_faraday_profile() {
    let hub = PlatformServicesHub::with_defaults().expect("hub init");
    let _ = hub
        .load_filter_list("||doubleclick.net^$third-party\n")
        .expect("load");

    // Shields up blocks doubleclick.net
    let req = SubresourceRequest::new(
        1,
        1,
        1,
        "https://ad.doubleclick.net/banner.js",
        "trusted.app",
        ResourceKind::Script,
        1_000,
    );
    let blocked = hub.intercept_subresource(&req).expect("blocked");
    assert!(blocked.action.is_blocked());

    // Shields down for trusted.app bypasses Privacy Shield and sets Faraday tier to Off
    hub.set_domain_shield_override("trusted.app", DomainShieldOverride::ShieldsDown)
        .expect("override");
    let allowed = hub.intercept_subresource(&req).expect("allowed");
    assert_eq!(allowed.action, InterceptionAction::Allow);
    assert!(allowed.shields_bypassed);

    let audit_down = hub
        .audit_origin_privacy("https://trusted.app/dashboard")
        .expect("audit");
    assert_eq!(audit_down.shield_override, DomainShieldOverride::ShieldsDown);
    assert_eq!(audit_down.faraday_profile.effective_tier, FingerprintTier::Off);
    assert!(!audit_down.faraday_profile.canvas_noise_active);

    // Strict override enables Faraday noise
    hub.set_domain_shield_override("untrusted.net", DomainShieldOverride::Strict)
        .expect("strict");
    let audit_strict = hub
        .audit_origin_privacy("https://untrusted.net/")
        .expect("audit strict");
    assert_eq!(
        audit_strict.faraday_profile.effective_tier,
        FingerprintTier::Strict
    );
    assert!(audit_strict.faraday_profile.canvas_noise_active);
    assert!(audit_strict.faraday_profile.webaudio_noise_active);
}

#[test]
fn test_05_navigation_end_to_end_records_sanitized_history() {
    let hub = PlatformServicesHub::with_defaults().expect("hub init");
    let _ = hub
        .load_filter_list(SecurityPreset::Standard.builtin_filter_rules())
        .expect("rules");

    let nav = hub
        .evaluate_navigation(&NavigationRequest {
            request_id: 1,
            tab_id: 5,
            frame_id: 1,
            parent_frame_id: None,
            url: "https://rust-lang.org/learn?utm_medium=social&gclid=xyz789".to_string(),
            page_title: "Learn Rust Programming".to_string(),
            visit_type: VisitType::Typed,
            record_in_history: true,
            now_ms: 5_000,
        })
        .expect("nav");
    assert!(nav.allowed);
    assert_eq!(nav.final_url, "https://rust-lang.org/learn");
    assert!(!nav.stripped_params.is_empty());

    let omni = hub.query_omnibox("rust learn", Some(5), 5_100).expect("omni");
    assert!(!omni.suggestions.is_empty());
    assert_eq!(omni.suggestions[0].url, "https://rust-lang.org/learn");
}

#[test]
fn test_06_vault_master_password_unlock_auto_lock_and_autofill_totp() {
    let mut cfg = BrowserProfileConfig::default();
    cfg.vault_policy.auto_lock_timeout_ms = 60_000;
    let hub = PlatformServicesHub::new(cfg).expect("hub");

    hub.initialize_vault("MasterKey#2026", 1_000, Some([0x22; 32]))
        .expect("init vault");

    // Standard RFC 6238 base32 secret "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ" ("12345678901234567890")
    let totp_uri = "otpauth://totp/GitHub:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=GitHub&digits=6&period=30";
    let entry_id = hub
        .add_password_credential(
            "GitHub Account",
            PasswordEntry {
                origin: "https://github.com".to_string(),
                username: "alice@example.com".to_string(),
                password: "CorrectHorseBatteryStaple!99".to_string(),
                totp_uri: Some(totp_uri.to_string()),
                recovery_codes: vec!["RC-1111".to_string()],
                form_submit_url: Some("https://github.com/session".to_string()),
                notes: "Primary dev account".to_string(),
            },
            vec!["work".to_string(), "git".to_string()],
            1_500,
        )
        .expect("add cred");

    // Origin-aware autofill + live TOTP generation
    let candidates = hub
        .autofill_for_origin("https://github.com/login", 1_700_000_000, 2_000)
        .expect("autofill");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].entry_id, entry_id);
    assert_eq!(candidates[0].username, "alice@example.com");
    assert!(candidates[0].password_masked.contains('•'));
    assert!(!candidates[0].password_masked.contains("CorrectHorse"));
    assert!(candidates[0].has_totp);
    let code = candidates[0].totp_code.as_deref().expect("totp code");
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_digit()));

    // Direct TOTP lookup matches
    let (direct_code, rem) = hub
        .generate_totp_for_entry(entry_id, 1_700_000_000, 2_100)
        .expect("direct totp");
    assert_eq!(direct_code, code);
    assert!((1..=30).contains(&rem));

    // Advance past auto-lock timeout (60_000 ms)
    let locked = hub.check_vault_auto_lock(100_000).expect("auto-lock check");
    assert!(locked);

    // Autofill fails while locked
    assert!(
        hub.autofill_for_origin("https://github.com/login", 1_700_000_000, 100_100)
            .is_err()
    );

    // Wrong password fails; right password unlocks
    assert!(hub.unlock_vault("WrongPassword", 100_200).is_err());
    hub.unlock_vault("MasterKey#2026", 100_300).expect("unlock");
    let after = hub
        .autofill_for_origin("https://github.com/login", 1_700_000_000, 100_400)
        .expect("autofill after unlock");
    assert_eq!(after.len(), 1);
}

#[test]
fn test_07_vault_blob_export_import_and_security_audit() {
    let hub_a = PlatformServicesHub::with_defaults().expect("hub_a");
    hub_a
        .initialize_vault("VaultPass#1", 1_000, Some([0x33; 32]))
        .expect("init");

    // Two credentials reusing the same weak password
    for (title, origin) in [("Site A", "https://a.example"), ("Site B", "https://b.example")] {
        let _ = hub_a
            .add_password_credential(
                title,
                PasswordEntry {
                    origin: origin.to_string(),
                    username: "bob".to_string(),
                    password: "password123".to_string(),
                    totp_uri: None,
                    recovery_codes: Vec::new(),
                    form_submit_url: None,
                    notes: String::new(),
                },
                Vec::new(),
                1_500,
            )
            .expect("add");
    }

    let audit = hub_a.audit_vault(2026, 12, 2_000).expect("audit");
    assert_eq!(audit.password_count, 2);
    assert!(!audit.reused_password_groups.is_empty());
    assert!(!audit.weak_password_ids.is_empty());
    assert_eq!(audit.missing_totp_ids.len(), 2);

    let blob = hub_a
        .with_storage_mut(|st| st.export_vault_blob(2_100))
        .expect("export blob");

    let hub_b = PlatformServicesHub::with_defaults().expect("hub_b");
    let imported = hub_b
        .with_storage_mut(|st| st.import_vault_blob(&blob, "VaultPass#1", 3_000))
        .expect("import blob");
    assert_eq!(imported, 2);

    let matches = hub_b
        .autofill_for_origin("https://a.example/signin", 1_700_000_000, 3_100)
        .expect("match");
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].title, "Site A");
}

#[test]
fn test_08_omnibox_fts5_bm25_frecency_with_bookmark_and_vault_badges() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    hub.initialize_vault("OmniPass#1", 1_000, Some([0x44; 32]))
        .expect("init vault");

    let _ = hub
        .add_password_credential(
            "GitLab",
            PasswordEntry {
                origin: "https://gitlab.example.com".to_string(),
                username: "dev".to_string(),
                password: "StrongPassword!98765".to_string(),
                totp_uri: None,
                recovery_codes: Vec::new(),
                form_submit_url: None,
                notes: String::new(),
            },
            Vec::new(),
            1_100,
        )
        .expect("cred");

    let _ = hub
        .add_bookmark(
            BookmarkTree::BOOKMARKS_BAR_ID,
            "GitLab Repositories",
            "https://gitlab.example.com/explore",
            vec!["code".to_string()],
            1_200,
        )
        .expect("bm");

    let _ = hub
        .record_visit(
            "https://gitlab.example.com/explore",
            "GitLab Repositories",
            "Open source repositories and CI/CD pipelines",
            VisitType::Typed,
            1_300,
        )
        .expect("visit");

    let plan = hub
        .plan_omnibox_navigation(
            "gitlab",
            "https://search.nirvana.example/?q={query}",
            Some(5),
            1_400,
        )
        .expect("plan");
    assert!(matches!(plan.intent, OmniboxInputIntent::SearchQuery { .. }));
    assert!(!plan.omnibox_result.suggestions.is_empty());
    let top = &plan.omnibox_result.suggestions[0];
    assert_eq!(top.url, "https://gitlab.example.com/explore");
    assert!(top.is_bookmarked);
    assert!(top.has_saved_credentials);

    assert_eq!(
        classify_omnibox_input("nirvana://settings", "https://s/?q={query}"),
        OmniboxInputIntent::InternalPage("nirvana://settings".to_string())
    );
    assert_eq!(
        classify_omnibox_input("example.org/docs", "https://s/?q={query}"),
        OmniboxInputIntent::NavigateUrl("https://example.org/docs".to_string())
    );
    assert_eq!(
        classify_omnibox_input("rust async runtime", "https://s/?q={query}"),
        OmniboxInputIntent::SearchQuery {
            query: "rust async runtime".to_string(),
            search_url: "https://s/?q=rust+async+runtime".to_string(),
        }
    );
}

#[test]
fn test_09_crdt_cross_device_delta_sync_bookmarks_history_vault() {
    let cfg_a = BrowserProfileConfig {
        sync_replica_id: SyncReplicaId(101),
        ..Default::default()
    };
    let cfg_b = BrowserProfileConfig {
        sync_replica_id: SyncReplicaId(202),
        ..Default::default()
    };

    let dev_a = PlatformServicesHub::new(cfg_a).expect("dev_a");
    let dev_b = PlatformServicesHub::new(cfg_b).expect("dev_b");

    dev_a
        .initialize_vault("SharedMaster#99", 1_000, Some([0x55; 32]))
        .expect("vault_a");
    dev_b
        .initialize_vault("SharedMaster#99", 1_000, Some([0x66; 32]))
        .expect("vault_b");

    let _ = dev_a
        .add_bookmark(
            BookmarkTree::BOOKMARKS_BAR_ID,
            "Device A Spec",
            "https://spec.nirvana.dev/crdt",
            vec!["sync".to_string()],
            2_000,
        )
        .expect("bm_a");
    let _ = dev_a
        .record_visit(
            "https://spec.nirvana.dev/crdt",
            "CRDT Sync Architecture",
            "Hybrid logical clock LWW element set",
            VisitType::Typed,
            2_100,
        )
        .expect("hist_a");
    let _ = dev_a
        .add_password_credential(
            "Sync Portal",
            PasswordEntry {
                origin: "https://sync.nirvana.dev".to_string(),
                username: "sync_user".to_string(),
                password: "EncryptedAcrossDevices!77".to_string(),
                totp_uri: None,
                recovery_codes: Vec::new(),
                form_submit_url: None,
                notes: String::new(),
            },
            Vec::new(),
            2_200,
        )
        .expect("cred_a");

    // Export delta from Device A and apply to Device B
    let delta_a = dev_a.export_sync_delta(0).expect("export a");
    let report_b = dev_b.apply_sync_delta(&delta_a, 3_000).expect("apply b");
    assert_eq!(report_b.applied_bookmarks, 1);
    assert_eq!(report_b.applied_history, 1);
    assert_eq!(report_b.applied_vault_entries, 1);

    // Device B omnibox now finds Device A's synced bookmark & history
    let omni_b = dev_b.query_omnibox("crdt", Some(5), 3_100).expect("omni_b");
    assert!(!omni_b.suggestions.is_empty());
    assert_eq!(omni_b.suggestions[0].url, "https://spec.nirvana.dev/crdt");

    let health_b = dev_b.health_report(3_200).expect("health_b");
    assert_eq!(health_b.vault_entry_count, 1);
    assert_eq!(health_b.crdt_summary.live_bookmarks, 1);
}

#[test]
fn test_10_pdf_viewer_parse_render_lru_cache_zoom_rotation() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let pdf_bytes = build_minimal_multipage_pdf(&[
        "Nirvana Engine Architecture Overview",
        "Page Two: Vulkan Compositor Pipeline",
        "Page Three: Privacy Shield & MV3",
    ]);

    let sid = hub
        .open_pdf_document(7, "https://docs.nirvana.dev/whitepaper.pdf", &pdf_bytes)
        .expect("open pdf");

    hub.with_pdf_session_mut(sid, |s| {
        assert_eq!(s.page_count(), 3);
        assert_eq!(s.pdf_version(), (1, 4));
        assert_eq!(s.current_page(), 0);
        assert_eq!(s.next_page(), 1);
        assert_eq!(s.prev_page(), 0);
        s.set_viewport(720, 1280);
        s.set_zoom(PdfZoomMode::Custom(0.5));
        assert_eq!(s.rotate_clockwise(), PdfRotation::Deg90);
        assert_eq!(s.rotate_counter_clockwise(), PdfRotation::Deg0);
        Ok(())
    })
    .expect("pdf nav");

    // First render = cache miss; second render = cache hit
    let p0_first = hub.render_pdf_page(sid, 0).expect("render 0");
    assert!(p0_first.width > 0 && p0_first.height > 0);
    assert!(!p0_first.pixels.is_empty());

    let p0_second = hub.render_pdf_page(sid, 0).expect("render 0 hit");
    assert_eq!(p0_first.width, p0_second.width);

    hub.with_pdf_session_mut(sid, |s| {
        let stats = s.cache_stats();
        assert_eq!(stats.cache_misses, 1);
        assert_eq!(stats.cache_hits, 1);
        assert_eq!(stats.cached_pages, 1);
        let prefetch = s.prefetch_candidates(1);
        assert_eq!(prefetch, vec![1]);
        Ok(())
    })
    .expect("cache stats");
}

#[test]
fn test_11_pdf_text_extraction_search_and_budget_eviction() {
    let cfg = BrowserProfileConfig {
        pdf_cache_budget_bytes: 2 * 1024 * 1024,
        ..Default::default()
    };
    let hub = PlatformServicesHub::new(cfg).expect("hub");
    let pdf_bytes = build_minimal_multipage_pdf(&[
        "Chapter One introduces Nirvana Browser.",
        "Chapter Two details WebRTC and Nirvana Shield.",
    ]);

    let sid = hub
        .open_pdf_document(8, "file:///sample.pdf", &pdf_bytes)
        .expect("open");

    let text0 = hub
        .with_pdf_session_mut(sid, |s| s.extract_page_text(0))
        .expect("extract");
    assert!(text0.contains("Nirvana"));

    let matches = hub.search_pdf(sid, "nirvana", false).expect("search");
    assert!(matches.len() >= 2);

    hub.with_pdf_session_mut(sid, |s| {
        let first = s.next_search_match().expect("match 1");
        assert!(first.page_index <= 1);
        s.set_zoom(PdfZoomMode::Custom(0.5));
        let _ = s.render_page(0)?;
        let _ = s.render_page(1)?;
        let (evicted, freed) = s.evict_until_within(0);
        assert!(evicted >= 1);
        assert!(freed > 0);
        Ok(())
    })
    .expect("search & evict");
}

#[test]
fn test_12_webrtc_sdp_ice_stun_probe_and_rtp_jitter_pipeline() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let call_id = hub
        .create_webrtc_call(WebRtcCallInit {
            tab_id: 12,
            ice_role: IceRole::Controlling,
            dtls_role: DtlsRole::Client,
            local_ufrag: "localUfrag01".to_string(),
            local_pwd: "localPassword0123456789ABCDEF".to_string(),
            local_cert_der: vec![0x30, 0x82, 0x01, 0x0A],
            expected_remote_fingerprint: None,
            seed: 0xCAFE_BABE,
        })
        .expect("create call");

    hub.with_webrtc_call_mut(call_id, |call| {
        call.set_local_sdp(sample_sdp_offer())?;
        call.set_remote_sdp(sample_sdp_offer())?;
        call.add_local_ice_candidate(make_ice_candidate("f1", [192, 168, 1, 10], 50000, 2130706431), 1_000);
        call.add_remote_ice_candidate(make_ice_candidate("f2", [192, 168, 1, 20], 50002, 2130706431), 1_050);
        assert_eq!(call.ice_exchange_log().len(), 2);

        let probe = call.build_stun_binding_probe([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])?;
        assert!(probe.is_valid_stun);
        assert!(probe.encoded_bytes.len() >= 20);

        // Ingest anchor packet 100, then out-of-order 102 before 101
        let pkt0 = NetRtpPacket {
            version: 2,
            padding: false,
            extension: false,
            marker: false,
            payload_type: 111,
            sequence_number: 100,
            timestamp: 0,
            ssrc: 0x1122_3344,
            csrcs: Vec::new(),
            extension_profile: 0,
            extension_data: Vec::new(),
            payload: vec![0xAA; 40],
            padding_len: 0,
        };
        let pkt2 = NetRtpPacket {
            sequence_number: 102,
            timestamp: 1920,
            ..pkt0.clone()
        };
        let pkt1 = NetRtpPacket {
            sequence_number: 101,
            timestamp: 960,
            ..pkt0.clone()
        };
        call.ingest_rtp_packet(&pkt0, 30_000);
        call.ingest_rtp_packet(&pkt2, 50_000);
        call.ingest_rtp_packet(&pkt1, 52_000);

        let act0 = call.poll_audio_playout(90_000);
        assert!(matches!(act0, PlayoutAction::Deliver(ref p) if p.sequence_number == 100));
        let act1 = call.poll_audio_playout(110_000);
        assert!(matches!(act1, PlayoutAction::Deliver(ref p) if p.sequence_number == 101));
        let act2 = call.poll_audio_playout(130_000);
        assert!(matches!(act2, PlayoutAction::Deliver(ref p) if p.sequence_number == 102));

        let stats = call.media_stats();
        assert_eq!(stats.total_rtp_ingested, 3);
        assert_eq!(stats.audio_jitter.packets_delivered, 3);
        Ok(())
    })
    .expect("webrtc pipeline");
}

#[test]
fn test_13_webrtc_webcodecs_video_decoder_and_av_lip_sync() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let call_id = hub
        .create_webrtc_call(WebRtcCallInit {
            tab_id: 13,
            ice_role: IceRole::Controlled,
            dtls_role: DtlsRole::Server,
            local_ufrag: "ufragSrv".to_string(),
            local_pwd: "pwdServer0123456789ABCDEFGH".to_string(),
            local_cert_der: vec![0x30, 0x82, 0x01, 0x0A],
            expected_remote_fingerprint: None,
            seed: 0xBEEF_1234,
        })
        .expect("call");

    hub.with_webrtc_call_mut(call_id, |call| {
        call.configure_video_decoder(VideoDecoderConfig::new("vp09.00.10.08"))?;

        // Anchor master audio clock at 100ms media PTS at 100ms wall time
        call.update_audio_clock(100_000, 100_000);
        call.update_audio_clock(120_000, 120_000);

        // In-sync video frame (125ms PTS at 120ms wall time -> +5ms offset)
        let dec_ok = call.evaluate_video_sync(125_000, 120_000, 33_333);
        assert_eq!(dec_ok, SyncDecision::RenderNow);

        // Very late video frame (10ms PTS at 120ms wall time -> -110ms behind)
        let dec_late = call.evaluate_video_sync(10_000, 120_000, 33_333);
        assert!(matches!(dec_late, SyncDecision::DropLate { .. }));

        let lip = call.lip_sync_telemetry(120_000);
        assert_eq!(lip.playback_rate, 1.0);
        assert!(lip.current_media_time_us.is_some());
        Ok(())
    })
    .expect("sync");
}

#[test]
fn test_14_rich_editor_beforeinput_policy_and_undo_redo() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let (tree, _div, text_node) = build_editable_dom();
    let sid = hub
        .create_editor_session_from_tree(14, 1, tree)
        .expect("editor");

    hub.with_editor_session_mut(sid, |sess| {
        sess.before_input_policy = BeforeInputPolicy {
            max_insert_chars: Some(32),
            blocked_substrings: vec!["<script".to_string()],
            read_only: false,
        };
        // Collapse selection at end of "Hello "
        sess.editor
            .selection
            .collapse(&sess.editor.tree, &mut sess.editor.registry, Some(text_node), 6)
            .expect("collapse");

        // Valid insert succeeds
        sess.exec_command_guarded(EditCommand::InsertText("Nirvana!".to_string()))?;

        // Hostile XSS substring blocked by policy
        let blocked = sess.exec_command_guarded(EditCommand::InsertText("<script>alert(1)</script>".to_string()));
        assert!(blocked.is_err());

        // Oversized insert (> 32 chars) blocked by policy
        let too_big = sess.exec_command_guarded(EditCommand::InsertText("A".repeat(64)));
        assert!(too_big.is_err());

        let summary = sess.undo_summary();
        assert!(summary.can_undo);
        assert_eq!(summary.blocked_by_policy_count, 2);

        // Undo works cleanly
        sess.exec_command_guarded(EditCommand::Undo)?;
        assert!(sess.undo_summary().can_redo);
        Ok(())
    })
    .expect("editor session");
}

#[test]
fn test_15_html5_form_validation_and_multipart_submission() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let sid = hub.create_editor_session(15, 1).expect("editor");

    hub.with_editor_session_mut(sid, |sess| {
        let mut email_spec = InputConstraintSpec::input(InputType::Email);
        email_spec.value = "not-an-email".to_string();
        email_spec.required = true;

        let mut data = FormDataSet::new();
        data.append("email", "not-an-email");
        let invalid_out = sess.validate_specs_and_submit(
            &[email_spec.clone()],
            &data,
            FormSubmissionEncoding::MultipartFormData,
        );
        assert!(!invalid_out.valid);
        assert_eq!(invalid_out.invalid_control_count, 1);
        assert!(invalid_out.serialized_body.is_empty());

        // Fix email and submit as multipart/form-data
        email_spec.value = "alice@nirvana.example".to_string();
        let mut valid_data = FormDataSet::new();
        valid_data.append("email", "alice@nirvana.example");
        valid_data.append("bio", "Rust systems engineer");

        let valid_out = sess.validate_specs_and_submit(
            &[email_spec],
            &valid_data,
            FormSubmissionEncoding::MultipartFormData,
        );
        assert!(valid_out.valid);
        assert_eq!(valid_out.invalid_control_count, 0);
        assert!(valid_out.content_type.starts_with("multipart/form-data; boundary="));
        let body_str = String::from_utf8_lossy(&valid_out.serialized_body);
        assert!(body_str.contains("alice@nirvana.example"));
        assert!(body_str.contains("Rust systems engineer"));
        assert_eq!(sess.submission_counts(), (2, 1));
        Ok(())
    })
    .expect("form submission");
}

#[test]
fn test_16_gpu_atlas_glyphs_sprites_and_render_graph_compilation() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    hub.begin_gpu_frame(FrameIndex(1)).expect("frame 1");

    let glyph_key = GlyphAtlasKey::new(1, 65, 16.0, SubpixelPhase::P0, GlyphFormat::Alpha8);
    let glyph_pixels = vec![0xFFu8; 16 * 16];
    let raster = GlyphRasterInput {
        width: 16,
        height: 16,
        input_format: GlyphFormat::Alpha8,
        pixels: &glyph_pixels,
        metrics: GlyphMetrics {
            bearing_x: 1.0,
            bearing_y: 14.0,
            advance_x: 12.0,
            bitmap_width: 16,
            bitmap_height: 16,
            sdf_spread_px: 0.0,
            sdf_padding_px: 0,
            sdf_base_size_px: 0.0,
        },
    };
    let cached = hub.insert_gpu_glyph(glyph_key, raster).expect("insert glyph");
    assert_eq!(cached.metrics.bitmap_width, 16);

    let sprite_rgba = vec![200u8; 32 * 32 * 4];
    let region = hub.upload_gpu_sprite(32, 32, &sprite_rgba).expect("sprite");
    assert_eq!(region.inner_rect.width, 32);

    let (compiled, summary) = hub
        .compile_gpu_frame_graph(1080, 1920, true)
        .expect("render graph");
    assert_eq!(summary.compiled_pass_count, compiled.execution_order.len());
    assert!(summary.compiled_pass_count >= 5);

    let gpu_tel = hub.gpu_telemetry().expect("gpu tel");
    assert_eq!(gpu_tel.current_frame, 1);
    assert_eq!(gpu_tel.glyph_stats.live_glyphs, 1);
    assert_eq!(gpu_tel.image_atlas_live_allocations, 1);
    assert!(gpu_tel.total_vram_bytes > 0);
    assert_eq!(gpu_tel.total_render_graphs_compiled, 1);
}

#[test]
fn test_17_cross_subsystem_memory_pressure_reclamation() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    hub.initialize_vault("PressurePass#1", 1_000, Some([0x77; 32]))
        .expect("init vault");

    // Populate PDF cache
    let pdf_bytes = build_minimal_multipage_pdf(&["Page One", "Page Two"]);
    let sid = hub
        .open_pdf_document(1, "https://example.com/doc.pdf", &pdf_bytes)
        .expect("open pdf");
    let _ = hub.render_pdf_page(sid, 0).expect("render 0");
    let _ = hub.render_pdf_page(sid, 1).expect("render 1");

    // Populate network audit ring with 300 entries
    for i in 0..300u64 {
        let req = SubresourceRequest::new(
            i + 1,
            1,
            1,
            format!("https://cdn.example.com/asset_{i}.png"),
            "example.com",
            ResourceKind::Image,
            2_000 + i,
        );
        let _ = hub.intercept_subresource(&req).expect("req");
    }

    let before = hub.health_report(3_000).expect("before");
    assert!(before.pdf_cache_bytes > 0);
    assert_eq!(before.network_stats.audit_retained, 300);

    // Trigger Critical memory pressure
    let reclaim = hub
        .handle_memory_pressure(PressureLevel::Critical, 3_500)
        .expect("reclaim");
    assert_eq!(reclaim.requested_level, PressureLevel::Critical);
    assert!(reclaim.pdf_tiles_evicted >= 2);
    assert!(reclaim.pdf_bytes_freed > 0);
    assert!(reclaim.audit_entries_trimmed >= 260);
    assert!(reclaim.vault_auto_locked);

    let after = hub.health_report(3_600).expect("after");
    assert_eq!(after.pdf_cache_bytes, 0);
    assert_eq!(after.vault_state, Some(VaultState::Locked));
    assert_eq!(after.overall_status, SubsystemHealthStatus::Locked);
}

#[test]
fn test_18_tab_close_cascading_cleanup_and_resource_usage() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let tab_id = 42;

    let _ = hub
        .evaluate_navigation(&NavigationRequest {
            request_id: 1,
            tab_id,
            frame_id: 1,
            parent_frame_id: None,
            url: "https://workspace.example/doc".to_string(),
            page_title: "Workspace Doc".to_string(),
            visit_type: VisitType::Typed,
            record_in_history: true,
            now_ms: 1_000,
        })
        .expect("nav");

    let pdf_bytes = build_minimal_multipage_pdf(&["Tab 42 PDF"]);
    let _ = hub
        .open_pdf_document(tab_id, "https://workspace.example/a.pdf", &pdf_bytes)
        .expect("pdf");
    let _ = hub
        .create_webrtc_call(WebRtcCallInit {
            tab_id,
            ice_role: IceRole::Controlling,
            dtls_role: DtlsRole::Client,
            local_ufrag: "u42".to_string(),
            local_pwd: "pwd42_0123456789ABCDEFGH".to_string(),
            local_cert_der: vec![1, 2, 3],
            expected_remote_fingerprint: None,
            seed: 42,
        })
        .expect("call");
    let _ = hub.create_editor_session(tab_id, 1).expect("editor");

    let usage = hub.tab_resource_usage(tab_id).expect("usage");
    assert_eq!(usage.navigation_count, 1);
    assert_eq!(usage.open_pdf_sessions, 1);
    assert_eq!(usage.active_webrtc_calls, 1);
    assert_eq!(usage.active_editor_sessions, 1);

    let (pdf_c, calls_c, ed_c) = hub.on_tab_closed(tab_id, 2_000).expect("close tab");
    assert_eq!((pdf_c, calls_c, ed_c), (1, 1, 1));

    let after = hub.tab_resource_usage(tab_id).expect("after");
    assert_eq!(after.open_pdf_sessions, 0);
    assert_eq!(after.active_webrtc_calls, 0);
    assert_eq!(after.active_editor_sessions, 0);
}

#[test]
fn test_19_multi_profile_manager_isolation_and_vault_auto_lock_on_switch() {
    let mut mgr = ProfileManager::new();
    let p_work = mgr
        .create_profile(BrowserProfileConfig::mobile_strict(ProfileId(1), "Work"))
        .expect("work");
    let p_incog = mgr.create_incognito_profile().expect("incog");
    assert_eq!(mgr.len(), 2);

    // Initialize Work vault & record a visit in Work; verify Incognito does NOT persist history
    mgr.get_profile(p_work)
        .expect("work hub")
        .initialize_vault("WorkVault#99", 1_000, Some([0x88; 32]))
        .expect("init");
    let _ = mgr
        .get_profile(p_work)
        .expect("work hub")
        .record_visit(
            "https://internal.corp.example",
            "Corp Portal",
            "",
            VisitType::Typed,
            1_100,
        )
        .expect("work visit");

    let incog_res = mgr
        .get_profile(p_incog)
        .expect("incog hub")
        .record_visit(
            "https://secret.example",
            "Secret",
            "",
            VisitType::Typed,
            1_200,
        )
        .expect("incog visit");
    assert!(incog_res.is_none());

    // Switching from Work to Incognito locks Work's vault automatically
    let sw = mgr.switch_active_profile(p_incog).expect("switch");
    assert_eq!(sw.previous_profile_id, Some(p_work));
    assert_eq!(sw.active_profile_id, p_incog);
    assert!(sw.previous_vault_locked);

    let fleet_json = mgr.export_fleet_health_json(2_000).expect("fleet json");
    assert!(fleet_json.contains("\"Work\""));
    assert!(fleet_json.contains("\"Incognito\""));

    let fleet_pressure = mgr
        .broadcast_memory_pressure(PressureLevel::Moderate, 2_100)
        .expect("broadcast");
    assert_eq!(fleet_pressure.profiles_processed, 2);

    assert_eq!(mgr.close_all_incognito_profiles(), 1);
    assert_eq!(mgr.len(), 1);
}

#[test]
fn test_20_site_data_clear_and_origin_privacy_audit() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let _ = hub
        .record_visit(
            "https://shop.example/item",
            "Shop Item",
            "",
            VisitType::Link,
            1_000,
        )
        .expect("visit 1");
    let _ = hub
        .record_visit(
            "https://keep.example/home",
            "Keep Home",
            "",
            VisitType::Typed,
            1_100,
        )
        .expect("visit 2");
    hub.set_domain_shield_override("shop.example", DomainShieldOverride::ShieldsDown)
        .expect("ov");

    let report = hub
        .clear_site_data(&SiteDataClearScope::for_domain("shop.example"), 2_000)
        .expect("clear domain");
    assert_eq!(report.history_entries_deleted, 1);

    let audit = hub
        .audit_origin_privacy("https://shop.example/item")
        .expect("audit");
    assert_eq!(audit.shield_override, DomainShieldOverride::Default);
    assert!(audit.is_secure_transport);

    let omni = hub.query_omnibox("keep", Some(5), 2_100).expect("omni");
    assert_eq!(omni.suggestions.len(), 1);
    assert_eq!(omni.suggestions[0].url, "https://keep.example/home");
}

#[test]
fn test_21_origin_permissions_secure_context_ttl_and_site_engagement() {
    let mut perms = OriginPermissionStore::new(false);
    // Insecure http:// rejected for Camera
    assert!(
        perms
            .set_permission(
                "http://insecure.example",
                SitePermissionKind::Camera,
                PermissionDecision::Allow,
                1_000,
                None,
            )
            .is_err()
    );

    // AllowOnce consumed on first check
    perms
        .set_permission(
            "https://meet.example",
            SitePermissionKind::Microphone,
            PermissionDecision::AllowOnce,
            1_000,
            None,
        )
        .expect("set once");
    assert_eq!(
        perms.check_permission("https://meet.example", SitePermissionKind::Microphone, 1_100),
        PermissionDecision::Allow
    );
    assert_eq!(
        perms.check_permission("https://meet.example", SitePermissionKind::Microphone, 1_200),
        PermissionDecision::Prompt
    );

    // TTL expiry
    perms
        .set_permission(
            "https://meet.example",
            SitePermissionKind::Camera,
            PermissionDecision::Allow,
            1_000,
            Some(5_000),
        )
        .expect("set ttl");
    assert_eq!(
        perms.check_permission("https://meet.example", SitePermissionKind::Camera, 7_000),
        PermissionDecision::Prompt
    );

    // Site engagement scoring + decay
    let mut eng = SiteEngagementTracker::new();
    let _ = eng.record_signal("https://meet.example", EngagementSignal::WebRtcCall, 1_000);
    let _ = eng.record_signal("https://meet.example", EngagementSignal::BookmarkAdded, 2_000);
    assert_eq!(
        eng.level_for("https://meet.example", 2_000),
        EngagementLevel::Medium
    );
    // 14 days later -> decayed by 10.0 pts -> 0.0
    assert_eq!(
        eng.level_for("https://meet.example", 2_000 + 14 * 86_400_000),
        EngagementLevel::None
    );

    // Diagnostic bundle JSON export
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let health = hub.health_report(5_000).expect("health");
    let mut bus = HubEventBus::new(16);
    let _ = bus.emit(5_000, Some(1), HubEventKind::NavigationAllowed, "https://meet.example");
    let bundle = export_diagnostic_bundle_json(&health, &bus, &perms, &eng, 5, 5_000);
    assert!(bundle.contains("\"health\":"));
    assert!(bundle.contains("\"events\":"));
    assert!(bundle.contains("\"navigation_allowed\""));
}

#[test]
fn test_22_metrics_diff_profiler_between_health_snapshots() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    let _ = hub
        .load_filter_list("||doubleclick.net^$third-party\n")
        .expect("rules");
    let h1 = hub.health_report(1_000).expect("h1");

    let req1 = SubresourceRequest::new(
        1,
        1,
        1,
        "https://ad.doubleclick.net/ad.js",
        "news.example",
        ResourceKind::Script,
        1_200,
    );
    let req2 = SubresourceRequest::new(
        2,
        1,
        1,
        "https://news.example/app.js",
        "news.example",
        ResourceKind::Script,
        1_300,
    );
    let _ = hub.intercept_subresource(&req1).expect("r1");
    let _ = hub.intercept_subresource(&req2).expect("r2");
    let _ = hub.query_omnibox("news", Some(3), 1_400).expect("omni");
    hub.begin_gpu_frame(FrameIndex(5)).expect("frame 5");

    let h2 = hub.health_report(2_000).expect("h2");
    let diff = PlatformHubMetricsDiff::between(&h1, &h2);
    assert_eq!(diff.elapsed_ms, 1_000);
    assert_eq!(diff.requests_delta, 2);
    assert_eq!(diff.shield_blocks_delta, 1);
    assert_eq!(diff.omnibox_queries_delta, 1);
    assert_eq!(diff.gpu_frames_delta, 5);
    assert!((diff.block_rate_percent - 50.0).abs() < 0.01);
    let json = diff.to_json();
    assert!(json.contains("\"requests_delta\":2"));
    assert!(json.contains("\"block_rate_percent\":50.0000"));
}

#[test]
fn test_23_multithreaded_concurrent_vault_omnibox_dnr_pdf_gpu_stress() {
    let hub = Arc::new(PlatformServicesHub::with_defaults().expect("hub"));
    let _ = hub
        .load_filter_list(SecurityPreset::Strict.builtin_filter_rules())
        .expect("rules");
    hub.initialize_vault("ConcurrentMaster!7", 1_000, Some([0x99; 32]))
        .expect("vault");
    let _ = hub
        .add_password_credential(
            "Concurrent App",
            PasswordEntry {
                origin: "https://app.concurrent.test".to_string(),
                username: "worker".to_string(),
                password: "ThreadSafePassword!2026".to_string(),
                totp_uri: Some(
                    "otpauth://totp/App:worker?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=6&period=30"
                        .to_string(),
                ),
                recovery_codes: Vec::new(),
                form_submit_url: None,
                notes: String::new(),
            },
            vec!["stress".to_string()],
            1_100,
        )
        .expect("cred");

    let pdf_bytes = Arc::new(build_minimal_multipage_pdf(&[
        "Concurrent PDF Stress Page",
    ]));
    let pdf_sid = hub
        .open_pdf_document(1, "https://app.concurrent.test/manual.pdf", &pdf_bytes)
        .expect("open pdf");

    let mut handles = Vec::new();
    for tid in 0..8u64 {
        let h = Arc::clone(&hub);
        handles.push(thread::spawn(move || {
            for iter in 0..40u64 {
                let ts = 2_000 + tid * 100 + iter;
                // Interleave network, omnibox, vault autofill, PDF render, GPU frame, and health JSON
                let req = SubresourceRequest::new(
                    tid * 1_000 + iter,
                    tid + 1,
                    1,
                    if iter % 2 == 0 {
                        "https://ad.doubleclick.net/track.js"
                    } else {
                        "https://app.concurrent.test/main.js?utm_source=bench"
                    },
                    "app.concurrent.test",
                    ResourceKind::Script,
                    ts,
                );
                let _ = h.intercept_subresource(&req).expect("intercept");
                let _ = h
                    .record_visit(
                        &format!("https://app.concurrent.test/page/{tid}/{iter}"),
                        "Concurrent Page",
                        "stress testing",
                        VisitType::Link,
                        ts,
                    )
                    .expect("visit");
                let _ = h.query_omnibox("concurrent", Some(5), ts).expect("omni");
                let cands = h
                    .autofill_for_origin("https://app.concurrent.test/login", 1_700_000_000, ts)
                    .expect("autofill");
                assert_eq!(cands.len(), 1);
                let _ = h.render_pdf_page(pdf_sid, 0).expect("pdf render");
                h.begin_gpu_frame(FrameIndex(iter + 1)).expect("gpu frame");
                if iter % 10 == 0 {
                    let json = h.export_health_json(ts).expect("health json");
                    assert!(json.starts_with('{'));
                }
            }
        }));
    }

    for handle in handles {
        handle.join().expect("worker thread panicked");
    }

    let final_health = hub.health_report(99_999).expect("final health");
    assert_eq!(final_health.network_stats.total_requests, 8 * 40);
    assert_eq!(final_health.total_omnibox_queries, 8 * 40);
    assert_eq!(final_health.total_autofill_lookups, 8 * 40);
}

#[test]
fn test_24_hostile_input_fuzzing_all_subsystems() {
    let hub = PlatformServicesHub::with_defaults().expect("hub");
    hub.initialize_vault("FuzzMaster!1", 1_000, Some([0xAA; 32]))
        .expect("vault");

    // 1. Hostile URLs & NUL / giant inputs to interception & omnibox
    let long_url = format!("https://evil.test/{}?utm_source={}", "a".repeat(8192), "b".repeat(4096));
    let hostile_urls = [
        "",
        "   ",
        "://broken",
        "javascript:alert(1)",
        "http://[::1]:99999/\0\r\nInjected: header",
        long_url.as_str(),
    ];
    for (idx, u) in hostile_urls.iter().enumerate() {
        let req = SubresourceRequest::new(
            idx as u64 + 1,
            1,
            1,
            *u,
            "host.example",
            ResourceKind::Other,
            2_000,
        );
        let _ = hub.intercept_subresource(&req);
        let _ = hub.query_omnibox(u, Some(5), 2_000);
        let _ = hub.autofill_for_origin(u, 1_700_000_000, 2_000);
    }

    // 2. Corrupt / truncated / hostile PDF bytes must return Err cleanly (never panic)
    let corrupt_pdfs: &[&[u8]] = &[
        b"",
        b"%PDF-1.7\n",
        b"NOT A PDF AT ALL",
        b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 1 0 R >>\nendobj\nstartxref\n999999\n%%EOF",
        &[0xFF; 512],
    ];
    for bytes in corrupt_pdfs {
        assert!(hub.open_pdf_document(1, "https://evil.test/bad.pdf", bytes).is_err());
    }

    // 3. Invalid MV3 JSON & deeply nested JSON rejected gracefully
    assert!(hub.install_mv3_extension("{not valid json", 3_000).is_err());
    let deep_json = format!("{}{}", "[".repeat(128), "]".repeat(128));
    assert!(hub.install_mv3_extension(&deep_json, 3_000).is_err());

    // 4. Invalid SDP rejected gracefully
    let call_id = hub
        .create_webrtc_call(WebRtcCallInit {
            tab_id: 1,
            ice_role: IceRole::Controlling,
            dtls_role: DtlsRole::Client,
            local_ufrag: "u".to_string(),
            local_pwd: "pwd_0123456789ABCDEFGH".to_string(),
            local_cert_der: vec![1, 2],
            expected_remote_fingerprint: None,
            seed: 1,
        })
        .expect("call");
    assert!(
        hub.with_webrtc_call_mut(call_id, |c| c.set_remote_sdp("garbage-sdp-no-version\r\n"))
            .is_err()
    );

    // 5. Invalid zero-dimension GPU sprite rejected gracefully
    assert!(hub.upload_gpu_sprite(0, 0, &[]).is_err());
}

#[test]
fn test_25_quota_enforcement_and_invalid_config_rejection() {
    // Invalid configs must fail validation
    let bad_cfg = BrowserProfileConfig {
        profile_name: "   ".to_string(),
        ..Default::default()
    };
    assert!(matches!(
        PlatformServicesHub::new(bad_cfg),
        Err(PlatformHubError::InvalidArgument(_))
    ));

    let tight_cfg = BrowserProfileConfig {
        max_pdf_sessions: 1,
        max_webrtc_calls: 1,
        max_editor_sessions: 1,
        ..Default::default()
    };
    let hub = PlatformServicesHub::new(tight_cfg).expect("tight hub");

    let pdf = build_minimal_multipage_pdf(&["Quota PDF"]);
    let _ = hub.open_pdf_document(1, "https://a.test/1.pdf", &pdf).expect("pdf 1");
    assert!(matches!(
        hub.open_pdf_document(1, "https://a.test/2.pdf", &pdf),
        Err(PlatformHubError::QuotaExceeded(_))
    ));

    let _ = hub
        .create_webrtc_call(WebRtcCallInit {
            tab_id: 1,
            ice_role: IceRole::Controlling,
            dtls_role: DtlsRole::Client,
            local_ufrag: "u1".to_string(),
            local_pwd: "p1_0123456789ABCDEFGH".to_string(),
            local_cert_der: vec![1],
            expected_remote_fingerprint: None,
            seed: 1,
        })
        .expect("call 1");
    assert!(matches!(
        hub.create_webrtc_call(WebRtcCallInit {
            tab_id: 1,
            ice_role: IceRole::Controlling,
            dtls_role: DtlsRole::Client,
            local_ufrag: "u2".to_string(),
            local_pwd: "p2_0123456789ABCDEFGH".to_string(),
            local_cert_der: vec![1],
            expected_remote_fingerprint: None,
            seed: 2,
        }),
        Err(PlatformHubError::QuotaExceeded(_))
    ));

    let _ = hub.create_editor_session(1, 1).expect("ed 1");
    assert!(matches!(
        hub.create_editor_session(1, 2),
        Err(PlatformHubError::QuotaExceeded(_))
    ));
}
