//! `@scope` (CSS Cascade 6 §2.5): scoped rules match only inside their scope, `:scope`
//! and `&` name the scope root, and the nearer root wins a tie.

use nirvana_css::parser::parse_css;
use nirvana_style::compute::compute_styles;

fn colors(html: &str, css: &str, ids: &[&str]) -> Vec<String> {
    let dom = nirvana_html::parse_html(html);
    let sheet = parse_css(css);
    let tree = compute_styles(&dom, &[&sheet]);
    ids.iter()
        .map(|id| {
            let n = dom.nodes().find(|&n| dom.get_attribute(n, "id") == Some(id)).expect(id);
            let c = tree.get_style(n).unwrap().color;
            format!("{},{},{}", c.r, c.g, c.b)
        })
        .collect()
}

const GREEN: &str = "0,128,0";
const BLACK: &str = "0,0,0";
const BLUE: &str = "0,0,255";

#[test]
fn scoped_rules_match_only_inside_the_root() {
    let got = colors(
        "<div class=card><p id=in>in</p></div><p id=out>out</p>",
        "@scope (.card) { p { color: green } }",
        &["in", "out"],
    );
    assert_eq!(got, [GREEN, BLACK]);
}

#[test]
fn the_limit_cuts_off_its_subtree() {
    let got = colors(
        "<div class=card><p id=a>a</p><div class=content><p id=b>b</p></div></div>",
        "@scope (.card) to (.content) { p { color: green } }",
        &["a", "b"],
    );
    assert_eq!(got, [GREEN, BLACK]);
}

#[test]
fn scope_and_ampersand_name_the_root() {
    let got = colors(
        "<div class=card id=root><p id=child>c</p><div><p id=deep>d</p></div></div>",
        "@scope (.card) { :scope { color: green } & > p { color: blue } }",
        &["root", "child", "deep"],
    );
    assert_eq!(got, [GREEN, BLUE, GREEN]);
}

#[test]
fn the_nearer_scope_wins_at_equal_specificity() {
    let got = colors(
        "<div class=light><div class=dark><p id=a>a</p></div></div>\
         <div class=dark><div class=light><p id=b>b</p></div></div>",
        "@scope (.dark) { p { color: blue } } @scope (.light) { p { color: green } }",
        &["a", "b"],
    );
    // Source order alone would make both green; the nearer root decides.
    assert_eq!(got, [BLUE, GREEN]);
}

#[test]
fn nested_scopes_need_both_roots() {
    let got = colors(
        "<div class=outer><div class=inner><p id=a>a</p></div></div><div class=inner><p id=b>b</p></div>",
        "@scope (.outer) { @scope (.inner) { p { color: green } } }",
        &["a", "b"],
    );
    assert_eq!(got, [GREEN, BLACK]);
}

#[test]
fn an_invalid_prelude_drops_the_rule() {
    let got = colors("<p id=a>a</p>", "@scope (.x) junk { p { color: green } }", &["a"]);
    assert_eq!(got, [BLACK]);
}

#[test]
fn unscoped_rules_keep_working_beside_scoped_ones() {
    let got = colors(
        "<div class=card><p id=a>a</p></div>",
        "p { color: blue } @scope (.card) { p { color: green } }",
        &["a"],
    );
    assert_eq!(got, [GREEN]);
}

#[test]
fn bare_declarations_style_the_root_with_no_specificity() {
    let got = colors(
        "<div class=card id=root><p id=p>p</p></div>",
        "@scope (.card) { color: green; p { color: blue } } div { color: black }",
        &["root", "p"],
    );
    // `div` (0,0,1) beats `:where(:scope)` (0,0,0).
    assert_eq!(got, [BLACK, BLUE]);
    let got = colors("<div class=card id=root>x</div>", "@scope (.card) { color: green; }", &["root"]);
    assert_eq!(got, [GREEN]);
}
