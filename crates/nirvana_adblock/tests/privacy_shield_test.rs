use nirvana_adblock::privacy_shield::{
    BlockedBloomFilter256, BloomFilter256, BounceTrackingDefender, CanvasNoiseSeed,
    CnameUncloaker, CosmeticRuleKind, DomNode, FingerprintDefense, FingerprintTier,
    FontEnumerationFilter, InMemoryCnameResolver, NavigationHop,
    ParsedUrlView, PrivacyShieldCoordinator, ProceduralEvaluator, ProceduralSelector,
    PublicSuffixMatcher, RawNavigatorSnapshot, RedirectChain, RedirectKind, RequestContext,
    ResourceTypeMask, ShieldFilterEngine, ShieldRegex, StorageAccessKind, StoragePurgeDecision,
    SurrogateRegistry, UrlTrackerStripper, WebAudioNoiseProfile, WebGlSpoofProfile,
    extract_url_tokens, fnv1a_64_lower,
};
use std::time::Instant;

#[test]
fn test_bloom_filter_256_zero_false_negatives_and_fp_rate() {
    let mut b256 = BloomFilter256::new(5);
    for i in 0..32u32 {
        b256.insert_token(format!("tracker-{i}").as_bytes());
    }
    for i in 0..32u32 {
        assert!(
            b256.may_contain_token(format!("tracker-{i}").as_bytes()),
            "BloomFilter256 must never produce false negatives"
        );
    }
    assert!(b256.popcount() > 0 && b256.popcount() <= 256);

    let mut other = BloomFilter256::new(5);
    other.insert_token(b"extra-beacon");
    b256.union_with(&other);
    assert!(b256.may_contain_token(b"extra-beacon"));

    // BlockedBloomFilter256 across 10,000 distinct tokens
    let mut blocked_bloom = BlockedBloomFilter256::with_capacity(10_000, 5);
    for i in 0..10_000u64 {
        let tok = format!("ads-token-{i}.doubleclick.net");
        blocked_bloom.insert_hash(fnv1a_64_lower(tok.as_bytes()));
    }
    for i in 0..10_000u64 {
        let tok = format!("ads-token-{i}.doubleclick.net");
        assert!(blocked_bloom.may_contain_hash(fnv1a_64_lower(tok.as_bytes())));
    }

    let mut false_positives = 0usize;
    let probes = 5_000usize;
    for i in 0..probes {
        let miss = format!("clean-editorial-article-{i}.example.org");
        if blocked_bloom.may_contain_hash(fnv1a_64_lower(miss.as_bytes())) {
            false_positives += 1;
        }
    }
    let fp_rate = (false_positives as f64) / (probes as f64);
    assert!(
        fp_rate < 0.03,
        "BlockedBloomFilter256 FP rate too high: {fp_rate:.4}"
    );
    assert!(blocked_bloom.total_popcount() > 0);
}

#[test]
fn test_public_suffix_and_third_party_evaluation() {
    let ps = PublicSuffixMatcher::new();
    assert_eq!(ps.registrable_domain("metrics.shop.co.uk"), "shop.co.uk");
    assert_eq!(ps.registrable_domain("cdn.news.com.au"), "news.com.au");
    assert_eq!(ps.registrable_domain("app.user.github.io"), "user.github.io");
    assert_eq!(ps.registrable_domain("192.168.1.42"), "192.168.1.42");
    assert_eq!(ps.registrable_domain("[2001:db8::1]"), "2001:db8::1");

    assert!(!ps.is_third_party("api.shop.co.uk", "www.shop.co.uk"));
    assert!(ps.is_third_party("tracker.adtech.com", "www.shop.co.uk"));
    assert!(ps.is_third_party("other.github.io", "user.github.io"));
}

#[test]
fn test_easylist_ublock_domain_anchor_and_resource_options() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
! Standard EasyList & uBO rules
||tracker.example.com^$script,third-party,domain=news.org|blog.net,~trusted.news.org
||cdn.metrics.io^$xhr,to=cdn.metrics.io,~image
||ads.partner.com^$third-party,denyallow=safe.ads.partner.com
/CaseSensitiveToken/$match-case
"#,
    );

    let ps = engine.public_suffix_matcher().clone();

    // Matches 3p script on news.org
    let u1 = ParsedUrlView::parse("https://sub.tracker.example.com/pixel.js?v=1");
    let ctx1 = RequestContext::build(&u1, "www.news.org", ResourceTypeMask(ResourceTypeMask::SCRIPT), &ps);
    assert!(engine.evaluate_request(&ctx1).blocked);

    // Excluded subdomain ~trusted.news.org must NOT be blocked
    let ctx2 = RequestContext::build(
        &u1,
        "trusted.news.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    );
    assert!(!engine.evaluate_request(&ctx2).blocked);

    // Wrong resource type (image instead of script) must NOT be blocked
    let ctx3 = RequestContext::build(&u1, "www.news.org", ResourceTypeMask(ResourceTypeMask::IMAGE), &ps);
    assert!(!engine.evaluate_request(&ctx3).blocked);

    // $denyallow allows safe.ads.partner.com while blocking evil.ads.partner.com
    let u_bad = ParsedUrlView::parse("https://evil.ads.partner.com/ad.js");
    let u_safe = ParsedUrlView::parse("https://safe.ads.partner.com/lib.js");
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &u_bad,
                "publisher.com",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );
    assert!(
        !engine
            .evaluate_request(&RequestContext::build(
                &u_safe,
                "publisher.com",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );

    // $match-case checks exact casing
    let u_ci = ParsedUrlView::parse("https://other.org/casesensitivetoken/x");
    let u_cs = ParsedUrlView::parse("https://other.org/CaseSensitiveToken/x");
    assert!(
        !engine
            .evaluate_request(&RequestContext::build(
                &u_ci,
                "other.org",
                ResourceTypeMask(ResourceTypeMask::OTHER),
                &ps
            ))
            .blocked
    );
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &u_cs,
                "other.org",
                ResourceTypeMask(ResourceTypeMask::OTHER),
                &ps
            ))
            .blocked
    );
}

