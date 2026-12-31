//! CSS `word-spacing` widens the space between words (it used to be computed and ignored).

use nirvana_core::geometry::Size;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

/// (text, x, width) of every text run in the tree, in order.
fn runs(b: &LayoutBox, out: &mut Vec<(String, f32, f32)>) {
    for r in &b.text_runs {
        out.push((r.text.clone(), r.rect.x(), r.rect.width()));
    }
    for c in &b.children {
        runs(c, out);
    }
}

fn layout_runs(html: &str, width: f32) -> Vec<(String, f32, f32)> {
    let dom = parse_html(html);
    let styles = compute_styles(&dom, &[]);
    let root = layout_document(&dom, &styles, Size::new(width, 600.0)).expect("layout");
    let mut out = Vec::new();
    runs(&root, &mut out);
    out
}

/// The gaps between consecutive runs: where each run starts minus where the one before ends.
fn gaps(runs: &[(String, f32, f32)]) -> Vec<f32> {
    runs.windows(2).map(|w| w[1].1 - (w[0].1 + w[0].2)).collect()
}

#[test]
fn word_spacing_moves_the_next_word_right() {
    let spaced = layout_runs("<p style='margin:0;font-size:16px;word-spacing:30px'>alpha beta gamma</p>", 800.0);
    let texts: Vec<&str> = spaced.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(texts, ["alpha ", "beta ", "gamma"]);
    for g in gaps(&spaced) {
        assert!((g - 30.0).abs() < 0.01, "gap {g}: {spaced:?}");
    }
    // Without word-spacing the line stays one run.
    let base = layout_runs("<p style='margin:0;font-size:16px'>alpha beta gamma</p>", 800.0);
    assert_eq!(base.len(), 1, "{base:?}");
    let total = |r: &[(String, f32, f32)]| r.last().map(|l| l.1 + l.2).unwrap() - r[0].1;
    assert!((total(&spaced) - total(&base) - 60.0).abs() < 0.5);
}

#[test]
fn negative_and_normal_word_spacing() {
    let tight = layout_runs("<p style='margin:0;word-spacing:-2px'>one two</p>", 800.0);
    assert_eq!(gaps(&tight).len(), 1, "{tight:?}");
    assert!((gaps(&tight)[0] + 2.0).abs() < 0.01, "{tight:?}");
    let normal = layout_runs(
        "<div style='word-spacing:12px'><p style='margin:0;word-spacing:normal'>one two</p></div>",
        800.0,
    );
    assert_eq!(normal.len(), 1, "normal resets the inherited value: {normal:?}");
}

#[test]
fn word_spacing_counts_when_wrapping() {
    // Each word is ~40px; with 100px of extra space per gap, only one word fits per 150px line.
    let spaced = layout_runs("<p style='margin:0;font-size:16px;word-spacing:100px'>aaaa bbbb cccc</p>", 150.0);
    let words: Vec<&str> = spaced.iter().map(|(t, _, _)| t.trim()).filter(|t| !t.is_empty()).collect();
    assert_eq!(words, ["aaaa", "bbbb", "cccc"], "{spaced:?}");
    let xs: Vec<f32> = spaced.iter().filter(|(t, _, _)| !t.trim().is_empty()).map(|r| r.1).collect();
    assert!(xs.iter().all(|&x| (x - xs[0]).abs() < 0.5), "every word starts its own line: {spaced:?}");
}

#[test]
fn word_spacing_is_inherited_and_applies_between_inline_boxes() {
    let base = layout_runs("<p style='margin:0'><b>one</b> <i>two</i></p>", 800.0);
    let spaced = layout_runs("<div style='word-spacing:20px'><p style='margin:0'><b>one</b> <i>two</i></p></div>", 800.0);
    let two = |r: &[(String, f32, f32)]| r.iter().find(|t| t.0.contains("two")).unwrap().1;
    assert!((two(&spaced) - two(&base) - 20.0).abs() < 0.01, "{base:?} {spaced:?}");
}
