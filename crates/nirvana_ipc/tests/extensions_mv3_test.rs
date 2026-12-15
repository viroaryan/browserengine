//! Brutal integration & stress test suite for the Chrome Manifest V3 Extensions Runtime.

use std::collections::BTreeMap;
use std::time::Instant;

use nirvana_ipc::extensions_mv3::{
    ContentScriptSpec, DnrAction, DnrCondition, DnrQuotaConfig, DnrRegex, DnrRequestContext,
    DnrRule, DnrRuleEngine, DnrTerminalDecision, DomainType, DynamicContentScript,
    ExecutionContextKind, ExecutionWorld, ExtensionApiTarget, ExtensionId, ExtensionRegistry,
    FrameNavigationContext, IsolatedWorldAccessKind, MatchPattern, MessageEndpoint,
    ModifyHeaderInfo, Mv3CspPolicy, Mv3Error, Mv3ExtensionRuntime, Mv3Manifest, Mv3Value,
    OneShotResponse, ParsedExtensionUrl, Permission, PortDisconnectReason, PortEvent,
    QueryKeyValue, QueryTransform, RedirectSpec, ResourceType, RunAt, ServiceWorkerState,
    StorageAccessLevel, StorageAreaKind, UrlTransform, match_dnr_url_filter,
};

fn full_valid_manifest_json(name: &str, key: &str) -> String {
    format!(
        r#"{{
            "manifest_version": 3,
            "name": "{name}",
            "version": "1.4.2",
            "description": "Sovereign MV3 Extension",
            "key": "{key}",
            "permissions": [
                "storage",
                "declarativeNetRequest",
                "declarativeNetRequestFeedback",
                "scripting",
                "activeTab"
            ],
            "optional_permissions": ["cookies", "tabs"],
            "host_permissions": ["https://*.example.com/*", "http://legacy.example.org/*"],
            "optional_host_permissions": ["https://*.partner.io/*"],
            "background": {{
                "service_worker": "bg/sw.js",
                "type": "module"
            }},
            "content_scripts": [
                {{
                    "matches": ["*://*.example.com/*"],
                    "exclude_matches": ["*://admin.example.com/*"],
                    "include_globs": ["*example.com/app/*"],
                    "exclude_globs": ["*example.com/app/secret*"],
                    "css": ["styles/inject.css"],
                    "js": ["scripts/early.js"],
                    "run_at": "document_start",
                    "all_frames": false,
                    "world": "ISOLATED"
                }},
                {{
                    "matches": ["https://*.example.com/*"],
                    "js": ["scripts/frames.js"],
                    "run_at": "document_end",
                    "all_frames": true,
                    "match_about_blank": true,
                    "match_origin_as_fallback": true,
                    "world": "ISOLATED"
                }}
            ],
            "declarative_net_request": {{
                "rule_resources": [
                    {{ "id": "ruleset_ads", "enabled": true, "path": "rules/ads.json" }},
                    {{ "id": "ruleset_extra", "enabled": false, "path": "rules/extra.json" }}
                ]
            }},
            "content_security_policy": {{
                "extension_pages": "script-src 'self' 'wasm-unsafe-eval'; object-src 'none';",
                "sandbox": "sandbox allow-scripts; script-src 'self' 'unsafe-eval';"
            }},
            "web_accessible_resources": [
                {{
                    "resources": ["assets/*.png", "injected/widget.js"],
                    "matches": ["https://*.example.com/*"]
                }}
            ],
            "externally_connectable": {{
                "matches": ["https://portal.example.com/*"]
            }},
            "action": {{
                "default_title": "Nirvana Shield",
                "default_popup": "ui/popup.html"
            }}
        }}"#
    )
}

#[test]
fn mv3_manifest_parses_valid_manifest_and_derives_deterministic_id() {
    let json = full_valid_manifest_json("Nirvana Shield", "pub-key-material-alpha-001");
    let m1 = Mv3Manifest::from_json(&json).expect("valid MV3 manifest must parse");
    let m2 = Mv3Manifest::from_json(&json).expect("valid MV3 manifest must parse deterministically");

    assert_eq!(m1.manifest_version, 3);
    assert_eq!(m1.name, "Nirvana Shield");
    assert_eq!(m1.version.raw, "1.4.2");
    assert!(m1.csp.allows_wasm_unsafe_eval());
    assert_eq!(m1.dnr_rule_resources.len(), 2);
    assert_eq!(m1.content_scripts.len(), 2);

    let id1 = m1.derive_extension_id();
    let id2 = m2.derive_extension_id();
    assert_eq!(id1, id2);
    assert_eq!(id1.as_str().len(), ExtensionId::LEN);
    assert!(id1.as_str().bytes().all(|b| (b'a'..=b'p').contains(&b)));
    assert!(ExtensionId::parse(id1.as_str()).is_ok());
    assert!(matches!(
        ExtensionId::parse("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
        Err(Mv3Error::InvalidExtensionId(_))
    ));
    assert!(matches!(
        ExtensionId::parse("abc"),
        Err(Mv3Error::InvalidExtensionId(_))
    ));
}

#[test]
fn mv3_manifest_rejects_mv2_version_and_deprecated_keys() {
    // MV2 manifest_version
    let mv2 = r#"{"manifest_version": 2, "name": "Old", "version": "1.0"}"#;
    assert_eq!(
        Mv3Manifest::from_json(mv2),
        Err(Mv3Error::UnsupportedManifestVersion(2))
    );

    // Deprecated browser_action
    let bad_action =
        r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "browser_action": {}}"#;
    assert!(matches!(
        Mv3Manifest::from_json(bad_action),
        Err(Mv3Error::InvalidManifest(_))
    ));

    // MV2 background.scripts
    let bad_bg = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "background": {"scripts": ["bg.js"]}}"#;
    assert!(matches!(
        Mv3Manifest::from_json(bad_bg),
        Err(Mv3Error::InvalidManifest(_))
    ));

    // MV2 webRequestBlocking permission
    let bad_perm = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "permissions": ["webRequestBlocking"]}"#;
    assert!(matches!(
        Mv3Manifest::from_json(bad_perm),
        Err(Mv3Error::InvalidManifest(_))
    ));

    // Host pattern placed in permissions instead of host_permissions
    let host_in_perms = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "permissions": ["https://*.example.com/*"]}"#;
    assert!(matches!(
        Mv3Manifest::from_json(host_in_perms),
        Err(Mv3Error::InvalidManifest(_))
    ));

    // MV2 flat string web_accessible_resources
    let bad_war = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "web_accessible_resources": ["img.png"]}"#;
    assert!(matches!(
        Mv3Manifest::from_json(bad_war),
        Err(Mv3Error::InvalidManifest(_))
    ));

    // MV2 string CSP
    let bad_csp = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "content_security_policy": "script-src 'self'"}"#;
    assert!(matches!(
        Mv3Manifest::from_json(bad_csp),
        Err(Mv3Error::InvalidCsp(_))
    ));

    // Path traversal in service_worker
    let traversal = r#"{"manifest_version": 3, "name": "Bad", "version": "1.0", "background": {"service_worker": "../evil.js"}}"#;
    assert!(matches!(
        Mv3Manifest::from_json(traversal),
        Err(Mv3Error::InvalidManifest(_))
    ));
}