#[test]
fn test_exception_important_and_badfilter_precedence() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
||adserv.example^$script
@@||adserv.example/sdk.js$script
||forceblock.example^$script,important
@@||forceblock.example/normal-allow.js$script
||doubleforce.example^$script,important
@@||doubleforce.example/vip.js$script,important
||badrule.example^$script,third-party
||badrule.example^$script,third-party,badfilter
||badrule-reverse.example^$image,badfilter
||badrule-reverse.example^$image
"#,
    );
    let ps = engine.public_suffix_matcher().clone();

    // Normal @@ overrides normal block
    let u_sdk = ParsedUrlView::parse("https://adserv.example/sdk.js");
    let d1 = engine.evaluate_request(&RequestContext::build(
        &u_sdk,
        "site.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    ));
    assert!(!d1.blocked && d1.exception);

    // $important block overrides normal @@ exception
    let u_fb = ParsedUrlView::parse("https://forceblock.example/normal-allow.js");
    let d2 = engine.evaluate_request(&RequestContext::build(
        &u_fb,
        "site.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    ));
    assert!(d2.blocked && d2.important);

    // @@...$important overrides $important block
    let u_df = ParsedUrlView::parse("https://doubleforce.example/vip.js");
    let d3 = engine.evaluate_request(&RequestContext::build(
        &u_df,
        "site.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    ));
    assert!(!d3.blocked && d3.exception && d3.important);

    // $badfilter cancels rule both before and after
    let u_bad1 = ParsedUrlView::parse("https://badrule.example/x.js");
    assert!(
        !engine
            .evaluate_request(&RequestContext::build(
                &u_bad1,
                "site.org",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );
    let u_bad2 = ParsedUrlView::parse("https://badrule-reverse.example/p.png");
    assert!(
        !engine
            .evaluate_request(&RequestContext::build(
                &u_bad2,
                "site.org",
                ResourceTypeMask(ResourceTypeMask::IMAGE),
                &ps
            ))
            .blocked
    );
    assert_eq!(engine.stats().badfilter_disabled_count, 2);
}

#[test]
fn test_regex_network_rules_and_redos_step_bound() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
/^https?:\/\/[a-z0-9-]+\.adtrack\d{2}\.net\/v[12]\/beacon\b/$xhr,third-party
"#,
    );
    let ps = engine.public_suffix_matcher().clone();

    let u_hit = ParsedUrlView::parse("https://eu-01.adtrack42.net/v2/beacon?t=99");
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &u_hit,
                "news.com",
                ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
                &ps
            ))
            .blocked
    );

    let u_miss = ParsedUrlView::parse("https://eu-01.adtrack42.net/v3/beacon");
    assert!(
        !engine
            .evaluate_request(&RequestContext::build(
                &u_miss,
                "news.com",
                ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
                &ps
            ))
            .blocked
    );

    // Step-bounded ReDoS safety check
    let evil_re = ShieldRegex::compile("(a+)+b", false).expect("valid regex");
    let pathological = format!("{}c", "a".repeat(32));
    assert!(!evil_re.is_match(&pathological));
}

#[test]
fn test_csp_and_response_header_rules() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
||adframe.example^$csp=script-src 'self' 'unsafe-inline'
||allowcsp.adframe.example^$csp=script-src 'self' 'unsafe-inline'
@@||allowcsp.adframe.example^$csp=script-src 'self' 'unsafe-inline'
||trackcdn.example^$header=x-ad-network:/(doubleclick|criteo)/i
@@||safe.trackcdn.example^$header=x-ad-network:/(doubleclick|criteo)/i
"#,
    );
    let ps = engine.public_suffix_matcher().clone();

    let u1 = ParsedUrlView::parse("https://adframe.example/embed.html");
    let ctx1 = RequestContext::build(
        &u1,
        "adframe.example",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &ps,
    );
    assert_eq!(
        engine.evaluate_csp_directives(&ctx1),
        vec!["script-src 'self' 'unsafe-inline'"]
    );

    let u2 = ParsedUrlView::parse("https://allowcsp.adframe.example/embed.html");
    let ctx2 = RequestContext::build(
        &u2,
        "allowcsp.adframe.example",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &ps,
    );
    assert!(engine.evaluate_csp_directives(&ctx2).is_empty());

    let u3 = ParsedUrlView::parse("https://cdn.trackcdn.example/data.json");
    let ctx3 = RequestContext::build(
        &u3,
        "publisher.org",
        ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
        &ps,
    );
    let bad_headers = vec![("X-Ad-Network".to_string(), "Criteo-RTB".to_string())];
    assert!(engine.evaluate_response_headers(&ctx3, &bad_headers).is_some());

    let u4 = ParsedUrlView::parse("https://safe.trackcdn.example/data.json");
    let ctx4 = RequestContext::build(
        &u4,
        "publisher.org",
        ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
        &ps,
    );
    assert!(engine.evaluate_response_headers(&ctx4, &bad_headers).is_none());
}

#[test]
fn test_cosmetic_hiding_style_scriptlet_and_doc_exceptions() {
    let mut coord = PrivacyShieldCoordinator::new();
    coord.load_mixed_filter_list(
        r#"
##.global-ad-slot
news.example.com##.site-banner
news.example.com#@#.global-ad-slot
news.example.com##.modal-backdrop:style(display: none !important; pointer-events: none !important;)
news.example.com##+js(set-constant, canRunAds, false)
news.example.com##+js(abort-on-property-read, adsbygoogle)
clean.news.example.com#@#+js(abort-on-property-read, adsbygoogle)
@@||genhide.org^$generichide
@@||fullallow.org^$elemhide
"#,
    );

    let b_news = coord.cosmetic_bundle_for_page("https://news.example.com/world");
    assert_eq!(b_news.hiding_selectors, vec![".site-banner"]);
    assert_eq!(
        b_news.injected_styles,
        vec![".modal-backdrop { display: none !important; pointer-events: none !important; }"]
    );
    assert_eq!(b_news.scriptlets.len(), 2);

    let b_clean = coord.cosmetic_bundle_for_page("https://clean.news.example.com/");
    assert_eq!(b_clean.scriptlets.len(), 1);
    assert_eq!(b_clean.scriptlets[0].0, "set-constant");

    // $generichide suppresses ##.global-ad-slot while keeping domain-specific rules
    let b_gh = coord.cosmetic_bundle_for_page("https://genhide.org/article");
    assert!(b_gh.hiding_selectors.is_empty());

    // $elemhide disables all cosmetic hiding
    let b_eh = coord.cosmetic_bundle_for_page("https://fullallow.org/");
    assert!(b_eh.hiding_selectors.is_empty());
    assert!(b_eh.scriptlets.is_empty());
}

