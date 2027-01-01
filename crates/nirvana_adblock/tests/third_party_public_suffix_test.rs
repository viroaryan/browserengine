//! Adblock's `$third-party` checks use the engine-wide Public Suffix List.
use nirvana_adblock::PublicSuffixMatcher;
use nirvana_adblock::cosmetic_rules::registrable_domain;

#[test]
fn third_party_follows_the_public_suffix_list() {
    // Before: the cosmetic rules' list had 15 suffixes and lacked github.io, so a script
    // on evil.github.io counted as first-party on alice.github.io.
    assert_ne!(registrable_domain("evil.github.io"), registrable_domain("alice.github.io"));
    let ps = PublicSuffixMatcher::new();
    assert!(ps.is_third_party("evil.github.io", "alice.github.io"));
    assert!(!ps.is_third_party("cdn.example.com.ng", "www.example.com.ng"));
    assert!(ps.is_third_party("a.example.com.ng", "b.other.com.ng"));
    assert_eq!(registrable_domain("static.foo.blogspot.com"), "foo.blogspot.com");
    assert_eq!(registrable_domain("x.y.example.co.uk"), "example.co.uk");
}
