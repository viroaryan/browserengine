//! Find in page highlights every match on the page (yellow) and the current one (orange),
//! as other browsers do, counts each occurrence (also two in one line), ignores case in
//! any script, finds words split by bold or link markup and by a line wrap, scrolls only
//! when the match is out of view, and clears when the find bar closes.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:8px;font:20px sans-serif;background:#fff;color:#000">
<p>The cat sat. the cat ran.</p>
<p>Café, CAFÉ and café.</p>
<p lang="hi">नमस्ते दुनिया, नमस्ते</p>
<div style="height:3000px"></div>
<p id="far">The last cat is down here.</p>
</body>"#;

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 600);
    e.load_html(PAGE, None);
    e.render();
    e
}

/// The bounding box of the pixels of one colour on screen, or None.
fn colour_box(e: &NirvanaEngine, rgb: (u8, u8, u8)) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = e.dimensions();
    let p = e.pixels();
    let mut bb: Option<(u32, u32, u32, u32)> = None;
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            if (p[i], p[i + 1], p[i + 2]) == rgb {
                bb = Some(match bb {
                    None => (x, y, x, y),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x), d.max(y)),
                });
            }
        }
    }
    bb
}

const YELLOW: (u8, u8, u8) = (255, 235, 59);
const ORANGE: (u8, u8, u8) = (255, 150, 50);

#[test]
fn every_occurrence_is_counted_ignoring_case() {
    let mut e = page();
    assert_eq!(e.find_in_page("cat", 0), 3, "two in the first line, one far below");
    assert_eq!(e.find_in_page("THE", 0), 3);
    assert_eq!(e.find_in_page("café", 0), 3, "accented capitals match too");
    assert_eq!(e.find_in_page("नमस्ते", 0), 2);
    assert_eq!(e.find_in_page("  ", 0), 0);
    assert_eq!(e.find_in_page("zebra", 0), 0);
}

#[test]
fn matches_are_highlighted_and_the_current_one_is_orange() {
    let mut e = page();
    assert_eq!(colour_box(&e, YELLOW), None);
    assert_eq!(e.find_in_page("cat", 0), 3);
    let first = colour_box(&e, ORANGE).expect("the current match is orange");
    let other = colour_box(&e, YELLOW).expect("the other match on screen is yellow");
    assert!(first.2 < other.0, "the first 'cat' is orange, the second yellow: {first:?} {other:?}");
    // The highlight covers one word, not the whole line.
    assert!(first.2 - first.0 < 60, "{first:?}");

    assert_eq!(e.find_in_page("cat", 1), 3);
    let second = colour_box(&e, ORANGE).unwrap();
    assert!(second.0 > first.2, "Next moves the orange to the second 'cat'");
    assert_eq!(e.scroll_offset().1, 0.0, "a match already on screen does not scroll");

    e.clear_find();
    assert_eq!(colour_box(&e, YELLOW), None, "closing find removes the highlights");
    assert_eq!(colour_box(&e, ORANGE), None);
}

#[test]
fn a_match_off_screen_is_scrolled_to() {
    let mut e = page();
    assert_eq!(e.find_in_page("cat", 2), 3);
    assert!(e.scroll_offset().1 > 2500.0, "scrolled down to the last 'cat': {:?}", e.scroll_offset());
    assert!(colour_box(&e, ORANGE).is_some(), "and it is highlighted on screen");
    // Wraps around to the first.
    assert_eq!(e.find_in_page("cat", 3), 3);
    assert!(e.scroll_offset().1 < 100.0);
}

#[test]
fn words_split_by_markup_or_a_line_wrap_are_found() {
    let mut e = NirvanaEngine::new(400, 600);
    e.load_html(
        r#"<!doctype html><body style="margin:8px;font:20px sans-serif">
<p>A browser en<b>gine</b> and a <a href="/x">search engine</a> page.</p>
<p style="width:120px">The quick brown fox jumps over the lazy dog</p>
<p>brown</p><p>fox</p>
<p>Type in the <b>search</b> <a href="/s">box</a>, the <i>search</i> <i>box</i>.</p>
<script>var hidden = "fox jumps";</script>
<p style="display:none">fox jumps</p>
</body>"#,
        None,
    );
    e.render();
    assert_eq!(e.find_in_page("engine", 0), 2, "en<b>gine</b> is one word");
    assert_eq!(e.find_in_page("a search engine", 0), 1, "a phrase across a link");
    assert_eq!(e.find_in_page("fox jumps", 0), 1, "across a line wrap; not in scripts or hidden text");
    assert_eq!(e.find_in_page("brown fox", 0), 1, "not across two paragraphs");
    assert_eq!(e.find_in_page("search box", 0), 2, "the space between two elements counts");
    assert!(colour_box(&e, ORANGE).is_some());
}
