//! The Fullscreen API, `screen.orientation.lock` and `window.print`. Before,
//! `requestFullscreen()` always failed (so video players' fullscreen buttons did nothing),
//! `document.fullscreenElement` was always null, orientation could not be locked and
//! `window.print()` did nothing.

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<!doctype html><body style="margin:0">
<button id=b style="display:block;width:100px;height:40px">go</button>
<div id=v style="width:120px;height:60px;background:rgb(0,200,0)">video</div>
<script>
var log = [];
document.addEventListener('fullscreenchange', function () { log.push('change:' + (document.fullscreenElement ? document.fullscreenElement.id : 'none')); });
b.onclick = function () {
  if (window.mode === 'fs') v.requestFullscreen().then(function () { log.push('ok'); return screen.orientation.lock('landscape'); }).then(function () { log.push('locked'); }, function (e) { log.push(e.name); });
  if (window.mode === 'print') { addEventListener('beforeprint', function () { log.push('before'); }, { once: true }); print(); log.push('after-call'); }
};
</script>"#;

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

fn tap(e: &mut NirvanaEngine, mode: &str) {
    js(e, &format!("window.mode = '{mode}'; log = []; 1"));
    e.handle_click(50.0, 20.0);
    for _ in 0..3 {
        e.step_timers(16);
    }
}

#[test]
fn request_fullscreen_after_a_tap_fills_the_screen() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    e.render();
    // Without a tap it fails.
    js(&mut e, "v.requestFullscreen().catch(function (e) { log.push(e.name); }); 1");
    e.step_timers(16);
    assert_eq!(js(&mut e, "log.join()"), "TypeError");
    assert_eq!(e.take_fullscreen_change(), None);

    tap(&mut e, "fs");
    assert_eq!(js(&mut e, "log.join()"), "change:v,ok,locked", "fullscreenchange fires before the promise resolves");
    assert_eq!(e.take_fullscreen_change(), Some(true), "the app hides its bars");
    assert_eq!(e.take_orientation_request().as_deref(), Some("landscape"));
    assert_eq!(js(&mut e, "document.fullscreenElement === v && document.webkitFullscreenElement === v && v.matches(':fullscreen') && document.querySelector(':fullscreen') === v"), "true");
    e.render();
    let r = js(&mut e, "var r = v.getBoundingClientRect(); r.left + ',' + r.top + ',' + r.width + ',' + r.height");
    assert_eq!(r, "0,0,400,300", "the element fills the viewport");
    // The green element covers the screen; nothing of the page shows around it.
    let px = e.pixels().to_vec();
    let green = px.chunks(4).filter(|c| c[1] > 150 && c[0] < 60).count();
    assert!(green > 400 * 300 * 9 / 10, "green fills the screen: {green}");

    // Back leaves fullscreen.
    assert!(e.exit_fullscreen());
    e.step_timers(16);
    assert!(js(&mut e, "log.join()").ends_with("change:none"));
    assert_eq!(e.take_fullscreen_change(), Some(false));
    assert_eq!(e.take_orientation_request().as_deref(), Some(""), "the orientation is unlocked");
    assert_eq!(js(&mut e, "String(document.fullscreenElement) + ',' + v.getBoundingClientRect().width"), "null,120");
    assert!(!e.exit_fullscreen(), "nothing to leave");
    assert_eq!(js(&mut e, "document.exitFullscreen().catch(function (e) { log.push('exit:' + e.name); }); screen.orientation.lock('portrait').catch(function (e) { log.push('lock:' + e.name); }); 1"), "1");
    e.step_timers(16);
    assert!(js(&mut e, "log.join()").ends_with("exit:TypeError,lock:SecurityError"), "{}", js(&mut e, "log.join()"));
}

#[test]
fn print_opens_the_app_sheet_once_per_tap() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    e.render();
    js(&mut e, "print(); 1");
    assert!(!e.take_print_request(), "no tap, no sheet");
    tap(&mut e, "print");
    assert_eq!(js(&mut e, "log.join()"), "before,after-call");
    assert!(e.take_print_request());
    assert!(!e.take_print_request());
}

#[test]
fn wake_lock_keeps_the_screen_on_until_released() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    e.render();
    assert_eq!(e.take_wake_lock_change(), None);
    js(&mut e, "var s; navigator.wakeLock.request('screen').then(function (x) { s = x; log.push('got:' + x.type + ':' + x.released); }); 1");
    e.step_timers(16);
    assert_eq!(js(&mut e, "log.join()"), "got:screen:false");
    assert_eq!(e.take_wake_lock_change(), Some(true), "the app keeps the screen on");
    assert_eq!(e.take_wake_lock_change(), None);
    js(&mut e, "s.onrelease = function () { log.push('released'); }; s.release(); 1");
    e.step_timers(16);
    assert_eq!(js(&mut e, "log.join() + ',' + s.released"), "got:screen:false,released,true");
    assert_eq!(e.take_wake_lock_change(), Some(false));
    // A lock dies with its page.
    js(&mut e, "navigator.wakeLock.request('screen'); 1");
    e.step_timers(16);
    assert_eq!(e.take_wake_lock_change(), Some(true));
    e.load_html("<p>next page</p>", None);
    assert_eq!(e.take_wake_lock_change(), Some(false));
    assert_eq!(js(&mut e, "navigator.wakeLock.request('cpu').catch(function (e) { window.err = e.name; }); 1"), "1");
    e.step_timers(16);
    assert_eq!(js(&mut e, "window.err"), "TypeError");
}

#[test]
fn window_close_asks_the_app() {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html(PAGE, None);
    assert!(!e.take_close_request());
    js(&mut e, "window.close(); 1");
    assert!(e.take_close_request(), "the app decides: it closes tabs a page opened");
    assert!(!e.take_close_request());
}