#[test]
fn mv3_csp_forbids_unsafe_eval_unsafe_inline_and_remote_scripts() {
    assert!(matches!(
        Mv3CspPolicy::parse(Some("script-src 'self' 'unsafe-eval'; object-src 'self'"), None),
        Err(Mv3Error::InvalidCsp(_))
    ));
    assert!(matches!(
        Mv3CspPolicy::parse(Some("script-src 'self' 'unsafe-inline'; object-src 'self'"), None),
        Err(Mv3Error::InvalidCsp(_))
    ));
    assert!(matches!(
        Mv3CspPolicy::parse(Some("script-src 'self' https://cdn.evil.com; object-src 'none'"), None),
        Err(Mv3Error::InvalidCsp(_))
    ));
    assert!(matches!(
        Mv3CspPolicy::parse(Some("script-src 'self'; object-src https://plugins.evil.com"), None),
        Err(Mv3Error::InvalidCsp(_))
    ));
    assert!(matches!(
        Mv3CspPolicy::parse(Some("default-src *"), None),
        Err(Mv3Error::InvalidCsp(_))
    ));
    // Sandbox CSP must include `sandbox` directive
    assert!(matches!(
        Mv3CspPolicy::parse(Some("script-src 'self'"), Some("script-src 'self' 'unsafe-eval'")),
        Err(Mv3Error::InvalidCsp(_))
    ));

    // Valid MV3 CSP with wasm-unsafe-eval + sandbox
    let valid = Mv3CspPolicy::parse(
        Some("script-src 'self' 'wasm-unsafe-eval'; object-src 'none'; connect-src https://api.example.com"),
        Some("sandbox allow-scripts; script-src 'self' 'unsafe-eval'"),
    )
    .expect("valid MV3 CSP");
    let ext_id = ExtensionId::from_seed("csp-test");
    assert!(valid.allows_wasm_unsafe_eval());
    assert!(valid.allows_extension_page_script(&ext_id, &ext_id.resolve_resource_url("app.js")));
    assert!(!valid.allows_extension_page_script(&ext_id, "https://cdn.example.com/app.js"));
    assert!(valid.allows_connect_url(&ext_id, "https://api.example.com/v1/data"));
    assert!(!valid.allows_connect_url(&ext_id, "https://evil.org/steal"));
}

#[test]
fn match_pattern_edge_cases_and_subsumption() {
    let sub_pat = MatchPattern::parse("*://*.example.com/*").unwrap();
    assert!(sub_pat.matches_str("https://example.com/"));
    assert!(sub_pat.matches_str("http://a.b.example.com/path?x=1"));
    assert!(!sub_pat.matches_str("https://evil-example.com/"));
    assert!(!sub_pat.matches_str("ftp://example.com/file"));

    let all_urls = MatchPattern::parse("<all_urls>").unwrap();
    assert!(all_urls.matches_str("https://anything.org/a/b"));
    assert!(all_urls.matches_str("ftp://files.example.com/pub"));
    assert!(all_urls.matches_str("file:///C:/Users/test.html"));
    assert!(!all_urls.matches_str("chrome://settings"));

    let exact_port = MatchPattern::parse("https://api.example.com:8443/v1/*").unwrap();
    assert!(exact_port.matches_str("https://api.example.com:8443/v1/users"));
    assert!(!exact_port.matches_str("https://api.example.com/v1/users"));
    assert!(!exact_port.matches_str("https://api.example.com:8443/v2/users"));

    let file_pat = MatchPattern::parse("file:///home/*/docs/*.html").unwrap();
    assert!(file_pat.matches_str("file:///home/alice/docs/index.html"));
    assert!(!file_pat.matches_str("file:///home/alice/docs/index.txt"));

    // Invalid patterns
    assert!(MatchPattern::parse("http://foo*.example.com/*").is_err());
    assert!(MatchPattern::parse("https://example.com").is_err());
    assert!(MatchPattern::parse("https:///no-host").is_err());
    assert!(MatchPattern::parse("javascript://*/*").is_err());

    // Subsumption
    let narrow = MatchPattern::parse("https://sub.example.com/api/*").unwrap();
    assert!(all_urls.subsumes(&sub_pat));
    assert!(sub_pat.subsumes(&narrow));
    assert!(!narrow.subsumes(&sub_pat));
}

#[test]
fn optional_permissions_grant_revoke_and_active_tab_lifecycle() {
    let mut reg = ExtensionRegistry::new();
    let manifest = Mv3Manifest::from_json(&full_valid_manifest_json("PermExt", "perm-key")).unwrap();
    let ext_id = reg.install(manifest).unwrap();

    // Not yet granted optional permissions
    assert!(!reg.get(&ext_id).unwrap().has_permission(&Permission::Cookies));
    let partner_url = ParsedExtensionUrl::parse("https://api.partner.io/v1").unwrap();
    assert!(!reg.get(&ext_id).unwrap().can_access_url(&partner_url, None));

    // Reject undeclared optional permission
    assert!(matches!(
        reg.grant_optional_permissions(&ext_id, &[Permission::Downloads], &[]),
        Err(Mv3Error::PermissionDenied(_))
    ));

    // Grant declared optional permission + optional host
    let partner_pat = MatchPattern::parse("https://api.partner.io/*").unwrap();
    let ev = reg
        .grant_optional_permissions(
            &ext_id,
            &[Permission::Cookies],
            std::slice::from_ref(&partner_pat),
        )
        .unwrap();
    assert_eq!(ev.added_permissions, vec![Permission::Cookies]);
    assert!(reg.get(&ext_id).unwrap().has_permission(&Permission::Cookies));
    assert!(reg.get(&ext_id).unwrap().can_access_url(&partner_url, None));

    // Cannot revoke required permission
    assert!(matches!(
        reg.revoke_optional_permissions(&ext_id, &[Permission::Storage], &[]),
        Err(Mv3Error::PermissionDenied(_))
    ));

    // Revoke optional permission + host
    let rev = reg
        .revoke_optional_permissions(&ext_id, &[Permission::Cookies], &[partner_pat])
        .unwrap();
    assert_eq!(rev.removed_permissions, vec![Permission::Cookies]);
    assert!(!reg.get(&ext_id).unwrap().has_permission(&Permission::Cookies));
    assert!(!reg.get(&ext_id).unwrap().can_access_url(&partner_url, None));

    // activeTab temporary grant scoped to tab & origin
    let other_url = ParsedExtensionUrl::parse("https://untrusted.org/page").unwrap();
    assert!(!reg.get(&ext_id).unwrap().can_access_url(&other_url, Some(42)));
    reg.grant_active_tab(&ext_id, 42, "https://untrusted.org").unwrap();
    assert!(reg.get(&ext_id).unwrap().can_access_url(&other_url, Some(42)));
    assert!(!reg.get(&ext_id).unwrap().can_access_url(&other_url, Some(99)));
    reg.revoke_active_tab_for_tab(42);
    assert!(!reg.get(&ext_id).unwrap().can_access_url(&other_url, Some(42)));
}

#[test]
fn dnr_priority_and_tie_breaking_across_static_dynamic_session() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("DnrPrio", "dnr-prio-key"), 100)
        .unwrap();

    // Static rule: priority 10 Block
    rt.dnr
        .register_static_ruleset(
            &ext_id,
            "ruleset_ads",
            true,
            vec![
                DnrRule::new(
                    1,
                    DnrAction::Block,
                    DnrCondition::with_url_filter("||tracker.example.com^"),
                )
                .with_priority(10),
            ],
        )
        .unwrap();

    let ctx = DnrRequestContext::new(
        1,
        10,
        1,
        "https://tracker.example.com/pixel.js",
        ResourceType::Script,
    );
    let res = rt.evaluate_network_request(&ctx).unwrap();
    assert_eq!(
        res.decision,
        DnrTerminalDecision::Block {
            extension_id: ext_id.clone(),
            rule_id: 1,
        }
    );

    // Dynamic rule with equal priority 10 Allow beats Block on tie-break!
    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![
                DnrRule::new(
                    2,
                    DnrAction::Allow,
                    DnrCondition::with_url_filter("||tracker.example.com/pixel.js"),
                )
                .with_priority(10),
            ],
        )
        .unwrap();

    let res2 = rt.evaluate_network_request(&ctx).unwrap();
    assert_eq!(res2.decision, DnrTerminalDecision::Allow);

    // Session rule with higher priority 20 Block beats dynamic priority 10 Allow!
    rt.dnr
        .update_session_rules(
            &ext_id,
            &[],
            vec![
                DnrRule::new(
                    3,
                    DnrAction::Block,
                    DnrCondition::with_url_filter("||tracker.example.com^"),
                )
                .with_priority(20),
            ],
        )
        .unwrap();

    let res3 = rt.evaluate_network_request(&ctx).unwrap();
    assert_eq!(
        res3.decision,
        DnrTerminalDecision::Block {
            extension_id: ext_id.clone(),
            rule_id: 3,
        }
    );
}

