//! CSS UI 4 §5.2.2: an author's background or border on a control that can fall back to
//! a primitive look turns its native look off; check boxes and radios keep theirs.

use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;

fn appearance_none(html: &str, id: &str) -> bool {
    let dom = parse_html(html);
    let styles = compute_styles(&dom, &[]);
    let node = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect("element");
    styles.get_style(node).expect("style").appearance_none
}

#[test]
fn a_styled_background_or_border_turns_a_meter_and_a_button_plain() {
    let html = r#"<meter id=m style="background-color:white" value=0.5></meter><button id=b style="border-top-width:2px">x</button><progress id=p></progress>"#;
    assert!(appearance_none(html, "m"));
    assert!(appearance_none(html, "b"));
    assert!(!appearance_none(html, "p"), "an unstyled progress bar keeps its native look");
}

#[test]
fn check_boxes_keep_their_look_and_revert_does_not_count() {
    let html = r#"<input id=c type=checkbox style="background-color:red"><input id=t style="background-color:revert"><input id=u style="border-collapse:collapse">"#;
    assert!(!appearance_none(html, "c"));
    assert!(!appearance_none(html, "t"), "revert hands the value back to the browser");
    assert!(!appearance_none(html, "u"), "border-collapse is table layout, not a border");
}
