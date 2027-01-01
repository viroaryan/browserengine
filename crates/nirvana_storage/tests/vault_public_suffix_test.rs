//! The password vault uses the engine-wide Public Suffix List, so a login saved for one
//! site under a shared suffix never fills on another, and an RP ID can't be a suffix.
use nirvana_storage::vault_fts_history::{OriginMatchQuality, OriginMatcher};

#[test]
fn logins_do_not_cross_a_private_suffix() {
    // Before: the vault's list lacked web.app, blogspot.com and com.ng, so a login saved
    // for one of those sites filled on every other site under the same suffix.
    assert_eq!(OriginMatcher::match_origins("https://alice.web.app", "https://bob.web.app/login"), None);
    assert_eq!(OriginMatcher::match_origins("https://alice.blogspot.com", "https://bob.blogspot.com/"), None);
    assert_eq!(OriginMatcher::match_origins("https://shop.com.ng", "https://evil.com.ng/"), None);
    assert_eq!(OriginMatcher::match_origins("https://alice.github.io", "https://bob.github.io/login"), None);
    assert_eq!(
        OriginMatcher::match_origins("https://accounts.example.co.in", "https://www.example.co.in/"),
        Some(OriginMatchQuality::SameRegistrableDomain)
    );
}

#[test]
fn rp_id_may_not_be_a_public_suffix() {
    // Before: only two-label suffixes were refused, so an RP ID of `com` covered every .com site.
    assert!(!OriginMatcher::rp_id_matches_host("com", "bank.com"));
    assert!(!OriginMatcher::rp_id_matches_host("github.io", "alice.github.io"));
    assert!(OriginMatcher::rp_id_matches_host("example.com", "login.example.com"));
    assert!(OriginMatcher::rp_id_matches_host("alice.github.io", "alice.github.io"));
}