#[test]
fn dnr_allow_all_requests_frame_hierarchy_and_priority_override() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("AllowAllExt", "allow-all-key"), 100)
        .unwrap();

    let mut allow_all_cond = DnrCondition::with_url_filter("||trusted.example.com^");
    allow_all_cond.resource_types = vec![ResourceType::MainFrame];

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![
                // Priority 50 AllowAllRequests on main frame
                DnrRule::new(10, DnrAction::AllowAllRequests, allow_all_cond).with_priority(50),
                // Priority 20 Block on tracker subresources
                DnrRule::new(
                    11,
                    DnrAction::Block,
                    DnrCondition::with_url_filter("||ads.net^"),
                )
                .with_priority(20),
                // Priority 100 Block on malware (strictly higher than AllowAllRequests 50)
                DnrRule::new(
                    12,
                    DnrAction::Block,
                    DnrCondition::with_url_filter("||malware.bad^"),
                )
                .with_priority(100),
            ],
        )
        .unwrap();

    // 1. Navigate main frame (tab 1, frame 1) to trusted.example.com -> activates frame allowlist
    let nav = DnrRequestContext::new(
        1,
        1,
        1,
        "https://trusted.example.com/home",
        ResourceType::MainFrame,
    );
    let nav_res = rt.evaluate_network_request(&nav).unwrap();
    assert_eq!(nav_res.decision, DnrTerminalDecision::Allow);
    assert!(nav_res.allow_all_requests_applied);

    // 2. Nested iframe (frame 2, parent 1) loads ads.net script -> allowed by inherited AllowAllRequests!
    let sub_ad = DnrRequestContext::new(2, 1, 2, "https://ads.net/banner.js", ResourceType::Script)
        .with_frame_ancestors(1, vec![1]);
    let sub_ad_res = rt.evaluate_network_request(&sub_ad).unwrap();
    assert_eq!(sub_ad_res.decision, DnrTerminalDecision::Allow);
    assert!(sub_ad_res.allow_all_requests_applied);

    // 3. Same iframe tries to load malware.bad (priority 100 > 50) -> STILL BLOCKED!
    let sub_mal =
        DnrRequestContext::new(3, 1, 2, "https://malware.bad/x.js", ResourceType::Script)
            .with_frame_ancestors(1, vec![1]);
    let sub_mal_res = rt.evaluate_network_request(&sub_mal).unwrap();
    assert_eq!(
        sub_mal_res.decision,
        DnrTerminalDecision::Block {
            extension_id: ext_id.clone(),
            rule_id: 12,
        }
    );

    // 4. Another tab (tab 2) without AllowAllRequests -> ads.net IS BLOCKED!
    let other_tab =
        DnrRequestContext::new(4, 2, 1, "https://ads.net/banner.js", ResourceType::Script);
    let other_res = rt.evaluate_network_request(&other_tab).unwrap();
    assert_eq!(
        other_res.decision,
        DnrTerminalDecision::Block {
            extension_id: ext_id,
            rule_id: 11,
        }
    );

    // 5. Validation rejects AllowAllRequests without MainFrame/SubFrame restriction
    let invalid = DnrRule::new(
        99,
        DnrAction::AllowAllRequests,
        DnrCondition::with_url_filter("||example.com^"),
    );
    assert!(matches!(invalid.validate(), Err(Mv3Error::RuleValidation(_))));
}

#[test]
fn dnr_modify_headers_merging_set_append_remove_and_host_permission_gate() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("HeaderMod", "header-mod-key"), 100)
        .unwrap();

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![
                // Lower priority rule sets X-Custom=low and removes X-Trace
                DnrRule::new(
                    1,
                    DnrAction::ModifyHeaders {
                        request_headers: vec![
                            ModifyHeaderInfo::set("X-Custom", "low"),
                            ModifyHeaderInfo::remove("X-Trace"),
                        ],
                        response_headers: vec![ModifyHeaderInfo::append("Cache-Control", "no-store")],
                    },
                    DnrCondition::with_url_filter("||api.example.com^"),
                )
                .with_priority(10),
                // Higher priority rule sets X-Custom=high and appends X-Tag=v2
                DnrRule::new(
                    2,
                    DnrAction::ModifyHeaders {
                        request_headers: vec![
                            ModifyHeaderInfo::set("X-Custom", "high"),
                            ModifyHeaderInfo::append("X-Tag", "v2"),
                        ],
                        response_headers: vec![ModifyHeaderInfo::remove("X-Powered-By")],
                    },
                    DnrCondition::with_url_filter("||api.example.com^"),
                )
                .with_priority(20),
                // Rule targeting host WITHOUT host_permissions (should NOT apply)
                DnrRule::new(
                    3,
                    DnrAction::ModifyHeaders {
                        request_headers: vec![ModifyHeaderInfo::set("X-Injected", "nope")],
                        response_headers: vec![],
                    },
                    DnrCondition::with_url_filter("||no-permission.org^"),
                )
                .with_priority(50),
            ],
        )
        .unwrap();

    let ctx = DnrRequestContext::new(
        1,
        1,
        1,
        "https://api.example.com/v1",
        ResourceType::XmlHttpRequest,
    )
    .with_request_headers(vec![
        ("X-Trace".to_string(), "12345".to_string()),
        ("X-Tag".to_string(), "v1".to_string()),
    ])
    .with_response_headers(vec![
        ("X-Powered-By".to_string(), "OldServer".to_string()),
        ("Cache-Control".to_string(), "private".to_string()),
    ]);

    let res = rt.evaluate_network_request(&ctx).unwrap();
    assert_eq!(res.decision, DnrTerminalDecision::Allow);
    assert!(!res
        .modified_request_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("X-Trace")));
    assert!(res
        .modified_request_headers
        .iter()
        .any(|(k, v)| k == "X-Custom" && v == "high"));
    assert!(!res
        .modified_request_headers
        .iter()
        .any(|(k, v)| k == "X-Custom" && v == "low"));
    assert!(res
        .modified_request_headers
        .iter()
        .any(|(k, v)| k == "X-Tag" && v == "v2"));
    assert!(!res
        .modified_response_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("X-Powered-By")));
    assert!(res
        .modified_response_headers
        .iter()
        .any(|(k, v)| k == "Cache-Control" && v == "no-store"));

    // Host without permission must NOT have headers modified
    let no_perm_ctx = DnrRequestContext::new(
        2,
        1,
        1,
        "https://no-permission.org/data",
        ResourceType::XmlHttpRequest,
    );
    let no_perm_res = rt.evaluate_network_request(&no_perm_ctx).unwrap();
    assert!(no_perm_res.modified_request_headers.is_empty());

    // CRLF header injection is rejected at validation time
    let crlf_rule = DnrRule::new(
        99,
        DnrAction::ModifyHeaders {
            request_headers: vec![ModifyHeaderInfo::set("X-Evil", "val\r\nInjected: 1")],
            response_headers: vec![],
        },
        DnrCondition::with_url_filter("||api.example.com^"),
    );
    assert!(matches!(
        crlf_rule.validate(),
        Err(Mv3Error::RuleValidation(_))
    ));
}

