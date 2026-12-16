#![forbid(unsafe_code)]

use nirvana_net::search_engine::{
    build_google_custom_search_url, decode_base64_url, decode_bing_ck_u_param, decode_html_entities,
    evaluate_instant_math, evaluate_unit_conversion, extract_json_ld_from_html, is_safe_http_url,
    is_search_wall_or_empty, parse_google_custom_search_json, parse_json, parse_query_params,
    parse_xml_document, percent_decode, unwrap_tracking_url, url_encode, url_encode_plus,
    HtmlDocument, InstantAnswerKind, ParsedQueryOperators, SafeSearchLevel, SearchAttemptOutcome,
    SearchDispatcher, SearchError, SearchHeadersProfile, SearchProvider, SearchQuery, SearchRegion,
    SearchRequestBuilder, SearchResolutionStep, SearchResultCache, SearchTransport,
    SearchWallDetector, SerpHtmlRenderer, SerpParser, SerpRenderOptions, SerpRenderTheme,
    SpellingKind, TimeRangeFilter, TrackingWrapperKind, TransportResponse, WallDetectionResult,
    WallReason,
};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

type RecordedCall = (String, Vec<(String, String)>);

struct MockTransport {
    routes: HashMap<String, Result<TransportResponse, String>>,
    calls: Mutex<Vec<RecordedCall>>,
}

