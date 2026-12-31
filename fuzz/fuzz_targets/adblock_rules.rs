#![no_main]
use libfuzzer_sys::fuzz_target;

// Filter lists are downloaded and can be user-supplied; matching runs on every request.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = nirvana_adblock::parser::parse_filter_list(text);
    let mut engine = nirvana_adblock::AdBlockEngine::new();
    engine.load_rules(text);
    for url in ["https://ads.example.com/banner.js?x=1", "https://cdn.site.org/a/b/c.png"] {
        if let Ok(u) = nirvana_url::Url::parse(url) {
            let _ = engine.should_block(&u, Some("https://news.example.org"), nirvana_adblock::ContentType(nirvana_adblock::ContentType::SCRIPT));
        }
    }
    let _ = engine.cosmetic_stylesheet(Some("https://news.example.org/story"));
});