#[test]
fn dnr_redirect_url_transform_query_transform_and_extension_path() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("RedirExt", "redir-key"), 100)
        .unwrap();

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![
                // Strip tracking query params & add clean=1 via UrlTransform
                DnrRule::new(
                    1,
                    DnrAction::Redirect(RedirectSpec::Transform(Box::new(UrlTransform {
                        host: Some("clean.example.com".to_string()),
                        query_transform: Some(QueryTransform {
                            remove_params: vec!["utm_source".to_string(), "fbclid".to_string()],
                            add_or_replace_params: vec![QueryKeyValue {
                                key: "clean".to_string(),
                                value: "1".to_string(),
                                replace_only: false,
                            }],
                        }),
                        ..UrlTransform::default()
                    }))),
                    DnrCondition::with_url_filter("||shop.example.com/item"),
                ),
                // Redirect script to local extension resource (no host permission needed!)
                DnrRule::new(
                    2,
                    DnrAction::Redirect(RedirectSpec::ExtensionPath("/stubs/noop.js".to_string())),
                    DnrCondition::with_url_filter("||analytics.thirdparty.org/ga.js"),
                ),
            ],
        )
        .unwrap();

    let ctx1 = DnrRequestContext::new(
        1,
        1,
        1,
        "https://shop.example.com/item?id=42&utm_source=ad&fbclid=xyz",
        ResourceType::MainFrame,
    );
    let res1 = rt.evaluate_network_request(&ctx1).unwrap();
    assert_eq!(
        res1.decision,
        DnrTerminalDecision::Redirect {
            extension_id: ext_id.clone(),
            rule_id: 1,
            target_url: "https://clean.example.com/item?id=42&clean=1".to_string(),
        }
    );

    let ctx2 = DnrRequestContext::new(
        2,
        1,
        1,
        "https://analytics.thirdparty.org/ga.js",
        ResourceType::Script,
    );
    let res2 = rt.evaluate_network_request(&ctx2).unwrap();
    assert_eq!(
        res2.decision,
        DnrTerminalDecision::Redirect {
            extension_id: ext_id.clone(),
            rule_id: 2,
            target_url: ext_id.resolve_resource_url("/stubs/noop.js"),
        }
    );
}

#[test]
fn dnr_regex_filter_and_regex_substitution_capture_groups() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("RegexExt", "regex-key"), 100)
        .unwrap();

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![DnrRule::new(
                1,
                DnrAction::Redirect(RedirectSpec::RegexSubstitution(
                    r"https://v2.example.com/\1/doc/\2".to_string(),
                )),
                DnrCondition::with_regex_filter(r"^https://old\.example\.com/([a-z]+)/([0-9]+)$"),
            )],
        )
        .unwrap();

    let ctx = DnrRequestContext::new(
        1,
        1,
        1,
        "https://old.example.com/blog/2026",
        ResourceType::MainFrame,
    );
    let res = rt.evaluate_network_request(&ctx).unwrap();
    assert_eq!(
        res.decision,
        DnrTerminalDecision::Redirect {
            extension_id: ext_id,
            rule_id: 1,
            target_url: "https://v2.example.com/blog/doc/2026".to_string(),
        }
    );

    // ReDoS safety check: pathological (a+)+b must complete in linear time without backtracking!
    let redos = DnrRegex::compile("(a+)+b", true).unwrap();
    let evil_input = "a".repeat(200);
    let start = Instant::now();
    assert!(!redos.is_match(&evil_input));
    assert!(
        start.elapsed().as_millis() < 200,
        "Thompson NFA regex must resist catastrophic backtracking"
    );
}

#[test]
fn dnr_upgrade_scheme_and_first_party_third_party_domain_type() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("UpgradeExt", "upgrade-key"), 100)
        .unwrap();

    let mut third_party_cond = DnrCondition::with_url_filter("||cdn.tracker.co.uk^");
    third_party_cond.domain_type = Some(DomainType::ThirdParty);

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![
                DnrRule::new(
                    1,
                    DnrAction::UpgradeScheme,
                    DnrCondition::with_url_filter("||legacy.example.org^"),
                ),
                DnrRule::new(2, DnrAction::Block, third_party_cond),
            ],
        )
        .unwrap();

    let http_ctx = DnrRequestContext::new(
        1,
        1,
        1,
        "http://legacy.example.org:80/page?a=1",
        ResourceType::MainFrame,
    );
    let up_res = rt.evaluate_network_request(&http_ctx).unwrap();
    assert_eq!(
        up_res.decision,
        DnrTerminalDecision::UpgradeScheme {
            extension_id: ext_id.clone(),
            rule_id: 1,
            target_url: "https://legacy.example.org/page?a=1".to_string(),
        }
    );

    // First-party request to tracker.co.uk (same eTLD+1) -> allowed
    let fp = DnrRequestContext::new(
        2,
        1,
        1,
        "https://cdn.tracker.co.uk/a.js",
        ResourceType::Script,
    )
    .with_initiator("https://www.tracker.co.uk/index.html");
    assert_eq!(
        rt.evaluate_network_request(&fp).unwrap().decision,
        DnrTerminalDecision::Allow
    );

    // Third-party request from news.co.uk -> blocked!
    let tp = DnrRequestContext::new(
        3,
        1,
        1,
        "https://cdn.tracker.co.uk/a.js",
        ResourceType::Script,
    )
    .with_initiator("https://www.news.co.uk/article");
    assert_eq!(
        rt.evaluate_network_request(&tp).unwrap().decision,
        DnrTerminalDecision::Block {
            extension_id: ext_id,
            rule_id: 2,
        }
    );
}

#[test]
fn dnr_chrome_quota_enforcement_and_static_ruleset_toggling() {
    let quotas = DnrQuotaConfig {
        max_dynamic_rules: 3,
        max_session_rules: 2,
        max_regex_rules: 1,
        max_enabled_static_rulesets: 1,
        ..DnrQuotaConfig::default()
    };

    let mut dnr = DnrRuleEngine::new(quotas);
    let ext_id = ExtensionId::from_seed("quota-dnr");

    // Adding 4 dynamic rules exceeds max_dynamic_rules=3 (atomic failure)
    let four_rules: Vec<DnrRule> = (1..=4)
        .map(|i| {
            DnrRule::new(
                i,
                DnrAction::Block,
                DnrCondition::with_url_filter(format!("||d{i}.example.com^")),
            )
        })
        .collect();
    assert!(matches!(
        dnr.update_dynamic_rules(&ext_id, &[], four_rules),
        Err(Mv3Error::QuotaExceeded { .. })
    ));
    assert_eq!(dnr.active_rule_count(&ext_id), 0);

    // Regex quota enforcement (max_regex_rules = 1)
    dnr.update_dynamic_rules(
        &ext_id,
        &[],
        vec![DnrRule::new(
            1,
            DnrAction::Block,
            DnrCondition::with_regex_filter("foo[0-9]+"),
        )],
    )
    .unwrap();
    assert!(matches!(
        dnr.update_session_rules(
            &ext_id,
            &[],
            vec![DnrRule::new(
                10,
                DnrAction::Block,
                DnrCondition::with_regex_filter("bar[0-9]+"),
            )],
        ),
        Err(Mv3Error::QuotaExceeded { .. })
    ));

    // Static ruleset enabled quota (max_enabled_static_rulesets = 1)
    dnr.register_static_ruleset(
        &ext_id,
        "rs1",
        true,
        vec![DnrRule::new(
            1,
            DnrAction::Block,
            DnrCondition::with_url_filter("||a.com^"),
        )],
    )
    .unwrap();
    dnr.register_static_ruleset(
        &ext_id,
        "rs2",
        false,
        vec![DnrRule::new(
            2,
            DnrAction::Block,
            DnrCondition::with_url_filter("||b.com^"),
        )],
    )
    .unwrap();
    // Enabling rs2 without disabling rs1 fails quota
    assert!(matches!(
        dnr.update_enabled_static_rulesets(&ext_id, &["rs2"], &[]),
        Err(Mv3Error::QuotaExceeded { .. })
    ));
    // Atomically swapping rs1 -> rs2 succeeds
    dnr.update_enabled_static_rulesets(&ext_id, &["rs2"], &["rs1"])
        .unwrap();
}

