//! Navigations a page's scripts start on their own (`location.replace` in a load script
//! or a timer) are handed to the app as absolute URLs.

use nirvana_engine::engine::NirvanaEngine;

/// Opens `body_script` in a page saved under a temp folder and returns the engine.
fn open(name: &str, body_script: &str) -> (NirvanaEngine, String) {
    let dir = std::env::temp_dir().join("nirvana_script_nav_test");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(format!("{name}.html"));
    let html = format!("<!DOCTYPE html><html><body><p id=top>page</p><div style='height:4000px'></div><p id=end>end</p><script>{body_script}</script></body></html>");
    std::fs::write(&path, html).expect("write page");
    let url = format!("file:///{}", path.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    let mut engine = NirvanaEngine::new(400, 800);
    engine.navigate(&url).expect("navigate");
    for _ in 0..10 {
        engine.step_timers(50);
    }
    (engine, url)
}

#[test]
fn a_load_script_redirect_resolves_against_the_page() {
    let (mut engine, url) = open("redirect", "location.replace('next.html?sei=1');");
    let next = engine.take_script_navigation().expect("a navigation");
    let want = format!("{}next.html?sei=1", &url[..url.rfind('/').unwrap() + 1]);
    assert_eq!(next, want);
    // Taken once.
    assert_eq!(engine.take_script_navigation(), None);
}

#[test]
fn a_timer_redirect_is_seen_after_it_fires() {
    let (mut engine, _) = open("timer", "setTimeout(function () { location.href = 'https://example.com/landing'; }, 100);");
    for _ in 0..10 {
        engine.step_timers(50);
    }
    assert_eq!(engine.take_script_navigation().as_deref(), Some("https://example.com/landing"));
}

#[test]
fn a_fragment_scrolls_instead_of_navigating() {
    let (mut engine, url) = open("fragment", "location.href = '#end';");
    let _ = url;
    assert_eq!(engine.take_script_navigation(), None);
}

#[test]
fn javascript_urls_are_not_opened() {
    let (mut engine, _) = open("js_url", "location.href = 'javascript:void(0)';");
    assert_eq!(engine.take_script_navigation(), None);
}

#[test]
fn a_page_that_stays_put_has_nothing_to_follow() {
    let (mut engine, _) = open("still", "document.getElementById('top').textContent = 'changed';");
    assert_eq!(engine.take_script_navigation(), None);
}