#[test]
fn test_procedural_has_and_not_selectors() {
    let tree = DomNode::new(1, "main")
        .with_child(
            DomNode::new(2, "div")
                .with_classes(&["feed-card"])
                .with_child(DomNode::new(3, "span").with_classes(&["sponsored-badge"]).with_text("Ad"))
                .with_child(DomNode::new(4, "p").with_text("Buy widgets")),
        )
        .with_child(
            DomNode::new(5, "div")
                .with_classes(&["feed-card", "organic"])
                .with_child(DomNode::new(6, "span").with_classes(&["sponsored-badge"]).with_text("Badge"))
                .with_child(DomNode::new(7, "p").with_text("Editorial story")),
        )
        .with_child(
            DomNode::new(8, "div")
                .with_classes(&["feed-card"])
                .with_child(DomNode::new(9, "p").with_text("Normal post")),
        );

    let sel = ProceduralSelector::parse("div.feed-card:has(span.sponsored-badge):not(.organic)")
        .expect("valid procedural selector");
    assert!(sel.is_procedural());

    let eval = ProceduralEvaluator::new("/feed");
    assert_eq!(eval.evaluate(&tree, &sel), vec![2]);
}

#[test]
fn test_procedural_has_text_literal_and_regex() {
    let tree = DomNode::new(10, "section")
        .with_child(
            DomNode::new(11, "article")
                .with_child(DomNode::new(12, "span").with_text("Promoted"))
                .with_child(DomNode::new(13, "h2").with_text("Deal of the day")),
        )
        .with_child(
            DomNode::new(14, "article")
                .with_child(DomNode::new(15, "span").with_text("sponsored   content"))
                .with_child(DomNode::new(16, "h2").with_text("Partner post")),
        )
        .with_child(
            DomNode::new(17, "article")
                .with_child(DomNode::new(18, "h2").with_text("Breaking news")),
        );

    let eval = ProceduralEvaluator::new("/");
    let sel_lit = ProceduralSelector::parse("article:has-text(Promoted)").expect("valid");
    assert_eq!(eval.evaluate(&tree, &sel_lit), vec![11]);

    let sel_re = ProceduralSelector::parse("article:has-text(/sponsored\\s+content/i)").expect("valid");
    assert_eq!(eval.evaluate(&tree, &sel_re), vec![14]);
}

#[test]
fn test_procedural_upward_n_and_upward_selector() {
    let tree = DomNode::new(100, "div").with_child(
        DomNode::new(101, "article")
            .with_classes(&["post-container"])
            .with_child(
                DomNode::new(102, "div")
                    .with_classes(&["meta-row"])
                    .with_child(DomNode::new(103, "span").with_text("Sponsored")),
            ),
    );

    let eval = ProceduralEvaluator::new("/home");
    let sel_steps = ProceduralSelector::parse("span:has-text(Sponsored):upward(2)").expect("valid");
    assert_eq!(eval.evaluate(&tree, &sel_steps), vec![101]);

    let sel_anc =
        ProceduralSelector::parse("span:has-text(Sponsored):upward(article.post-container)")
            .expect("valid");
    assert_eq!(eval.evaluate(&tree, &sel_anc), vec![101]);
}

#[test]
fn test_procedural_matches_css_before_after_and_min_text_length() {
    let tree = DomNode::new(200, "body")
        .with_child(
            DomNode::new(201, "div")
                .with_classes(&["overlay"])
                .with_style("position", "fixed")
                .with_style("z-index", "99999")
                .with_before_style("content", "\"Sponsored Ad\"")
                .with_text("Please disable your blocker to continue reading."),
        )
        .with_child(
            DomNode::new(202, "div")
                .with_classes(&["overlay"])
                .with_style("position", "relative")
                .with_after_style("display", "block")
                .with_text("Short"),
        );

    let eval = ProceduralEvaluator::new("/articles/2026/tech");
    let sel_css = ProceduralSelector::parse(
        "div.overlay:matches-css(position: fixed):matches-css-before(content: /Ad/):min-text-length(20):matches-path(/^\\/articles\\//)",
    )
    .expect("valid");
    assert_eq!(eval.evaluate(&tree, &sel_css), vec![201]);
}

#[test]
fn test_procedural_xpath_and_action_suffixes() {
    let tree = DomNode::new(300, "div").with_child(
        DomNode::new(301, "div")
            .with_attr("data-ad-unit", "leaderboard")
            .with_text("Banner"),
    );
    let eval = ProceduralEvaluator::new("/");
    let xp = ProceduralSelector::parse(":xpath(.//div[@data-ad-unit='leaderboard'])").expect("valid");
    assert_eq!(eval.evaluate(&tree, &xp), vec![301]);

    let r1 = nirvana_adblock::privacy_shield::CosmeticRule::parse("example.com##.ad:remove()")
        .expect("parse")
        .expect("some");
    assert!(matches!(r1.kind, CosmeticRuleKind::RemoveElement(_)));

    let r2 = nirvana_adblock::privacy_shield::CosmeticRule::parse(
        "example.com##a.out:remove-attr(ping)",
    )
    .expect("parse")
    .expect("some");
    assert!(matches!(
        r2.kind,
        CosmeticRuleKind::RemoveAttr { ref attr_name, .. } if attr_name == "ping"
    ));

    let r3 = nirvana_adblock::privacy_shield::CosmeticRule::parse(
        "example.com##body:remove-class(noscroll)",
    )
    .expect("parse")
    .expect("some");
    assert!(matches!(
        r3.kind,
        CosmeticRuleKind::RemoveClass { ref class_name, .. } if class_name == "noscroll"
    ));
}

