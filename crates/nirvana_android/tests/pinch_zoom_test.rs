//! Pinch and double-tap zoom: the page is magnified without being laid out again, the
//! point between the fingers stays under them, taps land on what is shown, a double tap
//! fits a column to the screen and a second one zooms back out, and a page that says
//! `user-scalable=no` is not zoomed.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><meta name="viewport" content="width=device-width">
<body style="margin:0;background:#fff">
<div id="red" style="width:100px;height:100px;background:#f00"></div>
<div id="col" style="width:160px;margin-left:20px;font:16px sans-serif">A narrow column of text that a double tap should fit to the screen.</div>
<div style="height:2000px"></div>
</body>"#;

fn page(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.set_scale_factor(1.0);
    e.load_html(html, None);
    e.render();
    e
}

/// Red pixels on row `y`.
fn red_run(e: &NirvanaEngine, y: u32) -> usize {
    let (w, _) = e.dimensions();
    let p = e.pixels();
    (0..w).filter(|&x| {
        let i = ((y * w + x) * 4) as usize;
        p[i] > 200 && p[i + 1] < 50 && p[i + 2] < 50
    }).count()
}

#[test]
fn a_pinch_magnifies_around_the_fingers_without_relayout() {
    let mut e = page(PAGE);
    let width_before = e.evaluate_js("innerWidth + ',' + document.getElementById('col').getBoundingClientRect().width").unwrap();
    assert_eq!(red_run(&e, 10), 100);
    let (fx, fy) = (50.0, 50.0);
    let s0 = e.render_scale();
    let (sx0, sy0) = e.scroll_offset();
    let doc_before = (fx / s0 + sx0, fy / s0 + sy0);

    assert!(e.begin_pinch(fx, fy, 100.0));
    e.update_pinch(fx, fy, 140.0);
    e.update_pinch(fx, fy, 200.0);
    e.end_pinch();
    assert!((e.pinch_scale() - 2.0).abs() < 0.01, "scale {}", e.pinch_scale());
    let s1 = e.render_scale();
    let (sx1, sy1) = e.scroll_offset();
    let doc_after = (fx / s1 + sx1, fy / s1 + sy1);
    assert!((doc_before.0 - doc_after.0).abs() < 0.5 && (doc_before.1 - doc_after.1).abs() < 0.5, "{doc_before:?} {doc_after:?}");

    e.render();
    let _ = e.pixels();
    let run = red_run(&e, 10);
    assert!((150..=200).contains(&run), "the red box is drawn twice as wide on screen: {run}");
    assert_eq!(e.evaluate_js("innerWidth + ',' + document.getElementById('col').getBoundingClientRect().width").unwrap(), width_before, "layout did not change");
}

#[test]
fn taps_land_on_what_is_shown_when_zoomed() {
    let mut e = page(PAGE);
    assert!(e.begin_pinch(0.0, 0.0, 100.0));
    e.update_pinch(0.0, 0.0, 300.0);
    e.end_pinch();
    // At 3x the red box fills the first 300 screen px; below it sits the column.
    let hit = e.hit_test(150.0, 150.0).expect("a hit");
    let id = e.evaluate_js("document.elementFromPoint(50, 50).id").unwrap();
    assert_eq!(id.trim_matches('"'), "red");
    assert_eq!(hit.tag, "div");
    let below = e.hit_test(150.0, 320.0).unwrap();
    assert_ne!(below.node_id, hit.node_id, "below the magnified box is the next element");
}

#[test]
fn double_tap_fits_the_column_then_zooms_back_out() {
    let mut e = page(PAGE);
    let v = e.evaluate_js("(function(){var b=document.getElementById('col').getBoundingClientRect();return (b.left+20)+','+(b.top+5);})()").unwrap();
    let (x, y) = v.trim_matches('"').split_once(',').unwrap();
    let (x, y): (f32, f32) = (x.parse().unwrap(), y.parse().unwrap());
    assert!(e.double_tap_zoom(x, y));
    let z = e.pinch_scale();
    assert!(z > 2.0 && z < 2.5, "a 160px column fits a 400px screen at about 2.3x: {z}");
    let (sx, _) = e.scroll_offset();
    assert!((sx - 100.0 + 400.0 / z / 2.0).abs() < 2.0, "the column is centred: scroll {sx}");
    assert!(e.double_tap_zoom(50.0, 50.0));
    assert!((e.pinch_scale() - 1.0).abs() < 0.01);
}

#[test]
fn a_page_that_forbids_zoom_is_not_zoomed_and_a_new_page_starts_unzoomed() {
    let mut e = page(r#"<meta name="viewport" content="width=device-width, user-scalable=no"><p>Fixed</p>"#);
    assert!(!e.begin_pinch(100.0, 100.0, 100.0));
    e.update_pinch(100.0, 100.0, 300.0);
    assert!((e.pinch_scale() - 1.0).abs() < 0.01);
    assert!(!e.double_tap_zoom(100.0, 100.0));

    let mut e = page(PAGE);
    assert!(e.begin_pinch(0.0, 0.0, 100.0));
    e.update_pinch(0.0, 0.0, 250.0);
    assert!(e.pinch_scale() > 1.9, "one move grows the zoom at most twofold");
    e.load_html(PAGE, None);
    assert!((e.pinch_scale() - 1.0).abs() < 0.01, "a new page starts at 1x");
}

#[test]
fn a_double_tap_zooms_only_pages_not_made_for_phones() {
    use std::io::{Read, Write};
    fn serve(html: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len()).as_bytes());
            }
        });
        format!("http://{addr}/")
    }
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&serve("<title>Desktop</title><p>No viewport tag</p>")).unwrap();
    assert!(e.double_tap_zooms(), "a desktop page");
    e.navigate(&serve(r#"<meta name="viewport" content="width=device-width, initial-scale=1"><p>Phone page</p>"#)).unwrap();
    assert!(!e.double_tap_zooms(), "a page made for phones: taps are not delayed");
    e.navigate(&serve(r#"<meta name="viewport" content="width=1000, user-scalable=no"><p>No zoom</p>"#)).unwrap();
    assert!(!e.double_tap_zooms());
    e.load_html("<p>The app's own page</p>", None);
    assert!(!e.double_tap_zooms());
}
