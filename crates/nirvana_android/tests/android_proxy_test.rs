//! Android's proxy setting (the Wi-Fi network's proxy, as the system properties give it)
//! becomes the engine's proxy.

use nirvana_engine::engine::android_proxy;

#[test]
fn system_properties_become_the_engine_proxy() {
    let p = android_proxy("proxy.school.edu", 3128, "localhost|*.intranet.local|10.0.0.1").unwrap();
    assert_eq!((p.host.as_str(), p.port), ("proxy.school.edu", 3128));
    assert_eq!(p.bypass, vec!["localhost", ".intranet.local", "10.0.0.1"]);
    assert!(nirvana_net::proxy::bypassed(&p.bypass, "wiki.intranet.local"));
    assert!(!nirvana_net::proxy::bypassed(&p.bypass, "youtube.com"));
    assert!(android_proxy("", 8080, "").is_none(), "no host: direct");
    assert!(android_proxy("proxy", 0, "").is_none());
    assert!(android_proxy("proxy", 70000, "").is_none());
}