impl MockTransport {
    fn new() -> Self {
        Self {
            routes: HashMap::new(),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn insert(&mut self, prefix_or_exact: &str, resp: Result<TransportResponse, String>) {
        self.routes.insert(prefix_or_exact.to_string(), resp);
    }

    fn recorded_calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().expect("lock poisoned").clone()
    }
}

impl SearchTransport for MockTransport {
    fn send_get(
        &self,
        url: &str,
        headers: &[(String, String)],
        _timeout: Duration,
    ) -> Result<TransportResponse, String> {
        self.calls
            .lock()
            .expect("lock poisoned")
            .push((url.to_string(), headers.to_vec()));
        if let Some(res) = self.routes.get(url) {
            return res.clone();
        }
        for (pattern, res) in &self.routes {
            if url.contains(pattern) {
                return res.clone();
            }
        }
        Err(format!("unexpected URL in mock transport: {url}"))
    }
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

// ============================================================================
// 1. REQUEST BUILDER & CHROME MOBILE HEADER PROFILE TESTS (Tests 1-3)
// ============================================================================

#[test]
fn test_01_chrome_mobile_headers_present_for_all_providers() {
    let builder = SearchRequestBuilder::new(SearchHeadersProfile::chrome_mobile_android(134));
    for &provider in SearchProvider::all() {
        let q = SearchQuery::new(provider, "rust async runtime")
            .with_page(2)
            .with_region(SearchRegion::Us)
            .with_language("en-US")
            .with_safe_search(SafeSearchLevel::Strict)
            .with_time_range(TimeRangeFilter::PastWeek);

        let chain = builder.build_chain(&q).expect("chain should build");
        assert!(!chain.is_empty(), "{provider} chain must not be empty");
        for req in &chain {
            let ua = header_value(&req.headers, "user-agent").expect("User-Agent required");
            assert!(ua.contains("Android"), "{provider} UA must be Android: {ua}");
            assert!(ua.contains("Mobile"), "{provider} UA must be Mobile: {ua}");
            assert_eq!(header_value(&req.headers, "sec-ch-ua-mobile"), Some("?1"));
            assert_eq!(
                header_value(&req.headers, "sec-ch-ua-platform"),
                Some("\"Android\"")
            );
            assert!(header_value(&req.headers, "sec-ch-ua").is_some());
            assert!(header_value(&req.headers, "accept-language").is_some());
            assert!(header_value(&req.headers, "sec-fetch-mode").is_some());
        }
    }
}

#[test]
fn test_02_request_builder_rejects_empty_query_and_encodes_filters() {
    let builder = SearchRequestBuilder::default();
    let empty_q = SearchQuery::new(SearchProvider::Google, "   \t\n ");
    assert_eq!(builder.build_chain(&empty_q), Err(SearchError::EmptyQuery));

    let q = SearchQuery::new(SearchProvider::Google, "ownership lifetimes")
        .with_site("doc.rust-lang.org")
        .with_filetype("pdf")
        .with_page(3)
        .with_region(SearchRegion::India)
        .with_time_range(TimeRangeFilter::PastMonth);

    let chain = builder.build_chain(&q).expect("chain builds");
    assert_eq!(chain[0].step, SearchResolutionStep::GoogleDirect);
    assert!(chain[0].url.contains("https://www.google.com/search?"));
    assert!(chain[0].url.contains("site%3Adoc.rust-lang.org"));
    assert!(chain[0].url.contains("filetype%3Apdf"));
    assert!(chain[0].url.contains("start=20"));
    assert!(chain[0].url.contains("gl=in"));
    assert!(chain[0].url.contains("tbs=qdr%3Am"));

    assert_eq!(chain[1].step, SearchResolutionStep::GoogleMobileHtml);
    assert!(chain[1].url.contains("gbv=1"));

    assert_eq!(chain[2].step, SearchResolutionStep::StartpageSyndicated);
    assert!(chain[2].url.contains("https://www.startpage.com/sp/search?"));
}

#[test]
fn test_03_provider_identity_lookup_and_region_codes() {
    assert_eq!(SearchProvider::from_str_id("ddg"), Some(SearchProvider::DuckDuckGo));
    assert_eq!(SearchProvider::from_str_id("Google"), Some(SearchProvider::Google));
    assert_eq!(SearchProvider::from_str_id("brave-search"), Some(SearchProvider::Brave));
    assert_eq!(SearchProvider::from_host("www.google.co.in"), Some(SearchProvider::Google));
    assert_eq!(SearchProvider::from_host("lite.duckduckgo.com"), Some(SearchProvider::DuckDuckGo));
    assert_eq!(SearchProvider::from_host("search.brave.com"), Some(SearchProvider::Brave));
    assert_eq!(SearchRegion::India.google_gl().as_deref(), Some("in"));
    assert_eq!(SearchRegion::Uk.bing_cc().as_deref(), Some("GB"));
    assert_eq!(SearchRegion::Germany.ddg_kl(), "de-de");
}

// ============================================================================
// 2. STRICT GOOGLE != DUCKDUCKGO FALLBACK INVARIANT TESTS (Tests 4-7)
// ============================================================================

#[test]
fn test_04_google_chain_never_includes_duckduckgo_bing_brave_or_ecosia() {
    let google_chain = SearchProvider::Google.resolution_chain();
    assert_eq!(
        google_chain,
        &[
            SearchResolutionStep::GoogleDirect,
            SearchResolutionStep::GoogleMobileHtml,
            SearchResolutionStep::StartpageSyndicated,
        ]
    );
    for step in google_chain {
        assert_ne!(step.serving_provider(), SearchProvider::DuckDuckGo);
        assert_ne!(step.serving_provider(), SearchProvider::Bing);
        assert_ne!(step.serving_provider(), SearchProvider::Brave);
        assert_ne!(step.serving_provider(), SearchProvider::Ecosia);
    }

    assert!(SearchProvider::Google.permits_attribution(SearchProvider::Google));
    assert!(SearchProvider::Google.permits_attribution(SearchProvider::Startpage));
    assert!(!SearchProvider::Google.permits_attribution(SearchProvider::DuckDuckGo));
    assert!(!SearchProvider::Google.permits_attribution(SearchProvider::Bing));
    assert!(!SearchProvider::Brave.permits_attribution(SearchProvider::DuckDuckGo));
}

#[test]
fn test_05_dispatcher_google_direct_js_wall_falls_back_to_gbv1_mobile() {
    let dispatcher = SearchDispatcher::default();
    let query = SearchQuery::new(SearchProvider::Google, "nirvana browser engine");

    let mut mock = MockTransport::new();
    mock.insert(
        "igu=1",
        Ok(TransportResponse {
            status: 200,
            final_url: "https://www.google.com/search?q=nirvana".into(),
            body: "<html><head><title>Google</title></head><body><noscript>To continue please <a href=\"/httpservice/retry/enablejs\">enable JavaScript</a></noscript></body></html>".into(),
        }),
    );
    mock.insert(
        "gbv=1",
        Ok(TransportResponse {
            status: 200,
            final_url: "https://www.google.com/search?q=nirvana&gbv=1".into(),
            body: r#"<!doctype html><html><head><title>nirvana - Google Search</title></head><body>
                <div class="ZINbbc">
                    <div class="kCrYT"><a href="/url?q=https://example.org/nirvana&amp;sa=U"><div class="BNeawe vvjwJb">Nirvana Engine Docs</div><div class="BNeawe UPmit">example.org › nirvana</div></a></div>
                    <div class="kCrYT"><div class="BNeawe s3v9rd">Clean pure-Rust rendering engine architecture.</div></div>
                </div>
            </body></html>"#.into(),
        }),
    );

    let outcome = dispatcher.execute_with_transport(&query, &mock);
    match outcome {
        SearchAttemptOutcome::Success {
            document,
            rendered_html,
            attempts,
        } => {
            assert_eq!(document.requested_provider, SearchProvider::Google);
            assert_eq!(document.resolved_via, SearchResolutionStep::GoogleMobileHtml);
            assert_eq!(document.attribution_provider, SearchProvider::Google);
            assert_eq!(document.results.len(), 1);
            assert_eq!(document.results[0].url, "https://example.org/nirvana");
            assert_eq!(attempts.len(), 2);
            assert!(!attempts[0].succeeded);
            assert!(attempts[1].succeeded);
            assert!(rendered_html.contains("Google Search"));
        }
        other => panic!("expected Google gbv=1 success, got {other:?}"),
    }
}

#[test]
fn test_06_dispatcher_google_sorry_falls_back_to_startpage_syndicated_never_ddg() {
    let dispatcher = SearchDispatcher::default();
    let query = SearchQuery::new(SearchProvider::Google, "nirvana browser engine");

    let mut mock_sp = MockTransport::new();
    mock_sp.insert(
        "igu=1",
        Ok(TransportResponse {
            status: 429,
            final_url: "https://www.google.com/sorry/index".into(),
            body: "Our systems have detected unusual traffic".into(),
        }),
    );
    mock_sp.insert(
        "gbv=1",
        Ok(TransportResponse {
            status: 200,
            final_url: "https://www.google.com/sorry/index".into(),
            body: "<html><body><form id=\"captcha-form\">Our systems have detected unusual traffic</form></body></html>".into(),
        }),
    );
    mock_sp.insert(
        "startpage.com/sp/search",
        Ok(TransportResponse {
            status: 200,
            final_url: "https://www.startpage.com/sp/search".into(),
            body: r#"<html><head><title>Startpage</title></head><body>
                <div class="w-gl__result">
                    <a class="w-gl__result-title" href="https://rust-lang.org/"><h3>Rust Language</h3></a>
                    <a class="w-gl__result-url" href="https://rust-lang.org/">https://rust-lang.org/</a>
                    <p class="w-gl__description">Systems programming language.</p>
                </div>
            </body></html>"#.into(),
        }),
    );

    let sp_outcome = dispatcher.execute_with_transport(&query, &mock_sp);
    match sp_outcome {
        SearchAttemptOutcome::Success {
            document,
            rendered_html,
            ..
        } => {
            assert_eq!(document.requested_provider, SearchProvider::Google);
            assert_eq!(document.resolved_via, SearchResolutionStep::StartpageSyndicated);
            assert_eq!(document.attribution_provider, SearchProvider::Startpage);
            assert!(rendered_html.contains("Startpage (Google Index)"));
            assert!(!rendered_html.contains("DuckDuckGo Search"));
        }
        other => panic!("expected Startpage Google-syndicated fallback, got {other:?}"),
    }

    for (called_url, _) in mock_sp.recorded_calls() {
        assert!(!called_url.contains("duckduckgo.com"), "forbidden DDG call: {called_url}");
    }
}

#[test]
fn test_07_dispatcher_google_all_blocked_returns_unavailable_with_switcher() {
    let dispatcher = SearchDispatcher::default();
    let query = SearchQuery::new(SearchProvider::Google, "climate data");
    let mut mock = MockTransport::new();
    mock.insert("google.com", Err("TLS reset".into()));
    mock.insert(
        "startpage.com",
        Ok(TransportResponse {
            status: 403,
            final_url: "https://www.startpage.com/sp/search".into(),
            body: "Access denied".into(),
        }),
    );

    let outcome = dispatcher.execute_with_transport(&query, &mock);
    match outcome {
        SearchAttemptOutcome::EngineUnavailable {
            requested_provider,
            attempts,
            fallback_switcher_html,
            ..
        } => {
            assert_eq!(requested_provider, SearchProvider::Google);
            assert_eq!(attempts.len(), 3);
            assert!(fallback_switcher_html.contains("Google could not complete this search"));
            assert!(fallback_switcher_html.contains("Try Brave Search"));
            assert!(fallback_switcher_html.contains("Try DuckDuckGo"));
            assert!(fallback_switcher_html.contains("Try Bing"));
            assert!(!fallback_switcher_html.contains("DuckDuckGo Search"));
        }
        other => panic!("expected EngineUnavailable, got {other:?}"),
    }
}

// ============================================================================
// 3. TRACKING URL UNWRAPPING TESTS (Tests 8-11)
// ============================================================================

#[test]
fn test_08_unwraps_google_url_q_and_url_and_amp() {
    let g1 = unwrap_tracking_url(
        "/url?q=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2Fch01.html&sa=U&ved=2ah",
        SearchProvider::Google,
    )
    .expect("google /url?q= unwraps");
    assert_eq!(g1.url, "https://doc.rust-lang.org/book/ch01.html");
    assert_eq!(g1.wrapper_kind, TrackingWrapperKind::GoogleRedirect);
    assert!(!g1.is_ad_tracker);

    let g2 = unwrap_tracking_url(
        "https://www.google.com/url?url=https%3A%2F%2Fcrates.io%2Fcrates%2Ftokio",
        SearchProvider::Google,
    )
    .expect("google /url?url= unwraps");
    assert_eq!(g2.url, "https://crates.io/crates/tokio");

    let g_amp = unwrap_tracking_url(
        "https://www.google.com/amp/s/arstechnica.com/tech/2025/test/",
        SearchProvider::Google,
    )
    .expect("google AMP unwraps");
    assert_eq!(g_amp.url, "https://arstechnica.com/tech/2025/test/");
    assert!(g_amp.is_amp);
    assert_eq!(g_amp.wrapper_kind, TrackingWrapperKind::GoogleAmp);
}

#[test]
fn test_09_unwraps_bing_ck_a_base64url_links() {
    let bing_u = "a1aHR0cHM6Ly93d3cucnVzdC1sYW5nLm9yZy9sZWFybg";
    assert_eq!(
        decode_bing_ck_u_param(bing_u).as_deref(),
        Some("https://www.rust-lang.org/learn")
    );
    let b1 = unwrap_tracking_url(
        "https://www.bing.com/ck/a?!&&p=12345&u=a1aHR0cHM6Ly93d3cucnVzdC1sYW5nLm9yZy9sZWFybg&ntb=1",
        SearchProvider::Bing,
    )
    .expect("bing /ck/a unwraps");
    assert_eq!(b1.url, "https://www.rust-lang.org/learn");
    assert_eq!(b1.wrapper_kind, TrackingWrapperKind::BingClickBase64);
}

#[test]
fn test_10_unwraps_ddg_startpage_ecosia_and_protocol_relative() {
    let ddg = unwrap_tracking_url(
        "//duckduckgo.com/l/?uddg=https%3A%2F%2Fen.wikipedia.org%2Fwiki%2FRust_(programming_language)&rut=99",
        SearchProvider::DuckDuckGo,
    )
    .expect("ddg /l/?uddg= unwraps");
    assert_eq!(
        ddg.url,
        "https://en.wikipedia.org/wiki/Rust_(programming_language)"
    );
    assert_eq!(ddg.wrapper_kind, TrackingWrapperKind::DuckDuckGoRedirect);

    let sp = unwrap_tracking_url(
        "/do/asearch?u=https%3A%2F%2Fdocs.rs%2Fserde&q=serde",
        SearchProvider::Startpage,
    )
    .expect("startpage /do/asearch unwraps");
    assert_eq!(sp.url, "https://docs.rs/serde");
    assert_eq!(sp.wrapper_kind, TrackingWrapperKind::StartpageProxy);

    let eco = unwrap_tracking_url(
        "https://www.ecosia.org/r?u=https%3A%2F%2Fmozilla.org%2Fen-US%2F",
        SearchProvider::Ecosia,
    )
    .expect("ecosia /r?u= unwraps");
    assert_eq!(eco.url, "https://mozilla.org/en-US/");
    assert_eq!(eco.wrapper_kind, TrackingWrapperKind::EcosiaRedirect);

    let proto = unwrap_tracking_url("//example.org/docs/guide", SearchProvider::Brave)
        .expect("protocol-relative normalizes");
    assert_eq!(proto.url, "https://example.org/docs/guide");
    assert_eq!(proto.wrapper_kind, TrackingWrapperKind::ProtocolRelative);
}

#[test]
fn test_11_unwrapper_rejects_xss_ads_and_internal_paths() {
    assert!(unwrap_tracking_url("javascript:alert(1)", SearchProvider::Google).is_none());
    assert!(unwrap_tracking_url("data:text/html,<script>", SearchProvider::Bing).is_none());
    assert!(unwrap_tracking_url("vbscript:msgbox(1)", SearchProvider::Brave).is_none());
    assert!(unwrap_tracking_url("/search?q=next", SearchProvider::Google).is_none());
    assert!(unwrap_tracking_url("/y.js?ad_domain=spam.com", SearchProvider::DuckDuckGo).is_none());
    assert!(
        unwrap_tracking_url("/aclk?sa=l&adurl=https://ad.example/", SearchProvider::Google)
            .is_some_and(|u| u.is_ad_tracker)
    );
    assert!(unwrap_tracking_url("/aclk?sa=l", SearchProvider::Google).is_none());
}

// ============================================================================
// 4. PER-ENGINE DEDICATED SERP PARSER FIXTURES (Tests 12-19)
// ============================================================================

#[test]
fn test_12_parses_google_modern_serp_with_sitelinks_kp_news_spelling_and_ads_filtered() {
    let fixture = r##"<!doctype html><html><head><title>rust language - Google Search</title></head><body>
    <div id="result-stats">About 124,000,000 results (0.31 seconds)</div>
    <p class="gqLncc">Showing results for <a class="gL9Hy" href="/search?q=rust+programming">rust programming</a></p>
    <div id="tads">
        <div data-text-ad="1" class="uEierd"><a href="/aclk?sa=l&adurl=https://spam-ads.example/">Sponsored Ad</a></div>
    </div>
    <div class="xpdopen">
        <div class="yuRUbf"><a href="https://www.rust-lang.org/"><h3>Rust Overview</h3></a></div>
        <div class="IZ6rdc">Rust is a blazingly fast and memory-efficient systems programming language.</div>
    </div>
    <div class="MjjYud">
        <div class="tF2Cxc">
            <div class="yuRUbf">
                <a href="/url?q=https%3A%2F%2Fwww.rust-lang.org%2Flearn&amp;sa=U">
                    <h3 class="LC20lb">Learn Rust - Rust Programming Language</h3>
                    <cite class="tjvcx">https://www.rust-lang.org › learn</cite>
                </a>
            </div>
            <div class="VwiC3b"><span class="LEwnzc">Jan 12, 2025</span> — Official documentation, Rust Book, and Rustlings exercises.</div>
            <table class="jmjoTe"><tr>
                <td><a href="/url?q=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F">The Rust Book</a><div class="st">Comprehensive guide.</div></td>
                <td><a href="/url?q=https%3A%2F%2Fdoc.rust-lang.org%2Fstd%2F">Standard Library</a><div class="st">API reference.</div></td>
            </tr></table>
        </div>
    </div>
    <div class="g">
        <div class="yuRUbf">
            <a jsname="UWckNb" href="https://crates.io/">
                <h3 class="LC20lb">crates.io: Rust Package Registry</h3>
                <cite>https://crates.io</cite>
            </a>
        </div>
        <div class="VwiC3b">Community package registry for Rust crates &amp; libraries.</div>
    </div>
    <div class="kp-wholepage">
        <div data-attrid="title">Rust</div>
        <div data-attrid="subtitle">Programming language</div>
        <div data-attrid="description"><span>Rust is a general-purpose programming language emphasizing performance and type safety.</span></div>
        <div class="rVusze"><span class="w8qArf">Designed by:</span><span class="LrzXr">Graydon Hoare</span></div>
        <div class="rVusze"><span class="w8qArf">First appeared:</span><span class="LrzXr">2012</span></div>
    </div>
    <div class="SoaBEf">
        <a href="https://blog.rust-lang.org/2025/02/01/release.html">
            <div class="n0jPhd">Rust 1.85 Released</div>
            <div class="CEMjEf"><span>Rust Blog</span></div>
            <div class="OSrXXb"><span>2 days ago</span></div>
            <div class="GI74Re">Stabilizes async closures and edition 2024.</div>
        </a>
    </div>
    <a class="k8XOCe" href="/search?q=rust+tutorial">rust tutorial</a>
    <a class="k8XOCe" href="/search?q=rust+vs+cpp">rust vs cpp</a>
    </body></html>"##;

    let doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "rust languge",
        SearchResolutionStep::GoogleDirect,
        fixture,
    )
    .expect("google parse ok");

