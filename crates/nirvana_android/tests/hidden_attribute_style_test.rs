//! `hidden` is a UA style rule (HTML §15.3.1): author CSS can override it, as in Chrome,
//! and `hidden="until-found"` keeps the element's box while its contents are hidden.

use nirvana_engine::engine::NirvanaEngine;

fn rect(e: &mut NirvanaEngine, id: &str) -> String {
    e.evaluate_js(&format!("(function(){{var r=document.getElementById('{id}').getBoundingClientRect(); return Math.round(r.top)+'/'+Math.round(r.height)}})()"))
        .unwrap()
        .trim_matches('"')
        .to_string()
}

#[test]
fn hidden_attribute_is_a_ua_rule() {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(
        r#"<html><head><style>body{margin:0} .shown{display:block} div{height:20px}</style></head><body>
        <div id="a" hidden>a</div>
        <div id="b" hidden class="shown">b</div>
        <div id="c" hidden="until-found" style="height:50px"><span id="cs">c</span></div>
        <div id="d">d</div></body></html>"#,
        None,
    );
    e.render();
    assert_eq!(rect(&mut e, "a"), "0/0", "plain hidden is display: none");
    assert_eq!(rect(&mut e, "b"), "0/20", "an author display rule overrides [hidden]");
    assert_eq!(rect(&mut e, "c"), "20/50", "until-found keeps its box");
    assert_eq!(rect(&mut e, "d"), "70/20");
    assert_eq!(
        e.evaluate_js("(function(){var n=document.elementFromPoint(5,25); return n && n.id})()").unwrap().trim_matches('"'),
        "c",
        "the until-found box itself is there, its contents are not"
    );
    e.evaluate_js("document.getElementById('c').hidden = false").unwrap();
    e.render();
    let shown = rect(&mut e, "cs");
    assert!(!shown.ends_with("/0"), "its contents show once it is revealed: {shown}");
}
