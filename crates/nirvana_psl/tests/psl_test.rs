//! The Public Suffix List's own test vectors (publicsuffix.org's tests.txt, the
//! checkPublicSuffix cases), plus the hosts the engine used to get wrong.
use nirvana_psl::{is_public_suffix, public_suffix, registrable_domain, same_site, site};

fn check(host: &str, want: Option<&str>) {
    assert_eq!(registrable_domain(host).as_deref(), want, "{host}");
}

#[test]
fn official_check_public_suffix_vectors() {
    // Mixed case and unlisted TLDs.
    check("COM", None);
    check("example.COM", Some("example.com"));
    check("WwW.example.COM", Some("example.com"));
    check("example", None);
    check("example.example", Some("example.example"));
    check("b.example.example", Some("example.example"));
    check("a.b.example.example", Some("example.example"));
    // One-level TLD.
    check("biz", None);
    check("domain.biz", Some("domain.biz"));
    check("b.domain.biz", Some("domain.biz"));
    check("a.b.domain.biz", Some("domain.biz"));
    // Two-level rules.
    check("com", None);
    check("example.com", Some("example.com"));
    check("b.example.com", Some("example.com"));
    check("a.b.example.com", Some("example.com"));
    check("uk.com", None);
    check("example.uk.com", Some("example.uk.com"));
    check("b.example.uk.com", Some("example.uk.com"));
    check("a.b.example.uk.com", Some("example.uk.com"));
    check("test.ac", Some("test.ac"));
    // TLD with only one wildcard rule.
    check("mm", None);
    check("c.mm", None);
    check("b.c.mm", Some("b.c.mm"));
    check("a.b.c.mm", Some("b.c.mm"));
    // Japan: normal, wildcard and exception rules together.
    check("jp", None);
    check("test.jp", Some("test.jp"));
    check("www.test.jp", Some("test.jp"));
    check("ac.jp", None);
    check("test.ac.jp", Some("test.ac.jp"));
    check("www.test.ac.jp", Some("test.ac.jp"));
    check("kyoto.jp", None);
    check("test.kyoto.jp", Some("test.kyoto.jp"));
    check("ide.kyoto.jp", None);
    check("b.ide.kyoto.jp", Some("b.ide.kyoto.jp"));
    check("a.b.ide.kyoto.jp", Some("b.ide.kyoto.jp"));
    check("c.kobe.jp", None);
    check("b.c.kobe.jp", Some("b.c.kobe.jp"));
    check("a.b.c.kobe.jp", Some("b.c.kobe.jp"));
    check("city.kobe.jp", Some("city.kobe.jp"));
    check("www.city.kobe.jp", Some("city.kobe.jp"));
    // TLD with a wildcard rule and exceptions.
    check("ck", None);
    check("test.ck", None);
    check("b.test.ck", Some("b.test.ck"));
    check("a.b.test.ck", Some("b.test.ck"));
    check("www.ck", Some("www.ck"));
    check("www.www.ck", Some("www.ck"));
    // US K12.
    check("us", None);
    check("test.us", Some("test.us"));
    check("www.test.us", Some("test.us"));
    check("ak.us", None);
    check("test.ak.us", Some("test.ak.us"));
    check("www.test.ak.us", Some("test.ak.us"));
    check("k12.ak.us", None);
    check("test.k12.ak.us", Some("test.k12.ak.us"));
    check("www.test.k12.ak.us", Some("test.k12.ak.us"));
    // IDN rules are in Unicode.
    check("食狮.com.cn", Some("食狮.com.cn"));
    check("食狮.公司.cn", Some("食狮.公司.cn"));
    check("www.食狮.公司.cn", Some("食狮.公司.cn"));
    check("shishi.公司.cn", Some("shishi.公司.cn"));
    check("公司.cn", None);
    check("食狮.中国", Some("食狮.中国"));
    check("中国", None);
    // Empty labels and addresses.
    check("", None);
    check(".com", None);
    check("a..com", None);
    check("127.0.0.1", None);
    check("[::1]", None);
}

#[test]
fn private_suffixes_separate_their_users() {
    assert_eq!(registrable_domain("alice.github.io").as_deref(), Some("alice.github.io"));
    assert!(!same_site("alice.github.io", "bob.github.io"));
    assert!(!same_site("a.vercel.app", "b.vercel.app"));
    assert!(same_site("www.bbc.co.uk", "news.bbc.co.uk"));
    assert!(!same_site("a.co.uk", "b.co.uk"));
    assert!(is_public_suffix("github.io"));
    assert!(is_public_suffix("co.uk"));
    assert!(!is_public_suffix("bbc.co.uk"));
    assert!(!is_public_suffix("192.168.0.1"));
    assert_eq!(public_suffix("www.bbc.co.uk").as_deref(), Some("co.uk"));
    assert_eq!(nirvana_psl::registrable_domain_in("alice.github.io", false).as_deref(), Some("github.io"));
}

#[test]
fn site_falls_back_to_the_host() {
    assert_eq!(site("LocalHost."), "localhost");
    assert_eq!(site("10.0.0.2"), "10.0.0.2");
    assert_eq!(site("[::1]"), "::1");
    assert_eq!(site("github.io"), "github.io");
    assert_eq!(site("M.Example.co.in"), "example.co.in");
}