#[test]
fn test_removeparam_60_plus_builtin_trackers_preserving_order_and_encoding() {
    let stripper = UrlTrackerStripper::new();
    assert!(
        stripper.builtin_param_count() >= 60,
        "expected >= 60 built-in tracking params, got {}",
        stripper.builtin_param_count()
    );

    let dirty = "https://shop.example.org/search?q=rust%20async%2Fawait&utm_source=newsletter&fbclid=IwAR0xyz&page=2&gclid=Cj0KC&mc_eid=abc&yclid=999&sort=price_asc&flag&msclkid=ms1&ttclid=tt1&li_fat_id=li1&_hsenc=p2ANq&mkt_tok=tok1#results";
    let res = stripper.strip_url(dirty);
    assert!(res.was_modified);
    assert_eq!(
        res.cleaned_url,
        "https://shop.example.org/search?q=rust%20async%2Fawait&page=2&sort=price_asc&flag#results"
    );
    assert_eq!(res.stripped_params.len(), 10);

    // Stripping all params removes '?' cleanly while preserving '#fragment'
    let only_trackers = "https://example.org/post?utm_medium=social&fbclid=123&gbraid=456#top";
    let res2 = stripper.strip_url(only_trackers);
    assert_eq!(res2.cleaned_url, "https://example.org/post#top");

    // Verify 65+ distinct tracker params are all recognized
    let sample_65 = [
        "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "utm_id",
        "utm_source_platform", "utm_creative_format", "utm_marketing_tactic", "utm_cid",
        "utm_reader", "utm_name", "utm_pubreferrer", "utm_swu", "utm_viz_id", "gclid", "gclsrc",
        "dclid", "gbraid", "wbraid", "gad_source", "gad_campaignid", "srsltid", "fbclid",
        "fb_action_ids", "fb_action_types", "fb_ref", "fb_source", "fb_comment_id", "igshid",
        "igsh", "msclkid", "twclid", "ttclid", "li_fat_id", "mc_cid", "mc_eid", "yclid",
        "ymclid", "_openstat", "_hsenc", "_hsmi", "hsCtaTracking", "__hsfp", "__hssc", "__hstc",
        "hsa_acc", "hsa_cam", "hsa_grp", "hsa_ad", "mkt_tok", "elqTrackId", "elqTrack", "_ke",
        "ml_subscriber", "ml_subscriber_hash", "drip_email", "ck_subscriber_id", "vero_conv",
        "vero_id", "oly_anon_id", "oly_enc_id", "vgo_ee", "wickedid", "rb_clickid", "s_cid",
    ];
    for p in sample_65 {
        let u = format!("https://example.com/item?id=42&{p}=val");
        let out = stripper.strip_url(&u);
        assert_eq!(out.cleaned_url, "https://example.com/item?id=42", "failed to strip {p}");
    }
}

#[test]
fn test_removeparam_custom_regex_exact_keep_only_and_exceptions() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
||promo.example.com^$removeparam=/^custom_trk_/
||share.example.com^$removeparam=ref=share
||onlyid.example.com^$removeparam=~id
||wipe.example.com^$removeparam
@@||wipe.example.com/keep^$removeparam
"#,
    );
    let stripper = UrlTrackerStripper::new();

    let o1 = stripper.strip_url_with_engine(
        "https://promo.example.com/p?keep=1&custom_trk_id=abc&custom_trk_src=x",
        "promo.example.com",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &engine,
    );
    assert_eq!(o1.cleaned_url, "https://promo.example.com/p?keep=1");

    let o2 = stripper.strip_url_with_engine(
        "https://share.example.com/p?ref=share&ref=keep",
        "share.example.com",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &engine,
    );
    assert_eq!(o2.cleaned_url, "https://share.example.com/p?ref=keep");

    let o3 = stripper.strip_url_with_engine(
        "https://onlyid.example.com/v?id=99&junk=1&extra=2",
        "onlyid.example.com",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &engine,
    );
    assert_eq!(o3.cleaned_url, "https://onlyid.example.com/v?id=99");

    // @@ exception cancels $removeparam on /keep
    let o4 = stripper.strip_url_with_engine(
        "https://wipe.example.com/keep?token=123&mode=auth",
        "wipe.example.com",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        &engine,
    );
    assert_eq!(
        o4.cleaned_url,
        "https://wipe.example.com/keep?token=123&mode=auth"
    );
}