#[test]
fn dnr_matched_rules_feedback_requires_permission() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_with = rt
        .install_from_json(&full_valid_manifest_json("WithFeedback", "fb-yes"), 100)
        .unwrap();
    let no_fb_json = r#"{
        "manifest_version": 3,
        "name": "NoFeedback",
        "version": "1.0",
        "key": "fb-no",
        "permissions": ["declarativeNetRequest"]
    }"#;
    let ext_without = rt.install_from_json(no_fb_json, 100).unwrap();

    rt.dnr
        .update_dynamic_rules(
            &ext_with,
            &[],
            vec![DnrRule::new(
                7,
                DnrAction::Block,
                DnrCondition::with_url_filter("||ads.example.com^"),
            )],
        )
        .unwrap();

    let mut ctx = DnrRequestContext::new(
        55,
        9,
        1,
        "https://ads.example.com/ad.js",
        ResourceType::Script,
    );
    ctx.timestamp_ms = 5000;
    let _ = rt.evaluate_network_request(&ctx).unwrap();

    let fb = rt
        .dnr
        .get_matched_rules(&ext_with, &rt.registry, Some(9), Some(4000))
        .unwrap();
    assert_eq!(fb.len(), 1);
    assert_eq!(fb[0].rule_id, 7);

    // Extension without declarativeNetRequestFeedback is denied
    assert!(matches!(
        rt.dnr.get_matched_rules(&ext_without, &rt.registry, None, None),
        Err(Mv3Error::PermissionDenied(_))
    ));
}

#[test]
fn dnr_abp_url_filter_anchors_and_separators() {
    assert!(match_dnr_url_filter("||example.com^", "https://example.com/path", false));
    assert!(match_dnr_url_filter("||example.com^", "https://sub.example.com:8080/x", false));
    assert!(match_dnr_url_filter("||example.com^", "https://example.com", false));
    assert!(!match_dnr_url_filter("||example.com^", "https://example.com.evil.org/", false));
    assert!(!match_dnr_url_filter("||example.com^", "https://notexample.com/", false));
    assert!(match_dnr_url_filter("|https://exact.io/a|", "https://exact.io/a", false));
    assert!(!match_dnr_url_filter("|https://exact.io/a|", "https://exact.io/a/b", false));
    assert!(match_dnr_url_filter("TOKEN", "https://x.io/token", false));
    assert!(!match_dnr_url_filter("TOKEN", "https://x.io/token", true));
}

#[test]
fn content_script_scheduler_respects_exclude_matches_globs_and_run_at() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("CsExt", "cs-key"), 100)
        .unwrap();

    // Matches both content_scripts (document_start + document_end)
    let app_frame = FrameNavigationContext::main_frame(1, 1, "https://www.example.com/app/home");
    let plan = rt.on_frame_navigation(&app_frame, 200);
    assert_eq!(plan.document_start.len(), 1);
    assert_eq!(plan.document_start[0].extension_id, ext_id);
    assert_eq!(plan.document_start[0].js_files, vec!["scripts/early.js"]);
    assert_eq!(plan.document_start[0].css_files, vec!["styles/inject.css"]);
    assert_eq!(plan.document_end.len(), 1);
    assert_eq!(plan.document_end[0].js_files, vec!["scripts/frames.js"]);

    // Excluded by exclude_globs (*example.com/app/secret*) -> first script skipped, second still runs
    let secret_frame =
        FrameNavigationContext::main_frame(1, 1, "https://www.example.com/app/secret-panel");
    let secret_plan = rt.on_frame_navigation(&secret_frame, 210);
    assert!(secret_plan.document_start.is_empty());
    assert_eq!(secret_plan.document_end.len(), 1);

    // Excluded by exclude_matches (*://admin.example.com/*) -> first script skipped
    let admin_frame =
        FrameNavigationContext::main_frame(1, 1, "https://admin.example.com/app/dashboard");
    let admin_plan = rt.on_frame_navigation(&admin_frame, 220);
    assert!(admin_plan.document_start.is_empty());
    assert_eq!(admin_plan.document_end.len(), 1);
}

#[test]
fn content_script_scheduler_iframes_all_frames_and_about_blank_fallback() {
    let mut rt = Mv3ExtensionRuntime::new();
    let _ext_id = rt
        .install_from_json(&full_valid_manifest_json("IframeExt", "iframe-key"), 100)
        .unwrap();

    // Subframe on example.com: script 1 has all_frames=false (skipped), script 2 has all_frames=true (runs)
    let sub = FrameNavigationContext::sub_frame(
        1,
        2,
        1,
        "https://www.example.com/app/embed",
        Some("https://www.example.com/".to_string()),
    );
    let sub_plan = rt.on_frame_navigation(&sub, 300);
    assert!(sub_plan.document_start.is_empty());
    assert_eq!(sub_plan.document_end.len(), 1);

    // about:blank iframe inheriting example.com precursor origin -> matches script 2 (match_about_blank=true)
    let blank_sub = FrameNavigationContext::sub_frame(
        1,
        3,
        1,
        "about:blank",
        Some("https://www.example.com/app/embed".to_string()),
    );
    let blank_plan = rt.on_frame_navigation(&blank_sub, 310);
    assert_eq!(blank_plan.document_end.len(), 1);

    // data:text/html iframe inheriting example.com precursor -> matches script 2 (match_origin_as_fallback=true)
    let data_sub = FrameNavigationContext::sub_frame(
        1,
        4,
        1,
        "data:text/html,<h1>hi</h1>",
        Some("https://www.example.com/page".to_string()),
    );
    let data_plan = rt.on_frame_navigation(&data_sub, 320);
    assert_eq!(data_plan.document_end.len(), 1);

    // Privileged chrome:// URL must NEVER receive content scripts
    let chrome_frame = FrameNavigationContext::main_frame(1, 1, "chrome://extensions/");
    let chrome_plan = rt.on_frame_navigation(&chrome_frame, 330);
    assert_eq!(chrome_plan.total_injections(), 0);
}

