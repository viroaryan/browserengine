//! `querySelector`, `querySelectorAll`, `matches` and `closest` use the CSS engine's own
//! selector parser and matcher. They used a separate string matcher that skipped
//! `:nth-child()` and friends (every element matched), had no `+` / `~` combinators, no
//! `|=` or `i` flag, and never threw for an invalid selector.

use nirvana_engine::engine::NirvanaEngine;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(
        r#"<html><body>
<ul id=l><li class=a>1</li><li>2</li><li class=a>3</li><li>4</li><li class=a lang=en-US>5</li></ul>
<div id=d><p data-x="ABC">x</p><span><em>e</em></span><input type=checkbox checked><a href="doc.PDF">a</a></div>
<form><input required><input></form>
</body></html>"#,
        None,
    );
    e
}

fn count(e: &mut NirvanaEngine, sel: &str) -> String {
    e.evaluate_js(&format!("try {{ String(document.querySelectorAll({sel:?}).length) }} catch (x) {{ 'throw ' + x.name }}"))
        .unwrap()
        .trim_matches('"')
        .to_string()
}

#[test]
fn structural_combinator_and_attribute_selectors_match_like_css() {
    let mut e = page();
    let cases = [
        ("li:nth-child(odd)", 3),
        ("li:nth-child(2n+1)", 3),
        ("li:nth-of-type(2)", 1),
        ("li:nth-last-child(1)", 1),
        ("li:nth-child(2 of .a)", 1),
        ("ul li:nth-child(-n+2)", 2),
        ("li:last-of-type", 1),
        ("li:only-of-type", 0),
        ("ul > li + li", 4),
        ("li ~ li.a", 2),
        ("p[data-x=abc i]", 1),
        ("p[data-x=abc]", 0),
        ("a[href$='.pdf' i]", 1),
        ("li[lang|=en]", 1),
        ("input:required", 1),
        ("input:optional", 2),
        ("div:has(> span)", 1),
        ("li:not(.a, :first-child)", 2),
        (":is(p, em)", 2),
        ("p::before", 0),
    ];
    for (sel, want) in cases {
        assert_eq!(count(&mut e, sel), want.to_string(), "{sel}");
    }
}

#[test]
fn an_invalid_selector_throws_syntax_error_everywhere() {
    let mut e = page();
    for sel in ["li[", "::", "a >", "", ":unknown-thing", "li:nth-child(x)"] {
        assert_eq!(count(&mut e, sel), "throw SyntaxError", "{sel:?}");
    }
    let r = e
        .evaluate_js(
            "var p = document.querySelector('p'); [\
             (function () { try { p.matches('a >'); return 'no'; } catch (x) { return x.name; } })(),\
             (function () { try { p.closest('['); return 'no'; } catch (x) { return x.name; } })(),\
             (function () { try { document.querySelector('<'); return 'no'; } catch (x) { return x.name; } })()\
             ].join()",
        )
        .unwrap();
    assert_eq!(r.trim_matches('"'), "SyntaxError,SyntaxError,SyntaxError");
}

#[test]
fn scope_matches_closest_and_element_query() {
    let mut e = page();
    let r = e
        .evaluate_js(
            "var ul = document.getElementById('l'); var em = document.querySelector('em'); [\
             ul.querySelectorAll(':scope > li.a').length,\
             ul.querySelector(':scope > li:nth-child(2)').textContent,\
             em.closest('div#d') === document.getElementById('d'),\
             em.closest('span:only-child') === null,\
             em.closest('span:nth-child(2)').tagName === 'SPAN',\
             ul.children[2].matches('li.a:nth-child(3)'),\
             ul.children[2].matches(':scope')\
             ].join()",
        )
        .unwrap();
    assert_eq!(r.trim_matches('"'), "3,2,true,true,true,true,true");
}
