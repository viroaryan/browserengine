//! Which tapped links open a new tab (`target`), as browsers decide.

use nirvana_engine::engine::NirvanaEngine;

fn opens_new_tab(html: &str, id: &str) -> bool {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(html, None);
    e.render();
    let r = e
        .evaluate_js(&format!("var r = document.getElementById('{id}').getBoundingClientRect(); (r.left + 3) + ',' + (r.top + r.height / 2)"))
        .unwrap();
    let (x, y) = r.split_once(',').unwrap();
    let hit = e.handle_click(x.parse().unwrap(), y.parse().unwrap()).expect("the link is hit");
    assert!(hit.href.is_some(), "the tap reports the link");
    e.link_opens_new_tab(hit.node_id)
}

#[test]
fn blank_and_named_targets_open_a_new_tab() {
    let links = "<a id=blank href='https://a.example/' target=_blank>a</a><br>\
<a id=named href='https://b.example/' target=results>b</a><br>\
<a id=self href='https://c.example/' target=_SELF>c</a><br>\
<a id=top href='https://d.example/' target=_top>d</a><br>\
<a id=plain href='https://e.example/'>e</a>";
    assert!(opens_new_tab(links, "blank"));
    assert!(opens_new_tab(links, "named"));
    assert!(!opens_new_tab(links, "self"));
    assert!(!opens_new_tab(links, "top"));
    assert!(!opens_new_tab(links, "plain"));
}

#[test]
fn base_target_applies_to_links_without_their_own() {
    let page = "<base target=_blank><a id=inherits href='https://a.example/'>a</a><br>\
<a id=own href='https://b.example/' target=_self>b</a>";
    assert!(opens_new_tab(page, "inherits"));
    assert!(!opens_new_tab(page, "own"));
}