#[test]
fn content_script_dynamic_registration_and_imperative_execute_script() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("DynCsExt", "dyn-cs-key"), 100)
        .unwrap();

    let mut dyn_spec = ContentScriptSpec::new(
        vec![MatchPattern::parse("https://*.example.com/*").unwrap()],
        vec!["dyn/injected.js".to_string()],
    );
    dyn_spec.run_at = RunAt::DocumentIdle;
    dyn_spec.world = ExecutionWorld::Main;

    rt.content_scripts
        .register_dynamic_scripts(
            &ext_id,
            vec![DynamicContentScript {
                id: "dyn-1".to_string(),
                spec: dyn_spec,
                persist_across_sessions: true,
            }],
            &rt.registry,
        )
        .unwrap();

    let frame = FrameNavigationContext::main_frame(5, 1, "https://blog.example.com/post");
    let plan = rt.on_frame_navigation(&frame, 400);
    assert_eq!(plan.document_idle.len(), 1);
    assert_eq!(plan.document_idle[0].dynamic_script_id.as_deref(), Some("dyn-1"));
    assert_eq!(plan.document_idle[0].world, ExecutionWorld::Main);

    // Imperative executeScript on unpermitted origin fails without activeTab
    let unperm = FrameNavigationContext::main_frame(5, 1, "https://other-site.org/");
    assert!(matches!(
        rt.content_scripts.authorize_imperative_injection(
            &ext_id,
            &unperm,
            &["inject.js".to_string()],
            ExecutionWorld::Isolated,
            &rt.registry,
        ),
        Err(Mv3Error::PermissionDenied(_))
    ));

    // Granting activeTab on tab 5 authorizes imperative executeScript
    rt.registry
        .grant_active_tab(&ext_id, 5, "https://other-site.org")
        .unwrap();
    let entry = rt
        .content_scripts
        .authorize_imperative_injection(
            &ext_id,
            &unperm,
            &["inject.js".to_string()],
            ExecutionWorld::Isolated,
            &rt.registry,
        )
        .unwrap();
    assert_eq!(entry.js_files, vec!["inject.js"]);

    assert_eq!(
        rt.content_scripts
            .unregister_dynamic_scripts(&ext_id, Some(&["dyn-1"])),
        1
    );
}

#[test]
fn isolated_world_security_enforces_main_vs_isolated_and_cross_extension_boundaries() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_a = rt
        .install_from_json(&full_valid_manifest_json("ExtA", "key-a"), 100)
        .unwrap();
    let ext_b = rt
        .install_from_json(&full_valid_manifest_json("ExtB", "key-b"), 100)
        .unwrap();

    let main_world = ExecutionContextKind::PageMainWorld {
        tab_id: 1,
        frame_id: 1,
        url: "https://app.example.com/".to_string(),
    };
    let isolated_a = ExecutionContextKind::ContentScriptIsolatedWorld {
        extension_id: ext_a.clone(),
        tab_id: 1,
        frame_id: 1,
        url: "https://app.example.com/".to_string(),
    };
    let sw_a = ExecutionContextKind::ServiceWorker {
        extension_id: ext_a.clone(),
    };

    // Main world: DOM allowed, chrome.* denied, isolated JS globals denied
    assert!(rt
        .check_isolated_world_access(&main_world, &IsolatedWorldAccessKind::DomAccess)
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &main_world,
            &IsolatedWorldAccessKind::CallExtensionApi(ExtensionApiTarget::RuntimeMessaging),
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &main_world,
            &IsolatedWorldAccessKind::ReadCrossWorldJsGlobal {
                target_world: ExecutionWorld::Isolated,
            },
        )
        .is_allowed());

    // Isolated content script: DOM + RuntimeMessaging + StoragePersistent allowed,
    // Main world JS expandos denied, PrivilegedApi(DeclarativeNetRequest) denied,
    // Cross-extension access to ext_b denied!
    assert!(rt
        .check_isolated_world_access(&isolated_a, &IsolatedWorldAccessKind::DomAccess)
        .is_allowed());
    assert!(rt
        .check_isolated_world_access(
            &isolated_a,
            &IsolatedWorldAccessKind::CallExtensionApi(ExtensionApiTarget::RuntimeMessaging),
        )
        .is_allowed());
    assert!(rt
        .check_isolated_world_access(
            &isolated_a,
            &IsolatedWorldAccessKind::CallExtensionApi(ExtensionApiTarget::StoragePersistent),
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &isolated_a,
            &IsolatedWorldAccessKind::ReadCrossWorldJsGlobal {
                target_world: ExecutionWorld::Main,
            },
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &isolated_a,
            &IsolatedWorldAccessKind::CallExtensionApi(ExtensionApiTarget::PrivilegedApi(
                Permission::DeclarativeNetRequest,
            )),
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &isolated_a,
            &IsolatedWorldAccessKind::CrossExtensionAccess {
                target_extension: ext_b,
            },
        )
        .is_allowed());

    // ServiceWorker: allowed PrivilegedApi(DeclarativeNetRequest), denied DOM access
    assert!(rt
        .check_isolated_world_access(
            &sw_a,
            &IsolatedWorldAccessKind::CallExtensionApi(ExtensionApiTarget::PrivilegedApi(
                Permission::DeclarativeNetRequest,
            )),
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(&sw_a, &IsolatedWorldAccessKind::DomAccess)
        .is_allowed());

    // Web-accessible resource check from page main world
    assert!(rt
        .check_isolated_world_access(
            &main_world,
            &IsolatedWorldAccessKind::FetchExtensionResource {
                target_extension: ext_a.clone(),
                resource_path: "assets/logo.png".to_string(),
            },
        )
        .is_allowed());
    assert!(!rt
        .check_isolated_world_access(
            &main_world,
            &IsolatedWorldAccessKind::FetchExtensionResource {
                target_extension: ext_a,
                resource_path: "bg/sw.js".to_string(),
            },
        )
        .is_allowed());

    // Audit log recorded all violations
    assert!(rt.isolated_world.audit_log().len() >= 7);
}

#[test]
fn message_bus_one_shot_send_message_and_async_response() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("MsgExt", "msg-key"), 100)
        .unwrap();

    // Put service worker to sleep after idle
    let stopped = rt.registry.tick_service_worker_idle(40_000);
    assert_eq!(stopped, vec![ext_id.clone()]);
    assert_eq!(
        rt.registry.get(&ext_id).unwrap().service_worker.as_ref().unwrap().state,
        ServiceWorkerState::Stopped
    );

    let cs_ep = MessageEndpoint::ContentScript {
        extension_id: ext_id.clone(),
        tab_id: 7,
        frame_id: 1,
        url: "https://www.example.com/app".to_string(),
    };
    let sw_ep = MessageEndpoint::ServiceWorker {
        extension_id: ext_id.clone(),
    };

    let msg_id = rt
        .message_bus
        .send_message(
            cs_ep,
            sw_ep.clone(),
            Mv3Value::object([("cmd", Mv3Value::string("get_status"))]),
            41_000,
            &mut rt.registry,
        )
        .unwrap();

    // Service worker was woken by the incoming message!
    assert_eq!(
        rt.registry.get(&ext_id).unwrap().service_worker.as_ref().unwrap().state,
        ServiceWorkerState::Running
    );

    let inbox = rt.message_bus.drain_one_shot_messages(&sw_ep);
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].sender.tab_id, Some(7));
    assert_eq!(
        rt.message_bus.get_one_shot_response(msg_id),
        Some(&OneShotResponse::Pending)
    );

    // Service worker responds asynchronously
    rt.message_bus
        .respond_to_message(msg_id, Mv3Value::object([("ok", Mv3Value::Bool(true))]))
        .unwrap();
    assert_eq!(
        rt.message_bus.get_one_shot_response(msg_id),
        Some(&OneShotResponse::Resolved(Mv3Value::object([(
            "ok",
            Mv3Value::Bool(true),
        )])))
    );

    // Non-finite float rejected in structured-clone validation
    assert!(matches!(
        rt.message_bus.send_message(
            sw_ep.clone(),
            sw_ep,
            Mv3Value::Number(f64::NAN),
            42_000,
            &mut rt.registry,
        ),
        Err(Mv3Error::MessageError(_))
    ));
}

