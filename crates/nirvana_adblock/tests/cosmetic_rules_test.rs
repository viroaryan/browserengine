use nirvana_adblock::cosmetic_rules::{
    DomainTrie, ExtendedAdBlockEngine, ExtendedResourceType, NetworkDecision, NetworkRequest,
};

#[test]
fn test_domain_trie_ancestor_lookup() {
    let mut trie = DomainTrie::new();
    trie.insert("example.com", "root-rule");
    trie.insert("ads.example.com", "ads-rule");
    trie.insert("other.org", "other-rule");

    let hits = trie.lookup_ancestors("sub.ads.example.com");
    assert_eq!(hits, vec![&"root-rule", &"ads-rule"]);
    assert!(trie.lookup_ancestors("unmatched.net").is_empty());
}

#[test]
fn test_cosmetic_hiding_exceptions_styles_and_scriptlets() {
    let mut engine = ExtendedAdBlockEngine::new();
    engine.load_filter_list(
        r#"
! Cosmetic rules
##.global-ad-banner
example.com##.site-specific-ad
example.com#@#.global-ad-banner
news.example.com##.paywall-overlay:style(opacity: 0 !important; pointer-events: none !important;)
example.com##+js(set-constant, adBlockDetected, false)
example.com##+js(aopr, adsbygoogle)
trusted.example.com#@#+js(aopr, adsbygoogle)
"#,
    );

    // Generic host gets global selector
    assert_eq!(
        engine.cosmetic_selectors_for("random.org"),
        vec![".global-ad-banner"]
    );

    // example.com has exception for .global-ad-banner, keeps .site-specific-ad
    let ex_sels = engine.cosmetic_selectors_for("example.com");
    assert_eq!(ex_sels, vec![".site-specific-ad"]);

    // news.example.com inherits style injection
    let css = engine.cosmetic_stylesheet_for("news.example.com");
    assert!(css.contains(".site-specific-ad"));
    assert!(css.contains(".paywall-overlay { opacity: 0 !important; pointer-events: none !important; }"));

    // Scriptlets compiled for example.com (both set-constant and aopr)
    let scripts_ex = engine.compiled_scriptlets_for("example.com");
    assert_eq!(scripts_ex.len(), 2);
    assert!(scripts_ex.iter().any(|s| s.contains("adBlockDetected") && s.contains("false")));
    assert!(scripts_ex.iter().any(|s| s.contains("adsbygoogle") && s.contains("nirvana-aopr")));

    // trusted.example.com suppresses aopr via #@#+js(aopr, adsbygoogle)
    let scripts_trusted = engine.compiled_scriptlets_for("trusted.example.com");
    assert_eq!(scripts_trusted.len(), 1);
    assert!(scripts_trusted[0].contains("adBlockDetected"));
}

#[test]
fn test_network_modifiers_domain_third_party_removeparam_and_cname_uncloaking() {
    let mut engine = ExtendedAdBlockEngine::new();
    engine.load_filter_list(
        r#"
||tracker.net^$third-party,script
||analytics.example.com/beacon.gif$image,domain=news.org|~safe.news.org
@@||tracker.net/allowed.js$script
||evil-important.net^$script,important
@@||evil-important.net^
$removeparam=utm_source
$removeparam=/^fbclid/
||shop.example.com^$removeparam=ref
"#,
    );

    // 1. Third-party script blocked, first-party allowed, image allowed
    let req_3p_script = NetworkRequest {
        url: "https://tracker.net/track.js",
        request_host: "tracker.net",
        source_host: "news.org",
        resource_type: ExtendedResourceType(ExtendedResourceType::SCRIPT),
    };
    assert!(matches!(
        engine.evaluate_network(&req_3p_script, &[]),
        NetworkDecision::Block(_)
    ));

    let req_1p_script = NetworkRequest {
        source_host: "app.tracker.net",
        ..req_3p_script
    };
    assert_eq!(
        engine.evaluate_network(&req_1p_script, &[]),
        NetworkDecision::Allow
    );

    let req_3p_img = NetworkRequest {
        resource_type: ExtendedResourceType(ExtendedResourceType::IMAGE),
        ..req_3p_script
    };
    assert_eq!(
        engine.evaluate_network(&req_3p_img, &[]),
        NetworkDecision::Allow
    );

    // 2. Exception rule allows allowed.js
    let req_exc = NetworkRequest {
        url: "https://tracker.net/allowed.js",
        request_host: "tracker.net",
        source_host: "news.org",
        resource_type: ExtendedResourceType(ExtendedResourceType::SCRIPT),
    };
    assert!(matches!(
        engine.evaluate_network(&req_exc, &[]),
        NetworkDecision::AllowByException(_)
    ));

    // 3. $important overrides @@ exception
    let req_imp = NetworkRequest {
        url: "https://evil-important.net/x.js",
        request_host: "evil-important.net",
        source_host: "news.org",
        resource_type: ExtendedResourceType(ExtendedResourceType::SCRIPT),
    };
    assert!(matches!(
        engine.evaluate_network(&req_imp, &[]),
        NetworkDecision::Block(_)
    ));

    // 4. $domain=news.org|~safe.news.org
    let req_dom_blocked = NetworkRequest {
        url: "https://analytics.example.com/beacon.gif",
        request_host: "analytics.example.com",
        source_host: "blog.news.org",
        resource_type: ExtendedResourceType(ExtendedResourceType::IMAGE),
    };
    assert!(matches!(
        engine.evaluate_network(&req_dom_blocked, &[]),
        NetworkDecision::Block(_)
    ));
    let req_dom_excluded = NetworkRequest {
        source_host: "safe.news.org",
        ..req_dom_blocked
    };
    assert_eq!(
        engine.evaluate_network(&req_dom_excluded, &[]),
        NetworkDecision::Allow
    );

    // 5. $removeparam stripping
    let req_rp = NetworkRequest {
        url: "https://shop.example.com/item?id=42&utm_source=email&fbclid=xyz&ref=partner#top",
        request_host: "shop.example.com",
        source_host: "shop.example.com",
        resource_type: ExtendedResourceType(ExtendedResourceType::DOCUMENT),
    };
    assert_eq!(
        engine.apply_removeparam(&req_rp).as_deref(),
        Some("https://shop.example.com/item?id=42#top")
    );

    // 6. CNAME-uncloaking blocks first-party subdomain cloaking Eulerian tracker
    let req_cloaked = NetworkRequest {
        url: "https://metrics.myshop.com/collect",
        request_host: "metrics.myshop.com",
        source_host: "www.myshop.com",
        resource_type: ExtendedResourceType(ExtendedResourceType::XHR),
    };
    let decision = engine.evaluate_network(
        &req_cloaked,
        &["myshop.eulerian.net".to_string()],
    );
    match decision {
        NetworkDecision::BlockCnameCloak(m) => {
            assert_eq!(m.cloaked_host, "metrics.myshop.com");
            assert_eq!(m.canonical_tracker_host, "myshop.eulerian.net");
            assert_eq!(m.tracker_vendor, "Eulerian");
        }
        other => panic!("expected BlockCnameCloak, got {other:?}"),
    }
}
