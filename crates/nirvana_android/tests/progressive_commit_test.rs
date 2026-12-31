//! The app commits a fetched page in two steps: the parsed HTML and CSS are painted at
//! once, and the page's scripts run on the next timer tick, after that frame is shown.
//! These tests pin both halves, plus the background image and script loaders that keep
//! later timer ticks short.

use nirvana_engine::engine::{fetch_navigation_offline_safe, NirvanaEngine};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// Serves `pages` (path -> (content type, body)) on a loopback port; returns the origin.
fn serve(pages: Vec<(&'static str, &'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
            let (ctype, body) = pages
                .iter()
                .find(|(p, _, _)| *p == path)
                .map(|(_, c, b)| (*c, b.clone()))
                .unwrap_or(("text/plain", b"missing".to_vec()));
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    format!("http://{addr}")
}

const PAGE: &str = r#"<!doctype html><html><head><title>Progressive</title>
<meta name="viewport" content="width=device-width">
<style>body{margin:0;background:#fff} #box{width:200px;height:100px;background:rgb(0,0,255)}</style>
</head><body><div id="box"></div><p id="status">static</p>
<script>
  document.getElementById('status').textContent = 'scripted';
  document.getElementById('box').style.background = 'rgb(255,0,0)';
</script></body></html>"#;

fn prepared(engine: &NirvanaEngine, url: &str) -> nirvana_engine::engine::PreparedNavigation {
    let snap = engine.create_nav_snapshot(url);
    fetch_navigation_offline_safe(url, &snap).expect("fetch page")
}

/// Every engine in this file is 400 px wide.
fn pixel(engine: &NirvanaEngine, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 400 + x) * 4) as usize;
    let p = engine.pixels();
    [p[i], p[i + 1], p[i + 2]]
}

#[test]
fn page_paints_before_its_scripts_and_they_run_on_the_next_tick() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec())]);
    let mut engine = NirvanaEngine::new(400, 400);
    let nav = prepared(&engine, &format!("{origin}/"));

    engine.apply_prepared_navigation_progressive(nav);
    assert!(engine.has_pending_page_scripts(), "scripts must wait for the next tick");
    assert_eq!(engine.page_title(), Some("Progressive"));
    // The first frame is the script-free page: the box is still blue.
    assert_eq!(pixel(&engine, 50, 50), [0, 0, 255], "first frame must be painted before scripts");

    // A tick right away leaves the scripts alone, so that frame can reach the screen.
    engine.step_timers(16);
    assert!(engine.has_pending_page_scripts());

    std::thread::sleep(Duration::from_millis(80));
    assert!(engine.step_timers(16) > 0, "running the scripts changes the frame");
    assert!(!engine.has_pending_page_scripts());
    assert_eq!(
        engine.evaluate_js("document.getElementById('status').textContent").as_deref(),
        Ok("scripted")
    );
    assert_eq!(pixel(&engine, 50, 50), [255, 0, 0], "the script's change must be painted");
}

#[test]
fn the_script_realm_is_built_after_the_first_frame() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec())]);
    let mut engine = NirvanaEngine::new(400, 400);
    let nav = prepared(&engine, &format!("{origin}/"));
    engine.apply_prepared_navigation_progressive(nav);
    // The frame is painted without a realm; the app builds it once the frame is shown.
    assert!(engine.pending_realm_deferred());
    assert_eq!(pixel(&engine, 50, 50), [0, 0, 255]);
    assert!(engine.prepare_pending_realm());
    assert!(!engine.pending_realm_deferred());
    assert!(!engine.prepare_pending_realm(), "a second call builds nothing");
    assert!(engine.has_pending_page_scripts());

    std::thread::sleep(Duration::from_millis(80));
    assert!(engine.step_timers(16) > 0);
    assert_eq!(
        engine.evaluate_js("document.getElementById('status').textContent").as_deref(),
        Ok("scripted")
    );
    assert_eq!(pixel(&engine, 50, 50), [255, 0, 0]);
}

#[test]
fn scripts_build_the_realm_themselves_when_nobody_did() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec())]);
    let mut engine = NirvanaEngine::new(400, 400);
    let nav = prepared(&engine, &format!("{origin}/"));
    engine.apply_prepared_navigation_progressive(nav);
    assert!(engine.pending_realm_deferred());
    assert!(engine.run_pending_page_scripts());
    assert_eq!(
        engine.evaluate_js("document.getElementById('status').textContent").as_deref(),
        Ok("scripted")
    );
    assert_eq!(engine.evaluate_js("location.origin").as_deref(), Ok(origin.as_str()));
}