    assert_eq!(doc.attribution_provider, SearchProvider::Google);
    assert_eq!(doc.results.len(), 2);
    assert_eq!(doc.diagnostics.rejected_ads, 1);
    assert_eq!(doc.results[0].url, "https://www.rust-lang.org/learn");
    assert_eq!(doc.results[0].published_date.as_deref(), Some("Jan 12, 2025"));
    assert_eq!(doc.results[0].sitelinks.len(), 2);
    assert_eq!(doc.results[0].sitelinks[0].url, "https://doc.rust-lang.org/book/");
    assert_eq!(doc.results[1].url, "https://crates.io/");
    assert!(doc.results[1].snippet.contains("crates & libraries"));

    let kp = doc.knowledge_panel.expect("kp extracted");
    assert_eq!(kp.title, "Rust");
    assert_eq!(kp.subtitle.as_deref(), Some("Programming language"));
    assert_eq!(kp.facts.len(), 2);
    assert_eq!(kp.facts[0], ("Designed by".into(), "Graydon Hoare".into()));

    let ia = doc.instant_answer.expect("featured snippet extracted");
    assert_eq!(ia.kind, InstantAnswerKind::DirectAnswer);
    assert!(ia.value.contains("memory-efficient"));

    assert_eq!(doc.news_results.len(), 1);
    assert_eq!(doc.news_results[0].source, "Rust Blog");
    assert_eq!(
        doc.spelling_correction.as_ref().map(|s| s.corrected_query.as_str()),
        Some("rust programming")
    );
    assert_eq!(doc.related_queries, vec!["rust tutorial", "rust vs cpp"]);
}

#[test]
fn test_13_parses_google_calculator_weather_and_dictionary_widgets() {
    let calc_html = r#"<html><body><span class="vUGUtc">12 * 12 =</span><span id="cwos">144</span>
        <div class="g"><div class="yuRUbf"><a href="https://math.example/"><h3>Math</h3></a></div></div></body></html>"#;
    let calc_doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "12*12",
        SearchResolutionStep::GoogleDirect,
        calc_html,
    )
    .unwrap();
    let calc_ia = calc_doc.instant_answer.unwrap();
    assert_eq!(calc_ia.kind, InstantAnswerKind::Calculator);
    assert_eq!(calc_ia.value, "144");