#[test]
fn message_bus_externally_connectable_enforcement() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("ExtConn", "ext-conn-key"), 100)
        .unwrap();
    let sw_ep = MessageEndpoint::ServiceWorker {
        extension_id: ext_id,
    };

    let allowed_page = MessageEndpoint::WebPage {
        tab_id: 1,
        frame_id: 1,
        url: "https://portal.example.com/dashboard".to_string(),
    };
    let denied_page = MessageEndpoint::WebPage {
        tab_id: 2,
        frame_id: 1,
        url: "https://evil.example.org/phish".to_string(),
    };

    assert!(rt
        .message_bus
        .send_message(
            allowed_page,
            sw_ep.clone(),
            Mv3Value::string("hello"),
            200,
            &mut rt.registry,
        )
        .is_ok());

    assert!(matches!(
        rt.message_bus.send_message(
            denied_page,
            sw_ep,
            Mv3Value::string("steal"),
            210,
            &mut rt.registry,
        ),
        Err(Mv3Error::PermissionDenied(_))
    ));
}

#[test]
fn message_bus_long_lived_port_messaging_and_on_disconnect_propagation() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("PortExt", "port-key"), 100)
        .unwrap();

    let cs_ep = MessageEndpoint::ContentScript {
        extension_id: ext_id.clone(),
        tab_id: 10,
        frame_id: 3,
        url: "https://www.example.com/app".to_string(),
    };
    let sw_ep = MessageEndpoint::ServiceWorker {
        extension_id: ext_id.clone(),
    };

    let port_id = rt
        .message_bus
        .connect(cs_ep.clone(), sw_ep.clone(), "stream-channel", 500, &mut rt.registry)
        .unwrap();

    // Service worker holds a keepalive while port is open
    assert_eq!(
        rt.registry
            .get(&ext_id)
            .unwrap()
            .service_worker
            .as_ref()
            .unwrap()
            .active_keepalives,
        1
    );

    // Bidirectional messaging
    rt.message_bus
        .post_message(port_id, &cs_ep, Mv3Value::string("ping"))
        .unwrap();
    rt.message_bus
        .post_message(port_id, &sw_ep, Mv3Value::string("pong"))
        .unwrap();

    let sw_events = rt.message_bus.drain_port_events(&sw_ep);
    assert_eq!(sw_events.len(), 2);
    assert!(matches!(sw_events[0], PortEvent::Connected { .. }));
    assert!(matches!(sw_events[1], PortEvent::Message { .. }));

    let cs_events = rt.message_bus.drain_port_events(&cs_ep);
    assert_eq!(cs_events.len(), 1);
    assert!(matches!(cs_events[0], PortEvent::Message { .. }));

    // Frame navigates away -> automatically disconnects port and fires onDisconnect on ServiceWorker!
    let nav = FrameNavigationContext::sub_frame(10, 3, 1, "https://other.example.com/", None);
    let _ = rt.on_frame_navigation(&nav, 1000);

    let sw_disc = rt.message_bus.drain_port_events(&sw_ep);
    assert_eq!(
        sw_disc,
        vec![PortEvent::Disconnected {
            port_id,
            reason: PortDisconnectReason::FrameNavigated {
                tab_id: 10,
                frame_id: 3,
            },
        }]
    );
    // Keepalive was released
    assert_eq!(
        rt.registry
            .get(&ext_id)
            .unwrap()
            .service_worker
            .as_ref()
            .unwrap()
            .active_keepalives,
        0
    );
    // Posting on disconnected port fails
    assert!(matches!(
        rt.message_bus.post_message(port_id, &sw_ep, Mv3Value::Null),
        Err(Mv3Error::PortDisconnected(_))
    ));
}

#[test]
fn chrome_storage_local_sync_session_quotas_and_on_changed_deltas() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("StoreExt", "store-key"), 100)
        .unwrap();

    // Set initial values in sync
    let mut init = BTreeMap::new();
    init.insert("theme".to_string(), Mv3Value::string("dark"));
    init.insert("count".to_string(), Mv3Value::Integer(1));
    let ev1 = rt
        .storage
        .set(&ext_id, StorageAreaKind::Sync, init, false, 1000, &mut rt.registry)
        .unwrap()
        .expect("should emit onChanged");
    assert_eq!(ev1.changes.len(), 2);
    assert_eq!(ev1.changes["theme"].old_value, None);
    assert_eq!(ev1.changes["theme"].new_value, Some(Mv3Value::string("dark")));

    // No-op write emits NO onChanged delta
    let mut noop = BTreeMap::new();
    noop.insert("theme".to_string(), Mv3Value::string("dark"));
    let ev_noop = rt
        .storage
        .set(&ext_id, StorageAreaKind::Sync, noop, false, 1100, &mut rt.registry)
        .unwrap();
    assert!(ev_noop.is_none());

    // Exact byte accounting: "theme"(5) + "\"dark\""(6) = 11 bytes
    assert_eq!(
        rt.storage
            .get_bytes_in_use(&ext_id, StorageAreaKind::Sync, Some(&["theme"])),
        11
    );

    // Sync per-item quota (8192 bytes) enforced atomically
    let mut too_big = BTreeMap::new();
    too_big.insert("huge".to_string(), Mv3Value::string("x".repeat(9000)));
    assert!(matches!(
        rt.storage
            .set(&ext_id, StorageAreaKind::Sync, too_big, false, 1200, &mut rt.registry),
        Err(Mv3Error::QuotaExceeded { .. })
    ));

    // Sync write rate limit (120 writes/min)
    for i in 0..118 {
        let mut kv = BTreeMap::new();
        kv.insert("count".to_string(), Mv3Value::Integer(i + 10));
        rt.storage
            .set(
                &ext_id,
                StorageAreaKind::Sync,
                kv,
                false,
                2000 + (i as u64),
                &mut rt.registry,
            )
            .unwrap();
    }
    let mut over_rate = BTreeMap::new();
    over_rate.insert("count".to_string(), Mv3Value::Integer(999));
    assert!(matches!(
        rt.storage
            .set(&ext_id, StorageAreaKind::Sync, over_rate, false, 2500, &mut rt.registry),
        Err(Mv3Error::QuotaExceeded { .. })
    ));

    // Managed storage is read-only for extensions
    let mut ro = BTreeMap::new();
    ro.insert("policy".to_string(), Mv3Value::Bool(true));
    assert!(matches!(
        rt.storage
            .set(&ext_id, StorageAreaKind::Managed, ro, false, 3000, &mut rt.registry),
        Err(Mv3Error::StorageError(_))
    ));
}

#[test]
fn chrome_storage_session_access_level_and_binary_snapshot_persistence() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("SnapExt", "snap-key"), 100)
        .unwrap();

    // Session defaults to TrustedContexts -> content script denied
    assert!(matches!(
        rt.storage
            .get(&ext_id, StorageAreaKind::Session, None, true, &rt.registry),
        Err(Mv3Error::PermissionDenied(_))
    ));

    // Switch session to TrustedAndUntrustedContexts -> content script allowed
    rt.storage
        .set_session_access_level(
            &ext_id,
            StorageAccessLevel::TrustedAndUntrustedContexts,
            &rt.registry,
        )
        .unwrap();

    let mut sess_kv = BTreeMap::new();
    sess_kv.insert("ephemeral_token".to_string(), Mv3Value::string("tmp-123"));
    rt.storage
        .set(&ext_id, StorageAreaKind::Session, sess_kv, true, 1000, &mut rt.registry)
        .unwrap();

    let mut local_kv = BTreeMap::new();
    local_kv.insert("user_pref".to_string(), Mv3Value::string("compact"));
    rt.storage
        .set(&ext_id, StorageAreaKind::Local, local_kv, false, 1000, &mut rt.registry)
        .unwrap();

    // Snapshot persists Local/Sync but NOT ephemeral Session
    let mut snapshot = rt.storage.encode_persistent_snapshot();
    let mut restored_mgr = nirvana_ipc::extensions_mv3::ExtensionStorageManager::new();
    let count = restored_mgr
        .decode_persistent_snapshot(&snapshot, &rt.registry)
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        restored_mgr
            .get(&ext_id, StorageAreaKind::Local, Some(&["user_pref"]), false, &rt.registry)
            .unwrap()
            .get("user_pref"),
        Some(&Mv3Value::string("compact"))
    );
    assert!(restored_mgr
        .get(&ext_id, StorageAreaKind::Session, None, false, &rt.registry)
        .unwrap()
        .is_empty());

    // Tampered snapshot fails CRC-32 verification
    let last = snapshot.len() - 1;
    snapshot[last] ^= 0xFF;
    assert!(matches!(
        restored_mgr.decode_persistent_snapshot(&snapshot, &rt.registry),
        Err(Mv3Error::SerializationError(_))
    ));
}

