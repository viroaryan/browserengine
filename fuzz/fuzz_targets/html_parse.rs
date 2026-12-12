#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(html) = std::str::from_utf8(data) {
        let _ = nirvana_html::parse_html_with_limit(html, 10_000);
        let _ = nirvana_html::scan_preload_hints(html);
    }
});