    let weather_html = r#"<html><body><div id="wob_loc">Tokyo</div><span id="wob_tm">23</span><span id="wob_dc">Clear</span>
        <div class="g"><div class="yuRUbf"><a href="https://weather.example/"><h3>Tokyo Weather</h3></a></div></div></body></html>"#;
    let w_doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "tokyo weather",
        SearchResolutionStep::GoogleDirect,
        weather_html,
    )
    .unwrap();
    let w_ia = w_doc.instant_answer.unwrap();
    assert_eq!(w_ia.kind, InstantAnswerKind::Weather);
    assert_eq!(w_ia.title, "Tokyo");
    assert_eq!(w_ia.value, "23°");
    assert_eq!(w_ia.detail, "Clear");

    let dict_html = r#"<html><body><span data-dobid="hdw">ephemeral</span><div data-dobid="dfn">lasting for a very short time.</div>
        <div class="g"><div class="yuRUbf"><a href="https://dict.example/"><h3>Define ephemeral</h3></a></div></div></body></html>"#;
    let d_doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "define ephemeral",
        SearchResolutionStep::GoogleDirect,
        dict_html,
    )
    .unwrap();
    let d_ia = d_doc.instant_answer.unwrap();
    assert_eq!(d_ia.kind, InstantAnswerKind::Dictionary);
    assert_eq!(d_ia.title, "ephemeral");
    assert!(d_ia.value.contains("very short time"));
}

