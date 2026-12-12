#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(raw) = std::str::from_utf8(data) {
        if let Ok(url) = nirvana_url::Url::parse(raw) {
            let _ = url.as_str();
            let _ = url.join("relative/path?x=1#frag");
        }
    }
});
