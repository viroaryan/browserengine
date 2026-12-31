use nirvana_url::Url;

#[test]
fn test_url_display_and_as_str() {
    let url = Url::parse("https://example.com:8080/path/doc.html?query=1#frag").unwrap();
    assert_eq!(
        url.as_str(),
        "https://example.com:8080/path/doc.html?query=1#frag"
    );
    assert_eq!(
        format!("{}", url),
        "https://example.com:8080/path/doc.html?query=1#frag"
    );
}

#[test]
fn test_url_join_relative_paths() {
    let base = Url::parse("https://example.com/blog/article.html").unwrap();

    // Sibling relative path
    let sibling = base.join("style.css").unwrap();
    assert_eq!(sibling.as_str(), "https://example.com/blog/style.css");

    // Parent relative path
    let parent = base.join("../assets/main.css").unwrap();
    assert_eq!(parent.as_str(), "https://example.com/assets/main.css");

    // Root-relative path
    let root = base.join("/app.css").unwrap();
    assert_eq!(root.as_str(), "https://example.com/app.css");

    // Scheme-relative path
    let scheme_rel = base.join("//cdn.example.org/lib.js").unwrap();
    assert_eq!(scheme_rel.as_str(), "https://cdn.example.org/lib.js");

    // Absolute URL override
    let abs = base.join("http://other.com/index.html").unwrap();
    assert_eq!(abs.as_str(), "http://other.com/index.html");
}

#[test]
fn percent_encoded_dot_segments_resolve_like_dots() {
    // URL Standard §4.1: `%2e` is a dot in a path segment, in any case, so these name
    // the same resource as their plain-dot forms.
    let cases = [
        ("https://a.test/app/%2e%2e/x", "https://a.test/x"),
        ("https://a.test/app/%2E%2E/x", "https://a.test/x"),
        ("https://a.test/app/.%2e/x", "https://a.test/x"),
        ("https://a.test/app/%2e./x", "https://a.test/x"),
        ("https://a.test/app/%2e/x", "https://a.test/app/x"),
        ("https://a.test/app/%2e%2e", "https://a.test/"),
        ("https://a.test/app/%2e", "https://a.test/app/"),
    ];
    for (input, want) in cases {
        assert_eq!(Url::parse(input).unwrap().as_str(), want, "{input}");
    }
    let base = Url::parse("https://a.test/app/page").unwrap();
    assert_eq!(base.join("%2e%2e/admin").unwrap().as_str(), "https://a.test/admin");
    // Other escapes and segments that only contain dots stay as they are.
    assert_eq!(Url::parse("https://a.test/%2e%2e%2e/x").unwrap().as_str(), "https://a.test/%2e%2e%2e/x");
    assert_eq!(Url::parse("https://a.test/a%2eb/").unwrap().as_str(), "https://a.test/a%2eb/");
}