#[test]
fn test_14_parses_brave_html_infobox_and_sitelinks() {
    let brave_html = r#"<html><head><title>Brave Search</title></head><body>
    <div id="llm-summarizer"><div class="summary-text">WebGPU enables modern GPU compute on the web.</div></div>
    <aside id="infobox">
        <h2 class="infobox-title">WebGPU</h2>
        <div class="infobox-subtitle">W3C Specification</div>
        <p class="infobox-description">Next-generation graphics API for web browsers.</p>
        <div class="infobox-attr"><span class="attr-name">Standard:</span><span class="attr-value">W3C</span></div>
    </aside>
    <div id="results">
        <div class="snippet" data-type="ad"><span class="ad-badge">Ad</span><a href="https://ad.example/">Ad</a></div>
        <div class="snippet" data-type="web">
            <a class="heading-serpresult" href="https://www.w3.org/TR/webgpu/">
                <div class="snippet-title">WebGPU W3C Working Draft</div>
            </a>
            <cite class="snippet-url">w3.org › TR › webgpu</cite>
            <div class="snippet-description">Official W3C specification for WebGPU shaders and pipelines.</div>
            <div class="sitelinks"><a href="https://www.w3.org/TR/WGSL/">WGSL Spec</a></div>
        </div>
    </div>
    <div class="related-searches"><a href="/search?q=webgpu+rust">webgpu rust</a></div>
    </body></html>"#;

    let doc = SerpParser::parse_raw(
        SearchProvider::Brave,
        "webgpu",
        SearchResolutionStep::BraveDirectHtml,
        brave_html,
    )
    .unwrap();
    assert_eq!(doc.attribution_provider, SearchProvider::Brave);
    assert_eq!(doc.results.len(), 1);
    assert_eq!(doc.diagnostics.rejected_ads, 1);
    assert_eq!(doc.results[0].url, "https://www.w3.org/TR/webgpu/");
    assert_eq!(doc.results[0].sitelinks.len(), 1);
    assert_eq!(doc.knowledge_panel.as_ref().unwrap().title, "WebGPU");
    assert!(doc.instant_answer.as_ref().unwrap().value.contains("GPU compute"));
    assert_eq!(doc.related_queries, vec!["webgpu rust"]);
}

#[test]
fn test_15_parses_brave_embedded_hydration_json_and_suggest_api() {
    let brave_script_html = r#"<html><body><script>window.__DATA__ = {"results":[{"title":"Wgpu Crate","url":"https://wgpu.rs/","description":"Safe and portable graphics library"}]};</script></body></html>"#;
    let json_doc = SerpParser::parse_raw(
        SearchProvider::Brave,
        "wgpu",
        SearchResolutionStep::BraveAndroidHtml,
        brave_script_html,
    )
    .unwrap();
    assert_eq!(json_doc.results.len(), 1);
    assert_eq!(json_doc.results[0].url, "https://wgpu.rs/");

    let suggest_json = r#"["rust", [{"q":"rust programming"},{"title":"The Rust Book","url":"https://doc.rust-lang.org/book/","description":"Official guide"}]]"#;
    let sug_doc = SerpParser::parse_raw(
        SearchProvider::Brave,
        "rust",
        SearchResolutionStep::BraveSuggestApi,
        suggest_json,
    )
    .unwrap();
    assert_eq!(sug_doc.results.len(), 1);
    assert_eq!(sug_doc.related_queries, vec!["rust programming"]);
}

#[test]
fn test_16_parses_bing_html_with_ck_a_base64_and_entity_panel() {
    let bing_html = r#"<html><head><title>tokio - Search</title></head><body>
    <span class="sb_count">2,450,000 results</span>
    <ol id="b_results">
        <li class="b_ad"><h2><a href="https://www.bing.com/aclick?u=https://spam.example/">Buy Cloud</a></h2></li>
        <li class="b_ans"><div class="b_focusTextLarge">Tokio is an asynchronous runtime for Rust.</div></li>
        <li class="b_algo">
            <h2><a href="https://www.bing.com/ck/a?!&amp;&amp;p=xyz&amp;u=a1aHR0cHM6Ly90b2tpby5ycy90b2tpby90dXRvcmlhbA&amp;ntb=1">Tokio Tutorial</a></h2>
            <div class="b_attribution"><cite>https://tokio.rs/tokio/tutorial</cite></div>
            <div class="b_caption"><p>Learn async I/O, tasks, and channels in Rust.</p></div>
            <div class="b_deep"><a href="https://tokio.rs/tokio/topics/bridging">Bridging with Sync</a></div>
        </li>
    </ol>
    <ol id="b_context">
        <li class="b_entityTP">
            <div class="b_entityTitle">Tokio</div>
            <div class="b_entitySubTitle">Software library</div>
            <div class="b_factrow">License: MIT</div>
        </li>
    </ol>
    <div class="b_rs"><ul><li><a href="/search?q=tokio+vs+async-std">tokio vs async-std</a></li></ul></div>
    </body></html>"#;

    let doc = SerpParser::parse_raw(
        SearchProvider::Bing,
        "tokio",
        SearchResolutionStep::BingDirectHtml,
        bing_html,
    )
    .unwrap();
    assert_eq!(doc.attribution_provider, SearchProvider::Bing);
    assert_eq!(doc.results.len(), 1);
    assert_eq!(doc.diagnostics.rejected_ads, 1);
    assert_eq!(doc.results[0].url, "https://tokio.rs/tokio/tutorial");
    assert_eq!(doc.results[0].sitelinks.len(), 1);
    assert_eq!(
        doc.knowledge_panel.as_ref().unwrap().facts[0],
        ("License".into(), "MIT".into())
    );
    assert_eq!(doc.related_queries, vec!["tokio vs async-std"]);
}

#[test]
fn test_17_parses_bing_rss_xml_fallback_with_cdata() {
    let bing_rss = r#"<?xml version="1.0" encoding="utf-8"?>
    <rss version="2.0"><channel><title>Bing: serde</title>
        <item>
            <title><![CDATA[Serde Serialization Framework]]></title>
            <link>https://serde.rs/</link>
            <description><![CDATA[<b>Serde</b> is a framework for serializing Rust data structures.]]></description>
            <pubDate>Tue, 04 Feb 2025 10:00:00 GMT</pubDate>
        </item>
    </channel></rss>"#;

    let rss_doc = SerpParser::parse_raw(
        SearchProvider::Bing,
        "serde",
        SearchResolutionStep::BingRssXml,
        bing_rss,
    )
    .unwrap();
    assert_eq!(rss_doc.results.len(), 1);
    assert_eq!(rss_doc.results[0].title, "Serde Serialization Framework");
    assert_eq!(rss_doc.results[0].url, "https://serde.rs/");
    assert_eq!(
        rss_doc.results[0].snippet,
        "Serde is a framework for serializing Rust data structures."
    );
}

