//! After a tap changes a few paint commands (a `:hover` colour), only the rows they touch
//! are repainted. The frame must be exactly what a full repaint draws.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 360;
const H: u32 = 640;

fn full_repaint(e: &mut NirvanaEngine) -> Vec<u8> {
    e.set_scale_factor(2.0);
    e.render();
    e.set_scale_factor(1.0);
    e.render();
    e.pixels().to_vec()
}

fn page(extra_css: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(W, H);
    e.set_scale_factor(1.0);
    let mut body = String::new();
    for i in 0..30 {
        body.push_str(&format!(
            r#"<div class="card"><a href="/p{i}">Story {i} with a longer title that wraps</a><p>Some text under it, {i}.</p><button class="btn">Go</button></div>"#
        ));
    }
    e.load_html(
        &format!(
            r#"<!DOCTYPE html><html><head><style>
            body {{ margin: 0; font: 16px sans-serif; }}
            .card {{ margin: 8px; padding: 8px; border-radius: 8px; box-shadow: 0 2px 6px rgba(0,0,0,.3); background: #fff; }}
            a {{ color: #1a0dab; }} a:hover {{ color: #c00; text-decoration: underline; }}
            .btn {{ background: #36c; color: #fff; border: 0; border-radius: 12px; padding: 4px 10px; }}
            .btn:hover {{ background: #124; }}
            {extra_css}
            </style></head><body>{body}</body></html>"#
        ),
        None,
    );
    e.render();
    e
}

fn check_taps(mut e: NirvanaEngine, expect_partial: bool) {
    let before = e.partial_frames();
    for &(x, y) in &[(40.0, 20.0), (30.0, 90.0), (40.0, 150.0), (200.0, 300.0), (30.0, 90.0), (5.0, 630.0)] {
        e.handle_click(x, y);
        e.render();
        let shown = e.pixels().to_vec();
        assert!(shown == full_repaint(&mut e), "tap at ({x}, {y}): the partly repainted frame differs from a full repaint");
    }
    if expect_partial {
        assert!(e.partial_frames() > before, "no tap took the partial repaint");
    }
}

#[test]
fn hover_taps_repaint_only_changed_rows_and_match_a_full_repaint() {
    check_taps(page(""), true);
}

#[test]
fn a_scrolled_page_matches_too() {
    let mut e = page("");
    e.scroll_to(0.0, 700.0);
    e.render();
    check_taps(e, true);
}

#[test]
fn a_sticky_header_and_transformed_boxes_still_match() {
    let e = page(".card:first-child { position: sticky; top: 0; } .card:nth-child(3) { transform: translate(10px, 5px); }");
    check_taps(e, false);
}
