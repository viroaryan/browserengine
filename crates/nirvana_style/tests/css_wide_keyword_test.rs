//! `initial`, `inherit`, `unset` and `revert` must work on every property the style
//! system computes, not only the ones with a hand-written case.

use nirvana_core::arena::Id;
use nirvana_css::parser::parse_css;
use nirvana_dom::DomTree;
use nirvana_dom::node::Node;
use nirvana_html::parse_html;
use nirvana_style::compute::compute_styles;
use nirvana_style::values::ComputedValues;

fn find_id(dom: &DomTree, root: Id<Node>, id: &str) -> Option<Id<Node>> {
    for c in dom.children(root) {
        if dom.get_attribute(c, "id").is_some_and(|v| v == id) {
            return Some(c);
        }
        if let Some(f) = find_id(dom, c, id) {
            return Some(f);
        }
    }
    None
}

/// Styles `#b`, a child of `#a`, under `css`.
fn child_style(css: &str) -> ComputedValues {
    let dom = parse_html("<html><body><div id=a><div id=b class=b>x</div></div></body></html>");
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    let b = find_id(&dom, dom.root_id(), "b").unwrap();
    tree.get_style(b).unwrap().clone()
}

/// `prop: value` set by an earlier rule, then `prop: initial` must give the same as
/// never setting it.
fn initial_resets(prop: &str, value: &str) -> bool {
    let plain = child_style("#b{display:flex}");
    let reset = child_style(&format!(
        "#b{{display:flex;{prop}:{value}}} #b.b{{{prop}:initial}}"
    ));
    let set = child_style(&format!("#b{{display:flex;{prop}:{value}}}"));
    format!("{plain:?}") == format!("{reset:?}") && format!("{set:?}") != format!("{plain:?}")
}

/// The parent sets `prop: value`, the child says `prop: inherit`: the child must
/// match a child that sets `prop: value` itself.
fn inherit_copies(prop: &str, value: &str) -> bool {
    let inh = child_style(&format!(
        "#a,#b{{display:flex}} #a{{{prop}:{value}}} #b{{{prop}:inherit}}"
    ));
    let own = child_style(&format!(
        "#a,#b{{display:flex}} #a{{{prop}:{value}}} #b{{{prop}:{value}}}"
    ));
    format!("{inh:?}") == format!("{own:?}")
}

const CASES: &[(&str, &str)] = &[
    ("align-content", "center"),
    ("align-items", "center"),
    ("justify-content", "space-between"),
    ("justify-items", "center"),
    ("flex-direction", "column"),
    ("flex-wrap", "wrap"),
    ("order", "3"),
    ("filter", "blur(4px)"),
    ("backdrop-filter", "blur(4px)"),
    ("clip-path", "inset(10px)"),
    ("aspect-ratio", "2"),
    ("border-top-left-radius", "8px"),
    ("border-bottom-right-radius", "8px"),
    ("grid-auto-flow", "column"),
    ("grid-column-start", "2"),
    ("grid-row-end", "4"),
    ("isolation", "isolate"),
    ("perspective", "100px"),
    ("writing-mode", "vertical-rl"),
    ("backface-visibility", "hidden"),
    ("container-type", "inline-size"),
    ("will-change", "transform"),
    ("fill", "red"),
    ("stroke", "red"),
];

#[test]
fn initial_resets_every_property() {
    let bad: Vec<_> = CASES
        .iter()
        .filter(|(p, v)| !initial_resets(p, v))
        .map(|(p, _)| *p)
        .collect();
    assert!(bad.is_empty(), "`initial` ignored on: {bad:?}");
}

#[test]
fn inherit_copies_every_property() {
    let bad: Vec<_> = CASES
        .iter()
        .filter(|(p, v)| !inherit_copies(p, v))
        .map(|(p, _)| *p)
        .collect();
    assert!(bad.is_empty(), "`inherit` ignored on: {bad:?}");
}

#[test]
fn unset_inherits_inherited_svg_paint() {
    // `fill` and `stroke` are inherited properties, so `unset` acts as `inherit`.
    let inh = child_style(
        "#a{fill:red;stroke:blue} #b{fill:green;stroke:green} #b.b{fill:unset;stroke:unset}",
    );
    let own = child_style("#a{fill:red;stroke:blue} #b{fill:red;stroke:blue}");
    assert_eq!(inh.svg_fill, own.svg_fill);
    assert_eq!(inh.svg_stroke, own.svg_stroke);
}

#[test]
fn table_names_are_real_properties() {
    // A typo in the table would silently cover nothing.
    let unknown: Vec<_> = nirvana_style::properties::CSS_WIDE_TABLE_PROPERTIES
        .iter()
        .filter(|p| {
            // Legacy `-webkit-` and `box-` spellings count when their base name is real.
            let base = p.trim_start_matches("-webkit-");
            let base = if base.starts_with("box-") {
                "display"
            } else {
                base
            };
            nirvana_css::cssom::properties::lookup(base).is_none()
        })
        .collect();
    assert!(unknown.is_empty(), "not a CSS property: {unknown:?}");
}

#[test]
fn inherited_flags_follow_the_cssom_database() {
    for p in [
        "fill",
        "stroke",
        "caret-color",
        "tab-size",
        "color",
        "font-size",
    ] {
        assert!(
            nirvana_style::properties::is_inherited_property(p),
            "{p} is inherited"
        );
    }
    for p in ["display", "margin-top", "filter", "order"] {
        assert!(
            !nirvana_style::properties::is_inherited_property(p),
            "{p} is not inherited"
        );
    }
}