#[test]
fn test_18_parses_duckduckgo_html_and_lite_table_layouts() {
    let ddg_html = r##"<html><body>
    <div class="msg__didyoumean">Did you mean <a href="/html/?q=cargo+clippy">cargo clippy</a></div>
    <div class="zci-wrapper"><h1 class="zci__heading">Clippy</h1><div class="zci__result">A collection of lints to catch common mistakes in Rust.</div><a class="zci__more-at" href="https://github.com/rust-lang/rust-clippy">GitHub</a></div>
    <div class="result results_links result--ad"><span class="badge--ad">Ad</span><a class="result__a" href="//duckduckgo.com/y.js?ad=1">Ad Link</a></div>
    <div class="result results_links">
        <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fclippy%2F&amp;rut=1">Clippy Documentation</a>
        <a class="result__url" href="#">doc.rust-lang.org/clippy</a>
        <a class="result__snippet">Official Clippy lint index and usage guide.</a>
    </div>
    </body></html>"##;

    let ddg_doc = SerpParser::parse_raw(
        SearchProvider::DuckDuckGo,
        "cargo clipy",
        SearchResolutionStep::DuckDuckGoHtml,
        ddg_html,
    )
    .unwrap();
    assert_eq!(ddg_doc.results.len(), 1);
    assert_eq!(ddg_doc.diagnostics.rejected_ads, 1);
    assert_eq!(ddg_doc.results[0].url, "https://doc.rust-lang.org/clippy/");
    assert_eq!(ddg_doc.spelling_correction.unwrap().kind, SpellingKind::DidYouMean);
    assert_eq!(ddg_doc.instant_answer.unwrap().kind, InstantAnswerKind::WikiSummary);

    let ddg_lite = r#"<html><body><table>
        <tr><td>1. <a class="result-link" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fziglang.org%2F">Zig Programming Language</a></td></tr>
        <tr><td class="result-snippet">General-purpose programming language and toolchain.</td></tr>
        <tr><td><span class="link-text">ziglang.org</span></td></tr>
    </table></body></html>"#;
    let lite_doc = SerpParser::parse_raw(
        SearchProvider::DuckDuckGo,
        "zig",
        SearchResolutionStep::DuckDuckGoLite,
        ddg_lite,
    )
    .unwrap();
    assert_eq!(lite_doc.results.len(), 1);
    assert_eq!(lite_doc.results[0].url, "https://ziglang.org/");
    assert!(lite_doc.results[0].snippet.contains("toolchain"));
}

#[test]
fn test_19_parses_ecosia_html_and_next_data_and_startpage_kp() {
    let ecosia_html = r#"<html><body>
        <div data-test-id="mainline-result-ad"><span data-test-id="ad-badge">Ad</span><a href="https://ad.ecosia.org">Ad</a></div>
        <div data-test-id="mainline-result-web">
            <div class="result__title"><a data-test-id="result-link" href="https://www.ecosia.org/r?u=https%3A%2F%2Fwww.kernel.org%2F">The Linux Kernel Archives</a></div>
            <span class="result__url">kernel.org</span>
            <p class="result__snippet">Official Linux kernel source distribution.</p>
        </div>
        <section class="related-searches"><a href="/search?q=linux+6.12">linux 6.12</a></section>
    </body></html>"#;
    let eco_doc = SerpParser::parse_raw(
        SearchProvider::Ecosia,
        "linux kernel",
        SearchResolutionStep::EcosiaDirectHtml,
        ecosia_html,
    )
    .unwrap();
    assert_eq!(eco_doc.results.len(), 1);
    assert_eq!(eco_doc.diagnostics.rejected_ads, 1);
    assert_eq!(eco_doc.results[0].url, "https://www.kernel.org/");
    assert_eq!(eco_doc.related_queries, vec!["linux 6.12"]);

    let ecosia_next = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"props":{"results":[{"title":"Ubuntu","url":"https://ubuntu.com/","description":"Open source OS"}]}}</script></body></html>"#;
    let eco_next_doc = SerpParser::parse_raw(
        SearchProvider::Ecosia,
        "ubuntu",
        SearchResolutionStep::EcosiaMobileHtml,
        ecosia_next,
    )
    .unwrap();
    assert_eq!(eco_next_doc.results.len(), 1);
    assert_eq!(eco_next_doc.results[0].url, "https://ubuntu.com/");

    let sp_html = r#"<html><body>
        <section class="kp"><h2 class="kp-title">Linux</h2><div class="kp-subtitle">OS Kernel</div><p class="kp-description">Unix-like kernel.</p>
            <div class="kp-fact"><span class="kp-fact-label">Author:</span><span class="kp-fact-value">Linus Torvalds</span></div>
        </section>
        <div class="w-gl__result"><a class="w-gl__result-title" href="https://www.kernel.org/"><h3>Kernel.org</h3></a><p class="w-gl__description">Linux source.</p></div>
    </body></html>"#;
    let sp_doc = SerpParser::parse_raw(
        SearchProvider::Startpage,
        "linux",
        SearchResolutionStep::StartpageDirectHtml,
        sp_html,
    )
    .unwrap();
    assert_eq!(sp_doc.results.len(), 1);
    assert_eq!(sp_doc.knowledge_panel.unwrap().facts[0].1, "Linus Torvalds");
}

// ============================================================================
// 5. BOT-WALL DETECTION & ZERO FALSE POSITIVES (Tests 20-21)
// ============================================================================

#[test]
fn test_20_wall_detector_catches_http_captcha_js_and_anomaly_walls() {
    assert!(is_search_wall_or_empty(
        SearchProvider::Google,
        429,
        "https://www.google.com/search?q=rust",
        "<html>Too Many Requests</html>"
    ));

    let sorry = SearchWallDetector::detect(
        SearchProvider::Google,
        200,
        "https://www.google.com/sorry/index",
        "<html><head><title>Sorry...</title></head><body>Our systems have detected unusual traffic from your computer network.</body></html>",
    );
    assert_eq!(sorry, WallDetectionResult::Blocked(WallReason::GoogleSorryCaptcha));

    let js_shell = SearchWallDetector::detect(
        SearchProvider::Google,
        200,
        "https://www.google.com/search?q=rust",
        "<html><body><noscript>Please <a href=\"/httpservice/retry/enablejs\">enablejs</a></noscript></body></html>",
    );
    assert_eq!(js_shell, WallDetectionResult::Blocked(WallReason::GoogleJsChallenge));

    assert!(is_search_wall_or_empty(
        SearchProvider::DuckDuckGo,
        200,
        "https://html.duckduckgo.com/html/",
        "<html><body><div class=\"anomaly-modal\">Unfortunately, bots use DuckDuckGo too.</div></body></html>"
    ));

    assert!(is_search_wall_or_empty(
        SearchProvider::Bing,
        200,
        "https://www.bing.com/search?q=rust",
        "<html><head><title>One last step</title></head><body><div id=\"b_captcha\">Please solve the challenge</div></body></html>"
    ));

    assert!(is_search_wall_or_empty(
        SearchProvider::Brave,
        200,
        "https://search.brave.com/search",
        "<html><head><title>Just a moment...</title></head><body><form id=\"challenge-form\"></form></body></html>"
    ));
}

