#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(css) = std::str::from_utf8(data) {
        let _ = nirvana_css::parse_css(css);
        let _ = nirvana_css::parse_inline_declarations(css);
    }
});
