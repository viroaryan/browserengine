//! Process isolation and extension host permissions use the engine-wide Public Suffix
//! List, so sites that share a hosting suffix get separate processes.
use nirvana_ipc::isolation::registrable_domain;

#[test]
fn hosted_sites_are_separate_sites() {
    // Before: the list lacked com.ng, web.app and blogspot.com, so every site under one of
    // them counted as the same site and shared a process.
    assert_ne!(registrable_domain("shop.com.ng"), registrable_domain("evil.com.ng"));
    assert_ne!(registrable_domain("alice.web.app"), registrable_domain("bob.web.app"));
    assert_eq!(registrable_domain("alice.github.io"), "alice.github.io");
    assert_ne!(registrable_domain("alice.github.io"), registrable_domain("bob.github.io"));
    assert_eq!(registrable_domain("www.example.com.ng"), "example.com.ng");
    assert_eq!(registrable_domain("a.b.example.co.uk"), "example.co.uk");
    assert_eq!(registrable_domain("localhost"), "localhost");
    assert_eq!(registrable_domain("[::1]"), "[::1]");
    assert_eq!(registrable_domain("10.0.0.1"), "10.0.0.1");
}