#[test]
fn test_21_wall_detector_no_false_positive_on_security_search_queries() {
    let real_serp_about_captcha = r#"<html><head><title>how to fix cloudflare captcha unusual traffic - Google Search</title></head><body>
        <div class="g">
            <div class="yuRUbf"><a href="/url?q=https://support.example.com/captcha"><h3>How to fix Cloudflare Just a moment captcha and Google unusual traffic</h3></a></div>
            <div class="VwiC3b">Explains why Our systems have detected unusual traffic appears and how Turnstile works.</div>
        </div>
    </body></html>"#;
    assert_eq!(
        SearchWallDetector::detect(
            SearchProvider::Google,
            200,
            "https://www.google.com/search?q=cloudflare+captcha",
            real_serp_about_captcha,
        ),
        WallDetectionResult::Clean
    );
}

// ============================================================================
// 6. MOBILE-BOUNDED 100VW RENDERER & XSS ESCAPING TESTS (Tests 22-23)
// ============================================================================

#[test]
fn test_22_renderer_enforces_100vw_mobile_lock_and_xss_escaping() {
    let html_fixture = r#"<html><body><div class="g"><div class="yuRUbf">
        <a href="/url?q=https://example.com/very/long/path/that/must/wrap/cleanly/on/mobile/viewports/without/horizontal/scroll">
            <h3>&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt; Guide</h3>
        </a></div>
        <div class="VwiC3b">SupercalifragilisticexpialidociousTokenWithoutSpaces_1234567890_ABCDEFGHIJKLMNOPQRSTUVWXYZ</div>
    </div></div></body></html>"#;

    let doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "<script>alert(1)</script>",
        SearchResolutionStep::GoogleDirect,
        html_fixture,
    )
    .unwrap();

    let renderer = SerpHtmlRenderer::new(SerpRenderOptions {
        theme: SerpRenderTheme::System,
        max_results: 10,
        show_switcher_on_success: true,
        show_diagnostics_footer: true,
        current_page: 2,
    });
    let rendered = renderer.render_serp(&doc);

    assert!(rendered.contains("width=device-width, initial-scale=1.0"));
    assert!(rendered.contains("box-sizing:border-box"));
    assert!(rendered.contains("max-width:100vw"));
    assert!(rendered.contains("overflow-x:hidden"));
    assert!(rendered.contains("overflow-wrap:anywhere"));
    assert!(rendered.contains("Google Search"));
    assert!(rendered.contains("Page 2"));
    assert!(rendered.contains("Previous"));
    assert!(rendered.contains("Next"));
    assert!(!rendered.contains("<script>alert"));
    assert!(rendered.contains("&lt;script&gt;alert"));
}

#[test]
fn test_23_renderer_dark_theme_and_syndicated_notice_banner() {
    let sp_html = r#"<html><body><div class="w-gl__result"><a class="w-gl__result-title" href="https://docs.rs/"><h3>Docs.rs</h3></a><p class="w-gl__description">Rust docs.</p></div></body></html>"#;
    let doc = SerpParser::parse_raw(
        SearchProvider::Google,
        "docs.rs",
        SearchResolutionStep::StartpageSyndicated,
        sp_html,
    )
    .unwrap();
    let renderer = SerpHtmlRenderer::new(SerpRenderOptions {
        theme: SerpRenderTheme::Dark,
        ..SerpRenderOptions::default()
    });
    let out = renderer.render_serp(&doc);
    assert!(out.contains("background:#111318"));
    assert!(out.contains("Startpage (Google Index)"));
    assert!(out.contains("verification wall"));
}

// ============================================================================
// 7. OPERATORS, INSTANT MATH/UNITS, JSON-LD, AND CACHE TESTS (Tests 24-25)
// ============================================================================

#[test]
fn test_24_query_operators_math_unit_conversion_and_json_ld() {
    let ops = ParsedQueryOperators::parse(
        "\"async traits\" rust site:doc.rust-lang.org filetype:html -deprecated intitle:guide",
    );
    assert_eq!(ops.exact_phrases, vec!["async traits"]);
    assert_eq!(ops.terms, vec!["rust"]);
    assert_eq!(ops.sites, vec!["doc.rust-lang.org"]);
    assert_eq!(ops.filetypes, vec!["html"]);
    assert_eq!(ops.excluded_terms, vec!["deprecated"]);
    assert_eq!(ops.intitle_terms, vec!["guide"]);
    assert!(ops.to_normalized_string().contains("site:doc.rust-lang.org"));

    assert_eq!(evaluate_instant_math("(2 + 3) * 4 ^ 2"), Some(80.0));
    assert_eq!(evaluate_instant_math("10 / 0"), None);
    assert_eq!(evaluate_instant_math("2025"), None);

    let (_, miles, unit) = evaluate_unit_conversion("10 km to miles").unwrap();
    assert!((miles - 6.2137119).abs() < 1e-4);
    assert_eq!(unit, "miles");

    let (_, f, t_unit) = evaluate_unit_conversion("100 c to f").unwrap();
    assert!((f - 212.0).abs() < 1e-6);
    assert_eq!(t_unit, "°F");

    let ld_html = HtmlDocument::parse(
        r#"<html><head><script type="application/ld+json">{
            "@context":"https://schema.org",
            "@type":"FAQPage",
            "mainEntity":[{
                "@type":"Question",
                "name":"What is <b>Nirvana</b>?",
                "acceptedAnswer":{"@type":"Answer","text":"A fast Rust browser engine.","url":"https://nirvana.example/faq"}
            }]
        }</script></head><body></body></html>"#,
    );
    let summary = extract_json_ld_from_html(&ld_html);
    assert_eq!(summary.faq_items.len(), 1);
    assert_eq!(summary.faq_items[0].question, "What is Nirvana?");
    assert_eq!(summary.faq_items[0].answer, "A fast Rust browser engine.");
}

