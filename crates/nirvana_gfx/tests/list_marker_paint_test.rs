//! List markers and generated counters reach the display list: outside markers paint in
//! the margin before the item, inside markers flow with the text, `::marker` styles the
//! marker and `counter()` text fills `::before`.

use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_html::parse_html;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

/// Every text run as (text, x, color).
fn texts(html: &str, css: &str) -> Vec<(String, f32, Rgba)> {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).expect("layout");
    let list = build_display_list(&root, &style_tree, &dom);
    list.commands
        .iter()
        .filter_map(|c| match c {
            DisplayCommand::Text { text, origin, color, .. } => Some((text.clone(), origin.x, *color)),
            _ => None,
        })
        .collect()
}

fn find<'a>(runs: &'a [(String, f32, Rgba)], needle: &str) -> &'a (String, f32, Rgba) {
    runs.iter().find(|(t, ..)| t.contains(needle)).unwrap_or_else(|| panic!("no run with {needle:?} in {runs:?}"))
}

#[test]
fn ordered_list_markers_paint_left_of_their_items() {
    let runs = texts("<ol><li>Alpha</li><li>Beta</li><li>Gamma</li></ol>", "");
    for (marker, item) in [("1.", "Alpha"), ("2.", "Beta"), ("3.", "Gamma")] {
        let m = find(&runs, marker);
        let t = find(&runs, item);
        assert!(m.1 < t.1, "marker {marker} at {} should sit left of {item} at {}", m.1, t.1);
    }
}

#[test]
fn list_style_type_changes_the_marker_text() {
    let runs = texts(
        "<ol><li>One</li><li>Two</li><li>Three</li><li>Four</li></ol>",
        "ol { list-style-type: upper-roman }",
    );
    for marker in ["I.", "II.", "III.", "IV."] {
        find(&runs, marker);
    }
}

#[test]
fn list_style_none_paints_no_marker() {
    let runs = texts("<ul><li>Plain</li></ul>", "ul { list-style: none }");
    assert!(runs.iter().all(|(t, ..)| !t.contains('•')), "{runs:?}");
    find(&runs, "Plain");
}

#[test]
fn marker_pseudo_element_sets_the_marker_color_and_text() {
    let runs = texts(
        "<ol><li>Item</li></ol>",
        "li::marker { color: rgb(255, 0, 0); content: \"→ \" }",
    );
    let m = find(&runs, "→");
    assert_eq!(m.2, Rgba::new(255, 0, 0, 255));
    let item = find(&runs, "Item");
    assert_ne!(item.2, m.2, "the item text keeps its own color");
}

#[test]
fn inside_markers_flow_before_the_text() {
    let runs = texts("<ul style=\"list-style-position: inside\"><li>Inside</li></ul>", "");
    let m = find(&runs, "•");
    let t = find(&runs, "Inside");
    assert!(m.1 < t.1);
    // The marker sits inside the content box, not in the margin to its left.
    assert!(m.1 >= 30.0, "inside marker at {} should start in the item's content box", m.1);
}

#[test]
fn counters_in_before_content_paint() {
    let runs = texts(
        "<section><h2>A</h2><h2>B</h2></section>",
        "section { counter-reset: chap } h2 { counter-increment: chap }\
         h2::before { content: \"Chapter \" counter(chap, lower-alpha) \": \" }",
    );
    find(&runs, "Chapter a:");
    find(&runs, "Chapter b:");
}

#[test]
fn quotes_paint_around_q_elements() {
    let runs = texts("<p><q>hi <q>there</q></q></p>", "");
    let joined: String = runs.iter().map(|(t, ..)| t.as_str()).collect();
    assert!(joined.contains('“') && joined.contains('”'), "{joined}");
    assert!(joined.contains('‘') && joined.contains('’'), "{joined}");
}

/// Every text run as (text, baseline y), the baseline taken from the run's own font.
fn baselines(html: &str, css: &str) -> Vec<(String, f32)> {
    let dom = parse_html(html);
    let sheet = parse_css(css);
    let style_tree = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).expect("layout");
    let list = build_display_list(&root, &style_tree, &dom);
    list.commands
        .iter()
        .filter_map(|c| match c {
            DisplayCommand::Text { text, origin, font, font_size, .. } => {
                Some((text.clone(), origin.y + font.face.font.ascent(*font_size)))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn outside_markers_sit_on_the_first_line_baseline() {
    // CSS Lists 3 §3.1: with a tall line-height the marker used to be drawn from the
    // line's top, half a leading above its text.
    for css in [
        "li { font: 17px/1.6 sans-serif }",
        "li { font: 16px/40px sans-serif }",
        "ol { font-size: 13px; line-height: 2 } li::marker { font-size: 20px }",
    ] {
        let runs = baselines("<ol><li>Alpha</li></ol><ul><li>Beta</li></ul>", css);
        for (marker, item) in [("1.", "Alpha"), ("•", "Beta")] {
            let m = runs.iter().find(|(t, _)| t.contains(marker)).unwrap_or_else(|| panic!("no {marker} in {runs:?}"));
            let t = runs.iter().find(|(t, _)| t.contains(item)).unwrap();
            assert!((m.1 - t.1).abs() < 0.6, "{css}: marker {marker} baseline {} vs {item} {}", m.1, t.1);
        }
    }
}

#[test]
fn marker_follows_a_first_line_that_starts_inside_a_block() {
    let runs = baselines("<ul><li><p style='margin:0;line-height:48px'>Nested</p></li></ul>", "");
    let m = runs.iter().find(|(t, _)| t.contains('•')).unwrap();
    let t = runs.iter().find(|(t, _)| t.contains("Nested")).unwrap();
    assert!((m.1 - t.1).abs() < 0.6, "marker baseline {} vs text {}", m.1, t.1);
}