#[test]
fn test_redirect_surrogate_registry_and_priority() {
    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list(
        r#"
||google-analytics.com/analytics.js$script,redirect=noop.js:10
||google-analytics.com/analytics.js$script,redirect=google-analytics_analytics.js:50
||googletagmanager.com/gtm.js$script,redirect=googletagmanager_gtm.js
||pixel.tracker.net/p.gif$image,redirect=1x1.gif
||ad.tracker.net/b.png$image,redirect=2x2.png
||style.tracker.net/ad.css$stylesheet,redirect=empty.css
"#,
    );
    let ps = engine.public_suffix_matcher().clone();
    let reg = SurrogateRegistry::new();

    // Higher priority redirect=50 wins over priority 10
    let u_ga = ParsedUrlView::parse("https://www.google-analytics.com/analytics.js");
    let dec_ga = engine.evaluate_request(&RequestContext::build(
        &u_ga,
        "news.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    ));
    assert!(dec_ga.blocked);
    assert_eq!(
        dec_ga.redirect_surrogate.as_deref(),
        Some("google-analytics_analytics.js")
    );
    let ga_res = reg
        .resolve(dec_ga.redirect_surrogate.as_deref().unwrap())
        .expect("GA surrogate");
    assert!(ga_res.as_text().unwrap().contains("hitCallback"));
    assert!(ga_res.to_data_uri().starts_with("data:application/javascript;base64,"));

    // GTM surrogate
    let gtm_res = reg.resolve("googletagmanager_gtm.js").expect("GTM");
    assert!(gtm_res.as_text().unwrap().contains("dataLayer"));

    // 1x1.gif valid GIF89a header
    let gif_res = reg.resolve("1x1.gif").expect("1x1.gif");
    assert_eq!(&gif_res.body[0..6], b"GIF89a");

    // 2x2.png valid PNG signature & IHDR dimensions
    let png_res = reg.resolve("2x2.png").expect("2x2.png");
    assert_eq!(
        &png_res.body[0..8],
        &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
    );
    assert_eq!(&png_res.body[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes([png_res.body[16], png_res.body[17], png_res.body[18], png_res.body[19]]), 2);
    assert_eq!(u32::from_be_bytes([png_res.body[20], png_res.body[21], png_res.body[22], png_res.body[23]]), 2);

    // empty.css and noop.js
    assert_eq!(reg.resolve("empty.css").unwrap().mime_type, "text/css");
    assert!(reg.resolve("noop.js").unwrap().as_text().unwrap().contains("use strict"));
}

#[test]
fn test_cname_uncloaking_multihop_and_filter_engine() {
    let mut resolver = InMemoryCnameResolver::new();
    // Multi-hop cloak to known tracker suffix
    resolver.insert("metrics.retailer.com", "edge.cloak-proxy.net", 120);
    resolver.insert("edge.cloak-proxy.net", "data.eulerian.net", 60);
    // Cloak to filter-list-blocked custom domain (not in builtin CNAME suffixes)
    resolver.insert("stats.news.com", "ingest.custom-spy.io", 300);
    // Same-party routing (must NOT trigger)
    resolver.insert("static.retailer.com", "assets.retailer.com", 300);
    // Benign CDN routing
    resolver.insert("img.retailer.com", "d12345.cloudfront.net", 300);
    // Uncloaked third-party non-blocked SaaS -> 7-day cookie TTL cap
    resolver.insert("support.retailer.com", "widget.zendesk-like.io", 300);
    // CNAME loop safety
    resolver.insert("loop1.evil.test", "loop2.evil.test", 60);
    resolver.insert("loop2.evil.test", "loop1.evil.test", 60);

    let mut engine = ShieldFilterEngine::new();
    engine.load_filter_list("||custom-spy.io^$third-party");

    let mut uncloaker = CnameUncloaker::new();

    // 1. Multi-hop Eulerian cloak blocked + TTL cached
    let r1 = uncloaker.uncloak_request(
        "https://metrics.retailer.com/collect.js",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert!(!r1.from_cache);
    assert!(r1.is_cloaked_third_party);
    assert!(r1.should_block);
    assert!(r1.strip_set_cookie);
    assert_eq!(r1.uncloaked_host, "data.eulerian.net");
    assert_eq!(r1.matched_tracker_suffix.as_deref(), Some("eulerian.net"));

    // Cache hit within TTL (60s -> 61_000ms)
    let r1_cached = uncloaker.uncloak_request(
        "https://metrics.retailer.com/collect.js",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &resolver,
        Some(&engine),
        30_000,
    );
    assert!(r1_cached.from_cache);
    assert!(r1_cached.should_block);

    // Cache expired after TTL (at 70_000ms)
    let r1_expired = uncloaker.uncloak_request(
        "https://metrics.retailer.com/collect.js",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &resolver,
        Some(&engine),
        70_000,
    );
    assert!(!r1_expired.from_cache);

    // 2. Uncloaked target matched by ShieldFilterEngine rule
    let r2 = uncloaker.uncloak_request(
        "https://stats.news.com/evt",
        "www.news.com",
        ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert!(r2.should_block);
    assert_eq!(
        r2.matched_filter_rule.as_deref(),
        Some("||custom-spy.io^$third-party")
    );

    // 3. First-party same-eTLD+1 CNAME allowed cleanly
    let r3 = uncloaker.uncloak_request(
        "https://static.retailer.com/app.css",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::STYLESHEET),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert!(!r3.should_block);
    assert!(!r3.is_cloaked_third_party);

    // 4. Benign CDN CNAME not blocked
    let r4 = uncloaker.uncloak_request(
        "https://img.retailer.com/hero.webp",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::IMAGE),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert!(!r4.should_block);
    assert!(!r4.is_cloaked_third_party);

    // 5. Third-party unblocked CNAME gets 7-day cookie TTL cap
    let r5 = uncloaker.uncloak_request(
        "https://support.retailer.com/chat.js",
        "www.retailer.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert!(!r5.should_block);
    assert!(r5.is_cloaked_third_party);
    assert_eq!(r5.cap_cookie_ttl_secs, Some(7 * 24 * 3600));

    // 6. CNAME loop terminates gracefully
    let r_loop = uncloaker.uncloak_request(
        "https://loop1.evil.test/x",
        "site.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &resolver,
        Some(&engine),
        1_000,
    );
    assert_eq!(r_loop.chain.len(), 2);
}

#[test]
fn test_bounce_tracking_mitigation_and_purge_decisions() {
    let mut defender = BounceTrackingDefender::new().with_timings(
        60_000,     // 60s purge grace period
        3_600_000,  // 1h user activation TTL
        5_000,      // 5s client-side bounce dwell threshold
    );

    // Prior user interaction on sso.idp.example
    defender.record_user_activation("https://login.idp.example", 10_000);
    // WebAuthn / PWA exemption on auth.passkey.example
    defender.grant_exemption("auth.passkey.example", "WebAuthn Credential");

    let chain = RedirectChain {
        initiator_url: "https://publisher.org/article".to_string(),
        hops: vec![
            NavigationHop {
                url: "https://click.bounce-tracker.net/r?u=1".to_string(),
                redirect_kind: Some(RedirectKind::Http3xx),
                dwell_time_ms: 15,
                wrote_state: vec![StorageAccessKind::CookieWrite],
                had_user_interaction: false,
            },
            NavigationHop {
                url: "https://relay.js-bouncer.org/hop".to_string(),
                redirect_kind: Some(RedirectKind::ClientSideScript),
                dwell_time_ms: 250,
                wrote_state: vec![
                    StorageAccessKind::LocalStorage,
                    StorageAccessKind::IndexedDb,
                ],
                had_user_interaction: false,
            },
            NavigationHop {
                url: "https://login.idp.example/oauth".to_string(),
                redirect_kind: Some(RedirectKind::Http3xx),
                dwell_time_ms: 20,
                wrote_state: vec![StorageAccessKind::CookieWrite],
                had_user_interaction: false,
            },
            NavigationHop {
                url: "https://auth.passkey.example/verify".to_string(),
                redirect_kind: Some(RedirectKind::Http3xx),
                dwell_time_ms: 20,
                wrote_state: vec![StorageAccessKind::CookieWrite],
                had_user_interaction: false,
            },
            // Slow user-read intermediate page (> 5_000 ms dwell) -> NOT bounce
            NavigationHop {
                url: "https://slow-landing.org/promo".to_string(),
                redirect_kind: Some(RedirectKind::ClientSideScript),
                dwell_time_ms: 25_000,
                wrote_state: vec![StorageAccessKind::CookieWrite],
                had_user_interaction: false,
            },
        ],
        final_url: "https://merchant.example/product".to_string(),
        timestamp_ms: 50_000,
    };

    let flagged = defender.evaluate_redirect_chain(&chain);
    assert!(flagged.contains(&"bounce-tracker.net".to_string()));
    assert!(flagged.contains(&"js-bouncer.org".to_string()));
    assert!(!flagged.contains(&"slow-landing.org".to_string()));

    // Inside grace window (at t=80_000ms, elapsed=30_000 < 60_000) -> PendingGraceWindow
    assert!(matches!(
        defender.decision_for_site("bounce-tracker.net", 80_000),
        StoragePurgeDecision::PendingGraceWindow { remaining_ms: 30_000, .. }
    ));

    // After grace window (at t=120_000ms) -> PurgeAll for bouncers, Keep for interacted/exempt
    let summary = defender.execute_purge_cycle(120_000);
    assert_eq!(
        summary.purged_sites,
        vec!["bounce-tracker.net", "js-bouncer.org"]
    );
    assert_eq!(summary.preserved_interacted, vec!["idp.example"]);
    assert_eq!(summary.preserved_exempted, vec!["passkey.example"]);
    assert_eq!(summary.total_partitions_cleared, 3);
}

#[test]
fn test_fingerprint_canvas_faraday_determinism_and_isolation() {
    let salt_a = [0x11u8; 16];
    let salt_b = [0x22u8; 16];

    let mut defense_a = FingerprintDefense::new(salt_a);
    defense_a.set_default_tier(FingerprintTier::Standard);
    defense_a.set_origin_tier("https://trusted-paint.app", FingerprintTier::Off);

    // Same session + same origin => identical perturbations
    let seed1 = defense_a.canvas_seed_for("https://fp-check.example");
    let seed2 = defense_a.canvas_seed_for("https://fp-check.example");
    assert_eq!(seed1.seed_u64, seed2.seed_u64);

    // 16x16 RGBA image with top row transparent (alpha=0) and rest opaque
    let mut base_img = vec![128u8; 16 * 16 * 4];
    for px in 0..16 {
        base_img[px * 4 + 3] = 0; // transparent top row
    }

    let mut img_a1 = base_img.clone();
    let mut img_a2 = base_img.clone();
    let mods1 = seed1.perturb_rgba_buffer(&mut img_a1, 16, 16);
    let mods2 = seed2.perturb_rgba_buffer(&mut img_a2, 16, 16);
    assert!(mods1 > 0);
    assert_eq!(mods1, mods2);
    assert_eq!(img_a1, img_a2, "same origin+session must be deterministic");

    // Transparent pixels must remain untouched
    for px in 0..16 {
        assert_eq!(&img_a1[px * 4..px * 4 + 4], &[128, 128, 128, 0]);
    }
    // Perturbation amplitude bounded by +-2 in Standard tier
    for (&orig, &perturbed) in base_img.iter().zip(img_a1.iter()) {
        assert!((i16::from(orig) - i16::from(perturbed)).abs() <= 2);
    }

    // Different origin => distinct canvas fingerprint
    let seed_other_origin = defense_a.canvas_seed_for("https://other-site.example");
    let img_other = seed_other_origin.perturb_to_data_url_rgba(&base_img, 16, 16);
    assert_ne!(img_a1, img_other);

    // Different session salt => distinct canvas fingerprint
    let seed_other_session =
        CanvasNoiseSeed::derive(&salt_b, "https://fp-check.example", FingerprintTier::Standard);
    let img_session_b = seed_other_session.perturb_to_data_url_rgba(&base_img, 16, 16);
    assert_ne!(img_a1, img_session_b);

    // Tier::Off leaves image untouched
    let seed_off = defense_a.canvas_seed_for("https://trusted-paint.app");
    let mut img_off = base_img.clone();
    assert_eq!(seed_off.perturb_rgba_buffer(&mut img_off, 16, 16), 0);
    assert_eq!(img_off, base_img);

    // measureText deterministic jitter
    let w1 = seed1.perturb_text_width(100.0, "Hello Nirvana");
    let w2 = seed2.perturb_text_width(100.0, "Hello Nirvana");
    let w_other = seed_other_origin.perturb_text_width(100.0, "Hello Nirvana");
    assert_eq!(w1, w2);
    assert_ne!(w1, w_other);
    assert!((w1 - 100.0).abs() < 1e-3);
}

#[test]
fn test_fingerprint_webaudio_analyser_and_channel_faraday() {
    let salt = [0x5au8; 16];
    let p_a1 = WebAudioNoiseProfile::derive(&salt, "https://audio1.test", FingerprintTier::Standard);
    let p_a2 = WebAudioNoiseProfile::derive(&salt, "https://audio1.test", FingerprintTier::Standard);
    let p_b = WebAudioNoiseProfile::derive(&salt, "https://audio2.test", FingerprintTier::Standard);
    let p_off = WebAudioNoiseProfile::derive(&salt, "https://audio1.test", FingerprintTier::Off);

    let orig_freq = vec![-60.0f32; 64];
    let mut f1 = orig_freq.clone();
    let mut f2 = orig_freq.clone();
    let mut fb = orig_freq.clone();
    let mut f_off = orig_freq.clone();

    assert_eq!(p_a1.perturb_analyser_float_data(&mut f1), 64);
    assert_eq!(p_a2.perturb_analyser_float_data(&mut f2), 64);
    p_b.perturb_analyser_float_data(&mut fb);
    assert_eq!(p_off.perturb_analyser_float_data(&mut f_off), 0);

    assert_eq!(f1, f2);
    assert_ne!(f1, orig_freq);
    assert_ne!(f1, fb);
    assert_eq!(f_off, orig_freq);

    let mut ch = vec![0.25f32; 32];
    assert_eq!(p_a1.perturb_channel_samples(0, &mut ch), 32);
    for &s in &ch {
        assert!((s - 0.25).abs() < 1e-4);
    }

    let strict = WebAudioNoiseProfile::derive(&salt, "https://audio1.test", FingerprintTier::Strict);
    let props = strict.normalized_context_props(96_000.0, 0.00533, 0.01234, 8);
    assert_eq!(props.sample_rate, 48_000.0);
    assert_eq!(props.max_channel_count, 2);
}

#[test]
fn test_fingerprint_webgl_navigator_screen_bucketing() {
    let salt = [0x99u8; 16];
    let mut defense = FingerprintDefense::new(salt);
    defense.set_raw_navigator(RawNavigatorSnapshot {
        hardware_concurrency: 24,
        device_memory_gb: 64.0,
        platform: "Windows 11".to_string(),
        user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/131.0.6778.85".to_string(),
        languages: vec!["en-US".to_string(), "en".to_string(), "de-DE".to_string()],
        max_touch_points: 10,
        screen_width: 3440,
        screen_height: 1440,
        viewport_width: 1366,
        viewport_height: 768,
        device_pixel_ratio: 1.75,
    });

    defense.set_default_tier(FingerprintTier::Standard);
    let nav_std = defense.navigator_profile_for("https://site.test");
    assert_eq!(nav_std.hardware_concurrency, 8);
    assert_eq!(nav_std.device_memory_gb, 8.0);
    assert_eq!(nav_std.languages, vec!["en-US", "en"]);
    assert_eq!(nav_std.screen.width, 1920);
    assert_eq!(nav_std.screen.height, 1080);
    assert_eq!(nav_std.screen.device_pixel_ratio, 2.0);
    assert!(nav_std.global_privacy_control);

    defense.set_origin_tier("https://strict.test", FingerprintTier::Strict);
    let nav_strict = defense.navigator_profile_for("https://strict.test");
    assert_eq!(nav_strict.hardware_concurrency, 4);
    assert_eq!(nav_strict.device_memory_gb, 4.0);
    assert_eq!(nav_strict.screen.width, 1366);
    assert_eq!(nav_strict.screen.height, 768);
    assert_eq!(nav_strict.screen.device_pixel_ratio, 1.0);

    let gl_strict: WebGlSpoofProfile = defense.webgl_profile_for(
        "https://strict.test",
        "NVIDIA Corporation",
        "NVIDIA GeForce RTX 4090 Direct3D11 vs_5_0",
        32_768,
    );
    assert_eq!(gl_strict.unmasked_vendor, "Google Inc. (Nirvana)");
    assert_eq!(gl_strict.max_texture_size, 8_192);
    let mut px = vec![100u8; 64];
    assert!(gl_strict.perturb_read_pixels(&mut px, 4, 4) > 0);
}

#[test]
fn test_fingerprint_font_enumeration_allowlist_and_webfont_passthrough() {
    let salt = [0x33u8; 16];
    let mut std_filter =
        FontEnumerationFilter::derive(&salt, "https://fontprobe.test", FingerprintTier::Standard);
    std_filter.allow_document_webfont("CustomBrandDisplay");

    let probed = [
        "Arial",
        "Segoe UI",
        "Roboto",
        "CustomBrandDisplay",
        "AutoCAD_SHX_Unique_42",
        "MySecretPersonalFont",
    ];
    let allowed_std = std_filter.filter_font_list(&probed);
    assert_eq!(
        allowed_std,
        vec!["Arial", "Segoe UI", "Roboto", "CustomBrandDisplay"]
    );

    let mut strict_filter =
        FontEnumerationFilter::derive(&salt, "https://fontprobe.test", FingerprintTier::Strict);
    strict_filter.allow_document_webfont("CustomBrandDisplay");
    let allowed_strict = strict_filter.filter_font_list(&probed);
    assert_eq!(allowed_strict, vec!["Arial", "CustomBrandDisplay"]);

    let j1 = strict_filter.perturb_glyph_metric("Arial", 42.5);
    let j2 = strict_filter.perturb_glyph_metric("Arial", 42.5);
    assert_eq!(j1, j2);
    assert!((j1 - 42.5).abs() <= 0.02);
}

#[test]
fn test_privacy_shield_coordinator_end_to_end_pipeline() {
    let mut shield = PrivacyShieldCoordinator::new();
    let (net_cnt, cos_cnt) = shield.load_mixed_filter_list(
        r#"
||googletagmanager.com/gtm.js$script,redirect=googletagmanager_gtm.js
||ads.doubleclick.net^$third-party
||cloaked-telemetry.vendor.io^$third-party
||news.example.com^$csp=frame-ancestors 'self'
news.example.com##.sponsored-card
news.example.com##article:has-text(Sponsored):upward(1)
"#,
    );
    assert_eq!(net_cnt, 4);
    assert_eq!(cos_cnt, 2);

    let mut dns = InMemoryCnameResolver::new();
    dns.insert("metrics.news.example.com", "ingest.cloaked-telemetry.vendor.io", 120);

    // 1. Navigation with tracking params + CSP
    let nav = shield.evaluate_subresource(
        "https://news.example.com/story?id=77&utm_source=x&fbclid=fb123",
        "news.example.com",
        ResourceTypeMask(ResourceTypeMask::DOCUMENT),
        Some(&dns),
        1_000,
    );
    assert!(!nav.blocked);
    assert_eq!(nav.sanitized_url, "https://news.example.com/story?id=77");
    assert_eq!(nav.stripped_params, vec!["utm_source", "fbclid"]);
    assert_eq!(nav.csp_directives, vec!["frame-ancestors 'self'"]);

    // 2. GTM script served via surrogate
    let gtm = shield.evaluate_subresource(
        "https://www.googletagmanager.com/gtm.js?id=GTM-XYZ",
        "news.example.com",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        Some(&dns),
        1_000,
    );
    assert!(gtm.blocked);
    assert!(gtm.surrogate.is_some());

    // 3. CNAME-cloaked telemetry blocked via uncloaked target
    let cloaked = shield.evaluate_subresource(
        "https://metrics.news.example.com/ping",
        "news.example.com",
        ResourceTypeMask(ResourceTypeMask::XMLHTTPREQUEST),
        Some(&dns),
        1_000,
    );
    assert!(cloaked.blocked);
    assert_eq!(shield.telemetry.cname_cloaks_blocked, 1);
    assert_eq!(shield.telemetry.surrogates_served, 1);
    assert_eq!(shield.telemetry.tracking_params_stripped, 2);

    // 4. Cosmetic + procedural bundle
    let bundle = shield.cosmetic_bundle_for_page("https://news.example.com/story?id=77");
    assert_eq!(bundle.hiding_selectors, vec![".sponsored-card"]);
    assert_eq!(bundle.procedural_selectors.len(), 1);
}

#[test]
fn test_stress_50000_rules_compile_and_throughput_benchmark() {
    let mut list = String::with_capacity(50_000 * 48);
    // Generate 50,000 realistic rules (domain anchors, path patterns, exceptions, removeparam)
    for i in 0..40_000usize {
        list.push_str(&format!("||tracker-{i}.adnetwork.example^$script,third-party\n"));
    }
    for i in 0..5_000usize {
        list.push_str(&format!("*/ads/banner_{i}_*.js$script\n"));
    }
    for i in 0..3_000usize {
        list.push_str(&format!("@@||safe-{i}.adnetwork.example^$script\n"));
    }
    for i in 0..2_000usize {
        list.push_str(&format!("||param-{i}.example^$removeparam=trk_{i}\n"));
    }

    let t_compile_start = Instant::now();
    let mut engine = ShieldFilterEngine::new();
    let loaded = engine.load_filter_list(&list);
    let compile_elapsed = t_compile_start.elapsed();

    assert_eq!(loaded, 50_000);
    let stats = engine.stats();
    assert_eq!(stats.total_network_rules, 50_000);
    assert!(stats.bloom_memory_bytes > 0);

    let ps = engine.public_suffix_matcher().clone();

    // Accuracy checks across compiled partitions
    let hit_domain = ParsedUrlView::parse("https://cdn.tracker-39999.adnetwork.example/loader.js");
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &hit_domain,
                "publisher.org",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );

    let hit_path = ParsedUrlView::parse("https://assets.example.org/ads/banner_4210_top.js");
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &hit_path,
                "publisher.org",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );

    let hit_ex = ParsedUrlView::parse("https://safe-1234.adnetwork.example/sdk.js");
    let dec_ex = engine.evaluate_request(&RequestContext::build(
        &hit_ex,
        "publisher.org",
        ResourceTypeMask(ResourceTypeMask::SCRIPT),
        &ps,
    ));
    assert!(!dec_ex.blocked && dec_ex.exception);

    // Throughput benchmark: 50,000 URL evaluations across mixed hits and clean misses
    let mut queries = Vec::with_capacity(512);
    for i in 0..256usize {
        queries.push(ParsedUrlView::parse(&format!(
            "https://cdn.editorial-site-{i}.org/articles/2026/12/story-{i}.js"
        )));
    }
    for i in 0..256usize {
        queries.push(ParsedUrlView::parse(&format!(
            "https://sub.tracker-{}.adnetwork.example/pixel.js",
            i * 150
        )));
    }

    let t_eval_start = Instant::now();
    let mut blocked_count = 0usize;
    let total_evals = 50_000usize;
    for i in 0..total_evals {
        let q = &queries[i & 511];
        let ctx = RequestContext::build(
            q,
            "publisher.org",
            ResourceTypeMask(ResourceTypeMask::SCRIPT),
            &ps,
        );
        if engine.evaluate_request(&ctx).blocked {
            blocked_count += 1;
        }
    }
    let eval_elapsed = t_eval_start.elapsed();
    assert!(blocked_count > 20_000);
    assert!(
        compile_elapsed.as_secs_f64() < 5.0,
        "50K compile took too long: {compile_elapsed:?}"
    );
    assert!(
        eval_elapsed.as_secs_f64() < 5.0,
        "50K evaluations took too long: {eval_elapsed:?}"
    );
}

#[test]
fn test_filter_list_malformed_and_edge_case_resilience() {
    let mut engine = ShieldFilterEngine::new();
    let loaded = engine.load_filter_list(
        r#"
! Comment line
[Adblock Plus 2.0]

/unclosed[regex/$script
||valid-after-invalid.example^$script
"#,
    );
    assert_eq!(loaded, 1);

    let ps = engine.public_suffix_matcher().clone();
    let u = ParsedUrlView::parse("https://valid-after-invalid.example/a.js");
    assert!(
        engine
            .evaluate_request(&RequestContext::build(
                &u,
                "site.org",
                ResourceTypeMask(ResourceTypeMask::SCRIPT),
                &ps
            ))
            .blocked
    );

    assert!(ProceduralSelector::parse("div:min-text-length(not_a_number)").is_err());
    assert!(ProceduralSelector::parse("div:matches-css(missing_colon)").is_err());

    let toks = extract_url_tokens("https://www.example.com/a/b/tracking_pixel.js?foo=1&bar=2");
    assert!(!toks.is_empty());
}