#[test]
fn test_25_serp_session_cache_ttl_and_lru_eviction() {
    let mut cache = SearchResultCache::new(2, 5_000);
    let dispatcher = SearchDispatcher::default();
    let mut mock = MockTransport::new();
    mock.insert(
        "search.brave.com",
        Ok(TransportResponse {
            status: 200,
            final_url: "https://search.brave.com/search?q=rust".into(),
            body: r#"<html><body><div class="snippet" data-type="web"><a class="heading-serpresult" href="https://rust-lang.org/"><div class="snippet-title">Rust</div></a><div class="snippet-description">Safe systems language</div></div></body></html>"#.into(),
        }),
    );

    let q1 = SearchQuery::new(SearchProvider::Brave, "rust");
    assert!(dispatcher.execute_cached(&q1, &mock, &mut cache, 1_000).is_success());
    assert_eq!(mock.recorded_calls().len(), 1);

    // Hit within TTL
    assert!(dispatcher.execute_cached(&q1, &mock, &mut cache, 3_000).is_success());
    assert_eq!(mock.recorded_calls().len(), 1);
    assert_eq!(cache.stats().hits, 1);

    // Eviction by capacity
    let q2 = SearchQuery::new(SearchProvider::Brave, "zig");
    let q3 = SearchQuery::new(SearchProvider::Brave, "gleam");
    assert!(dispatcher.execute_cached(&q2, &mock, &mut cache, 3_500).is_success());
    assert!(dispatcher.execute_cached(&q3, &mock, &mut cache, 4_000).is_success());
    assert_eq!(cache.len(), 2);

    // Miss after TTL expiration
    assert!(dispatcher.execute_cached(&q3, &mock, &mut cache, 15_000).is_success());
    assert!(cache.stats().evictions >= 2);
}

// ============================================================================
// 8. HOSTILE / MALFORMED HTML, JSON, XML & CODEC FUZZING (Test 26)
// ============================================================================

#[test]
fn test_26_hostile_malformed_html_json_xml_and_codecs_never_panic() {
    let mut deep_html = String::new();
    for _ in 0..500 {
        deep_html.push_str("<div class='x'>");
    }
    deep_html.push_str("<a href='https://safe.example/deep'>Deep Link</a>");
    let parsed_deep = HtmlDocument::parse(&deep_html);
    assert!(parsed_deep.node_count() > 100);
    assert_eq!(parsed_deep.select("a[href]").len(), 1);

    let unterminated = HtmlDocument::parse("<!-- unterminated <script>broken</div");
    assert_eq!(unterminated.select("a").len(), 0);

    let hostile = "<!-- closed --><div id=unquoted attr='a' \0><a href=\"https://ok.example/\">&amp;&nbsp;&#9999999;&#xD800;&#128640;</a>";
    let doc = HtmlDocument::parse(hostile);
    assert_eq!(doc.select("a").len(), 1);

    let decoded = decode_html_entities("&euro;&mdash;&#x2603;&#99999999;&notanentity;");
    assert!(decoded.contains('€'));
    assert!(decoded.contains('—'));
    assert!(decoded.contains('☃'));
    assert!(decoded.contains('\u{FFFD}'));

    let deep_json = format!("{}{}", "[".repeat(120), "]".repeat(120));
    assert!(parse_json(&deep_json).is_err());

    assert!(parse_xml_document("").is_err());
    assert!(parse_xml_document("<<<unclosed><item><title>ok</title>").is_ok());

    assert!(decode_base64_url("!!!invalid!!!").is_none());
    assert!(!is_safe_http_url("http://localhost"));
    assert!(is_safe_http_url("https://example.org/path?x=1"));
    assert_eq!(percent_decode(&url_encode("a b/c?d=1")), "a b/c?d=1");
    assert_eq!(
        parse_query_params(&format!("q={}", url_encode_plus("hello world"))),
        vec![("q".to_string(), "hello world".to_string())]
    );
}

#[test]
fn google_custom_search_json_api_url_parser_and_dispatcher() {
    assert!(build_google_custom_search_url("", "key", "cx", 1).is_err());
    assert!(build_google_custom_search_url("rust", "", "cx", 1).is_err());
    let url = build_google_custom_search_url("rust browser", "AIzaKey123", "my_cx_id", 2)
        .expect("valid cse url");
    assert!(url.starts_with("https://www.googleapis.com/customsearch/v1?"));
    assert!(url.contains("start=11"));
    assert!(url.contains("cx=my_cx_id"));

    let sample_json = r#"{
        "searchInformation": { "formattedTotalResults": "14,200,000" },
        "spelling": { "correctedQuery": "rustlang" },
        "items": [
            {
                "title": "<b>Rust</b> Programming Language",
                "link": "https://www.rust-lang.org/",
                "displayLink": "www.rust-lang.org",
                "snippet": "A language empowering everyone to build reliable software."
            },
            {
                "title": "Bad localhost link",
                "link": "http://localhost/secret",
                "snippet": "must be filtered"
            }
        ]
    }"#;
    let doc = parse_google_custom_search_json("rust lang", sample_json).expect("parse cse json");
    assert_eq!(doc.attribution_provider, SearchProvider::Google);
    assert_eq!(doc.results.len(), 1);
    assert_eq!(doc.results[0].url, "https://www.rust-lang.org/");
    assert_eq!(doc.spelling_correction.as_ref().unwrap().corrected_query, "rustlang");

    let mut mock = MockTransport::new();
    mock.insert(
        "googleapis.com/customsearch/v1",
        Ok(TransportResponse {
            status: 200,
            final_url: url,
            body: sample_json.to_string(),
        }),
    );
    let dispatcher = SearchDispatcher::default();
    let outcome = dispatcher.execute_google_custom_search_with_transport(
        &SearchQuery::new(SearchProvider::Google, "rust browser"),
        "AIzaKey123",
        "my_cx_id",
        &mock,
    );
    assert!(outcome.is_success());
    assert!(outcome.html().contains("www.rust-lang.org"));
    assert!(outcome.html().contains("100vw"));

    let err_json = r#"{"error":{"code":400,"message":"API key not valid."}}"#;
    assert!(parse_google_custom_search_json("rust", err_json).is_err());

    let unreachable = SerpHtmlRenderer::default().render_unreachable_page(
        &SearchQuery::new(SearchProvider::Google, "rust"),
        &[],
        &SearchError::EmptySerp {
            provider: SearchProvider::Google,
            url: "https://www.google.com/search?q=rust".to_string(),
        },
    );
    assert!(unreachable.contains("data-nirvana-unavailable=\"1\""));
    assert!(unreachable.contains("nirvana-live://search?engine=google&amp;q=rust"));
}