#[test]
fn service_worker_ephemeral_idle_timeout_and_port_keepalive() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("SwLife", "sw-life-key"), 1000)
        .unwrap();

    let cs_ep = MessageEndpoint::ContentScript {
        extension_id: ext_id.clone(),
        tab_id: 1,
        frame_id: 1,
        url: "https://www.example.com/".to_string(),
    };
    let sw_ep = MessageEndpoint::ServiceWorker {
        extension_id: ext_id.clone(),
    };
    let port_id = rt
        .message_bus
        .connect(cs_ep.clone(), sw_ep, "keepalive", 2000, &mut rt.registry)
        .unwrap();

    // Even after 60s, open port keeps service worker alive!
    assert!(rt.registry.tick_service_worker_idle(62_000).is_empty());
    assert_eq!(
        rt.registry.get(&ext_id).unwrap().service_worker.as_ref().unwrap().state,
        ServiceWorkerState::Running
    );

    // Close port -> 30s later service worker transitions to Stopped
    rt.message_bus
        .disconnect_port(
            port_id,
            Some(&cs_ep),
            PortDisconnectReason::ExplicitDisconnect,
            63_000,
            &mut rt.registry,
        )
        .unwrap();
    assert!(rt.registry.tick_service_worker_idle(90_000).is_empty());
    assert_eq!(rt.registry.tick_service_worker_idle(93_000), vec![ext_id.clone()]);
    assert_eq!(
        rt.registry.get(&ext_id).unwrap().service_worker.as_ref().unwrap().state,
        ServiceWorkerState::Stopped
    );
}

#[test]
fn unified_runtime_end_to_end_lifecycle_and_telemetry() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("FullLife", "full-life-key"), 100)
        .unwrap();

    rt.dnr
        .update_dynamic_rules(
            &ext_id,
            &[],
            vec![DnrRule::new(
                1,
                DnrAction::Block,
                DnrCondition::with_url_filter("||blocked.test^"),
            )],
        )
        .unwrap();

    let t1 = rt.telemetry();
    assert_eq!(t1.installed_extensions, 1);
    assert_eq!(t1.enabled_extensions, 1);
    assert_eq!(t1.total_active_dnr_rules, 1);

    // Disable extension -> DNR rules no longer fire
    rt.disable_extension(&ext_id, 200).unwrap();
    let ctx = DnrRequestContext::new(1, 1, 1, "https://blocked.test/x.js", ResourceType::Script);
    assert_eq!(
        rt.evaluate_network_request(&ctx).unwrap().decision,
        DnrTerminalDecision::Allow
    );

    // Re-enable -> DNR rule fires again
    rt.enable_extension(&ext_id).unwrap();
    assert!(matches!(
        rt.evaluate_network_request(&ctx).unwrap().decision,
        DnrTerminalDecision::Block { .. }
    ));

    // Uninstall -> cleans up everything
    rt.uninstall_extension(&ext_id, 300).unwrap();
    let t2 = rt.telemetry();
    assert_eq!(t2.installed_extensions, 0);
    assert_eq!(t2.enabled_extensions, 0);
    assert_eq!(t2.total_active_dnr_rules, 0);
}

#[test]
fn stress_10000_dnr_rules_indexed_evaluation_and_accuracy() {
    let mut rt = Mv3ExtensionRuntime::new();
    let ext_id = rt
        .install_from_json(&full_valid_manifest_json("Stress10K", "stress-10k-key"), 100)
        .unwrap();

    // 7,000 static rules + 2,500 dynamic rules + 500 session rules = 10,000 active DNR rules
    let static_rules: Vec<DnrRule> = (1..=7_000u32)
        .map(|i| {
            DnrRule::new(
                i,
                DnrAction::Block,
                DnrCondition::with_url_filter(format!("||tracker-{i}.adnet.test^")),
            )
            .with_priority(10)
        })
        .collect();
    rt.dnr
        .register_static_ruleset(&ext_id, "ruleset_ads", true, static_rules)
        .unwrap();

    let dynamic_rules: Vec<DnrRule> = (1..=2_500u32)
        .map(|i| {
            let idx = 7_000 + i;
            DnrRule::new(
                i,
                DnrAction::Block,
                DnrCondition::with_url_filter(format!("||tracker-{idx}.adnet.test^")),
            )
            .with_priority(10)
        })
        .collect();
    rt.dnr
        .update_dynamic_rules(&ext_id, &[], dynamic_rules)
        .unwrap();

    // 500 session rules: override first 250 trackers with Allow (priority 20), block 250 more
    let mut session_rules = Vec::with_capacity(500);
    for i in 1..=250u32 {
        session_rules.push(
            DnrRule::new(
                i,
                DnrAction::Allow,
                DnrCondition::with_url_filter(format!("||tracker-{i}.adnet.test^")),
            )
            .with_priority(20),
        );
    }
    for i in 251..=500u32 {
        let idx = 9_500 + (i - 250);
        session_rules.push(
            DnrRule::new(
                i,
                DnrAction::Block,
                DnrCondition::with_url_filter(format!("||tracker-{idx}.adnet.test^")),
            )
            .with_priority(15),
        );
    }
    rt.dnr
        .update_session_rules(&ext_id, &[], session_rules)
        .unwrap();

    assert_eq!(rt.dnr.active_rule_count(&ext_id), 10_000);

    // Evaluate 1,000 requests across allowlisted, blocked, and benign hosts and time it!
    let start = Instant::now();
    let mut blocked_count = 0usize;
    let mut allowed_count = 0usize;

    for i in 1..=1_000u32 {
        let url = if i <= 250 {
            // Allowlisted by priority-20 session rule
            format!("https://sub.tracker-{i}.adnet.test/pixel.gif")
        } else if i <= 750 {
            // Blocked by static/dynamic/session rule
            let target = 500 + (i * 12);
            format!("https://cdn.tracker-{target}.adnet.test/ad.js")
        } else {
            // Benign host
            format!("https://clean-site-{i}.example.com/main.js")
        };
        let ctx = DnrRequestContext::new(i as u64, 1, 1, url, ResourceType::Script);
        let res = rt.evaluate_network_request(&ctx).unwrap();
        match res.decision {
            DnrTerminalDecision::Block { .. } => blocked_count += 1,
            DnrTerminalDecision::Allow => allowed_count += 1,
            other => panic!("unexpected decision {other:?}"),
        }
    }

    let elapsed = start.elapsed();
    assert_eq!(blocked_count, 500);
    assert_eq!(allowed_count, 500);
    assert!(
        elapsed.as_millis() < 2_000,
        "1,000 evaluations against 10,000 indexed DNR rules took {:?} (expected < 2s)",
        elapsed
    );
}
