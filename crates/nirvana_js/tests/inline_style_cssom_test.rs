//! Inline style colors read back the way browsers serialize them, and style changes reach
//! `MutationObserver`s watching attributes.

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::JsRuntime;

fn page(html: &str) -> JsRuntime {
    JsRuntime::with_dom(Rc::new(RefCell::new(parse_html(html))))
}

#[test]
fn colors_read_back_in_rgb_form() {
    let mut rt = page(r#"<div id="b" style="color:#f2f3ff"></div>"#);
    let got = rt
        .eval(
            "const b = document.getElementById('b'); const out = [b.style.color];\n\
             b.style.color = '#252B3B'; out.push(b.style.color);\n\
             b.style.backgroundColor = 'hsla(0, 100%, 50%, .5)'; out.push(b.style.backgroundColor);\n\
             b.style.borderColor = 'red'; out.push(b.style.borderColor);\n\
             out.push(b.getAttribute('style')); out.join(' | ')",
        )
        .expect("eval");
    assert_eq!(
        got,
        "rgb(242, 243, 255) | rgb(37, 43, 59) | rgba(255, 0, 0, 0.5) | red | \
         color: rgb(37, 43, 59); background-color: rgba(255, 0, 0, 0.5); border-color: red;"
    );
}

#[test]
fn css_text_is_serialized_too() {
    let mut rt = page(r#"<div id="b"></div>"#);
    let got = rt
        .eval("const b = document.getElementById('b'); b.style.cssText = 'color:#000;width:3px'; b.style.cssText")
        .expect("eval");
    assert_eq!(got, "color: rgb(0, 0, 0); width: 3px;");
}

#[test]
fn style_changes_queue_attribute_mutation_records() {
    let mut rt = page(r#"<div id="b"></div>"#);
    rt.eval(
        "globalThis.seen = [];\n\
         const b = document.getElementById('b');\n\
         new MutationObserver((recs) => recs.forEach((r) => seen.push(r.type + ':' + r.attributeName)))\n\
           .observe(b, { attributes: true });\n\
         b.style.color = '#252B3B';\n\
         b.style.setProperty('width', '4px');\n\
         b.style.removeProperty('width');\n\
         b.style.color = '#252B3B';",
    )
    .expect("eval");
    // The last assignment changes nothing, so it queues nothing.
    assert_eq!(rt.eval("seen.join()").expect("eval"), "attributes:style,attributes:style,attributes:style");
}

#[test]
fn remove_property_returns_the_old_value() {
    let mut rt = page(r#"<div id="b" style="width: 4px"></div>"#);
    assert_eq!(rt.eval("document.getElementById('b').style.removeProperty('width')").expect("eval"), "4px");
}
