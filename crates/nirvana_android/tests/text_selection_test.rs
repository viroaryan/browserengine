//! Long press on a page's text selects the word under the finger, the handles stretch it,
//! Select all takes the whole page, and Copy gets the text as a reader sees it. The page
//! sees the selection through its own `getSelection()` and `selectionchange`.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:10px;font:20px sans-serif;background:#fff">
<script>var changes = 0; document.addEventListener('selectionchange', function () { changes++; });</script>
<style>.x { color: #123 }</style>
<p id="en">The quick brown fox jumps over the lazy dog.</p>
<p id="hi">नमस्ते दुनिया, कैसे हो</p>
<p id="it">It's <b>bold</b> text.</p>
<div style="height:200px"></div>
</body>"#;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(500, 700);
    e.load_html(PAGE, None);
    e.render();
    e
}

/// The screen point in the middle of `word` inside element `id`.
fn point_of(e: &mut NirvanaEngine, id: &str, word: &str) -> (f32, f32) {
    let js = format!(
        "(function(){{var t=document.getElementById('{id}').firstChild,i=t.data.indexOf('{word}'),r=document.createRange();r.setStart(t,i);r.setEnd(t,i+{n});var b=r.getBoundingClientRect();return (b.left+b.width/2)+','+(b.top+b.height/2);}})()",
        n = word.chars().count()
    );
    let v = e.evaluate_js(&js).unwrap();
    let (x, y) = v.trim_matches('"').split_once(',').unwrap();
    let s = e.render_scale();
    (x.parse::<f32>().unwrap() * s, y.parse::<f32>().unwrap() * s)
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn a_long_press_selects_the_word_and_the_page_sees_it() {
    let mut e = page();
    let (x, y) = point_of(&mut e, "en", "quick");
    assert!(e.select_word_at(x, y));
    assert_eq!(e.selected_text().as_deref(), Some("quick"));
    assert_eq!(js(&mut e, "getSelection().toString()"), "quick");
    e.step_timers(10);
    assert_eq!(js(&mut e, "String(changes > 0)"), "true", "selectionchange fired");
    e.render();
    let blue = e.pixels().chunks(4).filter(|c| c[..3] == [181, 213, 255]).count();
    assert!(blue > 100, "the word is painted selected: {blue}");
    let handles = e.selection_handles().expect("handles for the selection");
    assert!(handles.starts_with("{\"start\":["), "{handles}");

    // Hindi: the whole word with its vowel signs and virama.
    let (x, y) = point_of(&mut e, "hi", "नमस्ते");
    assert!(e.select_word_at(x, y));
    assert_eq!(e.selected_text().as_deref(), Some("नमस्ते"));
    // An apostrophe inside a word belongs to it.
    let (x, y) = point_of(&mut e, "it", "It");
    assert!(e.select_word_at(x, y));
    assert_eq!(e.selected_text().as_deref(), Some("It's"));
}

#[test]
fn a_long_press_off_the_text_selects_nothing() {
    let mut e = page();
    let s = e.render_scale();
    assert!(!e.select_word_at(450.0 * s / 1.0, 400.0 * s));
    assert_eq!(e.selected_text(), None);
}

#[test]
fn the_end_handle_stretches_the_selection() {
    let mut e = page();
    let (x, y) = point_of(&mut e, "en", "quick");
    assert!(e.select_word_at(x, y));
    let (lx, ly) = point_of(&mut e, "en", "lazy");
    // Just past the end of "lazy".
    let s = e.render_scale();
    assert!(e.drag_selection_handle(false, lx + 22.0 * s, ly));
    assert_eq!(e.selected_text().as_deref(), Some("quick brown fox jumps over the lazy"));
    // Dragging the start handle back to the start of the line.
    let (tx, ty) = point_of(&mut e, "en", "The");
    assert!(e.drag_selection_handle(true, tx - 20.0 * s, ty));
    assert_eq!(e.selected_text().as_deref(), Some("The quick brown fox jumps over the lazy"));
}

#[test]
fn select_all_copies_the_visible_text_only() {
    let mut e = page();
    e.select_all_text();
    let text = e.selected_text().unwrap();
    assert_eq!(text, "The quick brown fox jumps over the lazy dog.\nनमस्ते दुनिया, कैसे हो\nIt's bold text.");
    assert!(!text.contains("changes") && !text.contains("color"), "no script or style text");
    e.clear_text_selection();
    assert_eq!(e.selected_text(), None);
    assert_eq!(e.selection_handles(), None);
}
