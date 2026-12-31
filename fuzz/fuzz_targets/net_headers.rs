#![no_main]
use libfuzzer_sys::fuzz_target;

// Response header values a server controls (including the download headers).
fuzz_target!(|data: &[u8]| {
    let Ok(v) = std::str::from_utf8(data) else { return };
    use nirvana_net::{chrome_net_zstd as z, cookie, disk_cache, security, web_security as ws};
    let _ = cookie::parse_set_cookie(v, "example.com", "/");
    let _ = cookie::parse_cookie_date(v);
    let _ = disk_cache::parse_http_date(v);
    let _ = disk_cache::parse_vary_fields(Some(v));
    let _ = security::CspPolicy::parse(v);
    let _ = ws::CspPolicy3::parse(v, ws::CspDisposition::Enforce);
    let _ = ws::HstsHeader::parse(v);
    let _ = ws::parse_sri_metadata(v);
    let _ = z::parse_hsts_header(v);
    let _ = z::parse_accept_ch(v);
    let _ = nirvana_ipc::downloads::parse_content_disposition(v);
    let _ = nirvana_ipc::downloads::parse_content_range(v);
});