#[test]
fn document_start_scripts_get_their_realm_before_the_first_frame() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec())]);
    let mut engine = NirvanaEngine::new(400, 400);
    engine.add_document_start_script("window.__startedEarly = true;");
    let nav = prepared(&engine, &format!("{origin}/"));
    engine.apply_prepared_navigation_progressive(nav);
    assert!(!engine.pending_realm_deferred());
    assert!(engine.run_pending_page_scripts());
    assert_eq!(engine.evaluate_js("String(window.__startedEarly)").as_deref(), Ok("true"));
}

#[test]
fn a_page_replaced_before_its_realm_was_built_leaves_nothing_behind() {
    let origin = serve(vec![
        ("/a", "text/html", PAGE.as_bytes().to_vec()),
        ("/b", "text/html", b"<!doctype html><title>B</title><p id=s>b</p>".to_vec()),
    ]);
    let mut engine = NirvanaEngine::new(400, 400);
    let a = prepared(&engine, &format!("{origin}/a"));
    let b = prepared(&engine, &format!("{origin}/b"));
    engine.apply_prepared_navigation_progressive(a);
    engine.apply_prepared_navigation_progressive(b);
    // Page A never got a realm, so there is none to retire.
    assert_eq!(engine.retired_js_runtime_count(), 0);
    assert!(engine.prepare_pending_realm());
    assert!(engine.run_pending_page_scripts());
    assert_eq!(engine.evaluate_js("document.getElementById('s').textContent").as_deref(), Ok("b"));
}

#[test]
fn a_new_commit_drops_the_previous_pages_waiting_scripts() {
    let origin = serve(vec![
        ("/a", "text/html", PAGE.as_bytes().to_vec()),
        ("/b", "text/html", b"<!doctype html><title>B</title><p id=s>b</p>".to_vec()),
    ]);
    let mut engine = NirvanaEngine::new(400, 400);
    let a = prepared(&engine, &format!("{origin}/a"));
    let b = prepared(&engine, &format!("{origin}/b"));
    engine.apply_prepared_navigation_progressive(a);
    engine.apply_prepared_navigation_progressive(b);
    std::thread::sleep(Duration::from_millis(80));
    engine.step_timers(16);
    assert_eq!(engine.page_title(), Some("B"));
    assert_eq!(
        engine.evaluate_js("document.getElementById('s').textContent").as_deref(),
        Ok("b"),
        "page A's script must never run against page B"
    );
}

#[test]
fn the_blocking_commit_still_runs_scripts_before_returning() {
    let origin = serve(vec![("/", "text/html", PAGE.as_bytes().to_vec())]);
    let mut engine = NirvanaEngine::new(400, 400);
    let nav = prepared(&engine, &format!("{origin}/"));
    engine.apply_prepared_navigation(nav);
    assert!(!engine.has_pending_page_scripts());
    assert_eq!(
        engine.evaluate_js("document.getElementById('status').textContent").as_deref(),
        Ok("scripted")
    );
}

/// A 2x2 PNG, solid green.
fn green_png() -> Vec<u8> {
    let img = image::RgbImage::from_pixel(2, 2, image::Rgb([0, 255, 0]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[test]
fn images_inserted_after_load_arrive_through_the_background_loader() {
    let page = r#"<!doctype html><meta name="viewport" content="width=device-width"><body style="margin:0">
<script>
  setTimeout(function () {
    var img = document.createElement('img');
    img.src = '/g.png'; img.width = 100; img.height = 100;
    document.body.appendChild(img);
  }, 10);
</script></body>"#;
    let origin = serve(vec![
        ("/", "text/html", page.as_bytes().to_vec()),
        ("/g.png", "image/png", green_png()),
    ]);
    let mut engine = NirvanaEngine::new(400, 400);
    engine.set_background_image_loading(true);
    let nav = prepared(&engine, &format!("{origin}/"));
    engine.apply_prepared_navigation(nav);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut slowest = Duration::ZERO;
    while Instant::now() < deadline && pixel(&engine, 50, 50) != [0, 255, 0] {
        let t = Instant::now();
        engine.step_timers(16);
        engine.render();
        slowest = slowest.max(t.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(pixel(&engine, 50, 50), [0, 255, 0], "the image must arrive and be painted");
    assert!(!engine.has_pending_images());
    assert!(
        slowest < Duration::from_millis(1500),
        "a tick must not wait on the image download ({slowest:?})"
    );
}

