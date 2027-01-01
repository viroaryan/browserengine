//! A `<textarea>` wraps what you type (`white-space: pre-wrap`) and keeps the caret in view.
//! Before the fix its value was painted as one line that ran off the right edge, and the
//! caret stayed on the first line.

use nirvana_engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;

const PAGE: &str = r#"<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1">
<style>body{margin:0} textarea{display:block;margin:20px;width:300px;height:60px;font:16px/20px sans-serif;padding:4px;border:1px solid}</style></head>
<body><textarea id="t"></textarea></body></html>"#;

/// A painted text run: (text, x, y).
type Run = (String, f32, f32);
/// The caret: (x, y, height).
type CaretRect = (f32, f32, f32);

/// The text runs and the caret after typing `typed`.
fn type_into(typed: &str) -> (Vec<Run>, Option<CaretRect>) {
    let mut e = NirvanaEngine::new(412, 400);
    e.load_html(PAGE, None);
    e.render();
    e.handle_click(100.0, 40.0);
    assert!(e.focused_element().is_some(), "the textarea takes focus");
    e.insert_text(typed);
    e.render();
    assert_eq!(e.panic_count(), 0);
    let list = e.display_list().expect("display list");
    let mut runs = Vec::new();
    let mut caret = None;
    for c in &list.commands {
        match c {
            DisplayCommand::Text { text, origin, .. } => runs.push((text.clone(), origin.x, origin.y)),
            DisplayCommand::Caret { rect, .. } => caret = Some((rect.x(), rect.y(), rect.height())),
            _ => {}
        }
    }
    (runs, caret)
}

#[test]
fn long_text_wraps_inside_the_box() {
    let (runs, caret) = type_into("Hello Priya, the build is ready. Can you check it on your phone today?");
    assert!(runs.len() >= 2, "expected the message on two or more lines, got {runs:?}");
    let ys: Vec<f32> = runs.iter().map(|r| r.2).collect();
    assert!(ys.windows(2).all(|w| (w[1] - w[0] - 20.0).abs() < 0.5), "lines are 20px apart: {ys:?}");
    assert!(runs.iter().all(|r| (r.1 - 25.0).abs() < 0.5), "each line starts at the content edge: {runs:?}");
    assert_eq!(runs.iter().map(|r| r.0.as_str()).collect::<String>(), "Hello Priya, the build is ready. Can you check it on your phone today?");
    let (_, cy, ch) = caret.expect("caret");
    assert!((cy - ys[ys.len() - 1]).abs() < 3.0 && (ch - 20.0).abs() < 0.5, "caret {caret:?} on the last line {ys:?}");
}

#[test]
fn newlines_start_new_lines_and_the_caret_stays_in_view() {
    let (runs, caret) = type_into("one\ntwo\nthree\nfour\nfive");
    // Five 20px lines in a 60px box: the text scrolls up so the caret's line shows, and
    // "one" goes out of view above the box.
    let texts: Vec<&str> = runs.iter().map(|r| r.0.as_str()).collect();
    assert!(texts.ends_with(&["three", "four", "five"]) && !texts.contains(&"one"), "{texts:?}");
    let (_, cy, ch) = caret.expect("caret");
    let content_top = 20.0 + 1.0 + 4.0;
    assert!(cy >= content_top - 0.5 && cy + ch <= content_top + 60.0 + 0.5, "caret {caret:?} outside the box");
    let five = runs.iter().find(|r| r.0 == "five").unwrap();
    assert!(five.2 < content_top + 60.0, "the last line {five:?} is in view");
}
