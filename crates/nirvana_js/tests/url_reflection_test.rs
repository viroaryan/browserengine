//! `a.href`, `img.src`, `script.src`, `link.href`: URL attributes read back as the URL
//! resolved against the document's base URL. They used to return the attribute as written,
//! so `/page` stayed `/page` and code that compares or opens `a.href` broke.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn page(html: &str, url: &str) -> JsRuntime {
    let mut rt = JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(html))));
    rt.set_url(url);
    rt
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("{code}: {e}")).trim_matches('"').to_string()
}

#[test]
fn relative_urls_resolve_against_the_document() {
    let mut rt = page(
        r#"<a id=a href="/docs/start?x=1#top">a</a><a id=b href="next.html">b</a>
           <img id=i src="../img/logo.png"><script id=s src="//cdn.example/app.js"></script>
           <a id=n>no href</a><a id=j href="javascript:void(0)">js</a><div id=d src="raw"></div>"#,
        "https://site.example/blog/post/",
    );
    let out = eval(
        &mut rt,
        "['a','b','i','s','n','j'].map(function (id) { var e = document.getElementById(id); return e.href || e.src || '(empty)'; }).join(' ')",
    );
    assert_eq!(
        out,
        "https://site.example/docs/start?x=1#top https://site.example/blog/post/next.html \
         https://site.example/blog/img/logo.png https://cdn.example/app.js (empty) javascript:void(0)"
    );
    // The attribute itself is unchanged, and elements without a URL attribute reflect it raw.
    assert_eq!(eval(&mut rt, "document.getElementById('a').getAttribute('href')"), "/docs/start?x=1#top");
    assert_eq!(eval(&mut rt, "document.getElementById('d').src"), "raw");
    assert_eq!(eval(&mut rt, "document.getElementById('a').pathname"), "/docs/start");
}

#[test]
fn a_base_element_changes_the_base() {
    let mut rt = page(
        r#"<html><head><base href="/v2/"></head><body><a id=a href="page">x</a></body></html>"#,
        "https://site.example/old/index.html",
    );
    assert_eq!(eval(&mut rt, "document.getElementById('a').href"), "https://site.example/v2/page");
    assert_eq!(eval(&mut rt, "document.querySelector('base').href"), "https://site.example/v2/");
}

#[test]
fn setting_href_writes_the_attribute() {
    let mut rt = page("<a id=a>x</a>", "https://site.example/a/b");
    assert_eq!(
        eval(&mut rt, "var a = document.getElementById('a'); a.href = 'c?q=1'; a.getAttribute('href') + ' ' + a.href"),
        "c?q=1 https://site.example/a/c?q=1"
    );
}
