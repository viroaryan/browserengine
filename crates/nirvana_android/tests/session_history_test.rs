//! `history.pushState` / `replaceState` / `back` and `location`'s setters change the
//! document's URL in place, as single-page apps expect. `history` used to be a fallback
//! object that never touched the URL, and `location.hash = ...` did nothing.

use nirvana_engine::engine::NirvanaEngine;

fn open(name: &str, body: &str) -> (NirvanaEngine, String) {
    let dir = std::env::temp_dir().join("nirvana_session_history_test");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(format!("{name}.html"));
    let html = format!(
        "<!DOCTYPE html><html><body><a id=top href='#end'>down</a><div style='height:4000px'></div><p id=end>end</p>{body}</body></html>"
    );
    std::fs::write(&path, html).expect("write page");
    let url = format!("file:///{}", path.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&url).expect("navigate");
    (e, url)
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn push_and_replace_state_change_the_url_in_place() {
    let (mut e, url) = open("push", "");
    let r = js(
        &mut e,
        "var n0 = history.length; history.pushState({ page: 2 }, '', '?page=2');\
         var a = [n0, history.length, location.search, history.state.page].join();\
         history.replaceState({ page: 3 }, '', '?page=3#top');\
         a + '|' + [history.length, location.search, location.hash, history.state.page].join()",
    );
    assert_eq!(r, "1,2,?page=2,2|2,?page=3,#top,3");
    assert_eq!(e.take_url_change().as_deref(), Some(format!("{url}?page=3#top").as_str()), "the app sees the new URL");
    assert_eq!(e.take_url_change(), None, "once");
    assert_eq!(e.current_url().map(str::to_string), Some(format!("{url}?page=3#top")));
    assert_eq!(e.take_script_navigation(), None, "nothing was loaded");
    // The state is a copy, and another origin is refused.
    let r = js(
        &mut e,
        "var s = { n: 1 }; history.pushState(s, ''); s.n = 2; var copied = history.state.n;\
         var err = ''; try { history.pushState(null, '', 'https://example.com/'); } catch (x) { err = x.name; }\
         copied + ',' + err",
    );
    assert_eq!(r, "1,SecurityError");
}

#[test]
fn back_fires_popstate_with_the_earlier_state() {
    let (mut e, url) = open("back", "<script>window.log = []; addEventListener('popstate', function (ev) { log.push((ev.state && ev.state.p) + '@' + location.search); });</script>");
    js(&mut e, "history.pushState({ p: 1 }, '', '?a'); history.pushState({ p: 2 }, '', '?b'); history.back(); 1");
    for _ in 0..3 {
        e.step_timers(20);
    }
    assert_eq!(js(&mut e, "log.join()"), "1@?a");
    // The app's back button steps through the page's entries first.
    assert!(e.history_step(-1));
    assert_eq!(js(&mut e, "log.join() + '|' + location.search"), "1@?a,null@|");
    assert!(!e.history_step(-1), "no entry before the first: the app goes back a page");
    assert!(e.history_step(1));
    assert_eq!(e.take_url_change().as_deref(), Some(format!("{url}?a").as_str()));
}

#[test]
fn location_setters_and_fragment_links_update_url_history_and_fire_hashchange() {
    let (mut e, url) = open("hash", "<script>window.changes = []; addEventListener('hashchange', function (ev) { changes.push(ev.newURL.split('#')[1]); });</script>");
    let r = js(&mut e, "var n = history.length; location.hash = 'end'; [location.hash, history.length - n].join()");
    assert_eq!(r, "#end,1");
    assert_eq!(e.take_script_navigation(), None, "a fragment scrolls, it does not load");
    assert!(e.scroll_offset().1 > 1000.0, "scrolled to #end: {:?}", e.scroll_offset());
    e.step_timers(20);
    assert_eq!(js(&mut e, "changes.join()"), "end");
    js(&mut e, "location.replace('#top'); 1");
    assert_eq!(js(&mut e, "location.hash + ',' + history.length"), "#top,2", "replace keeps the entry count");
    // Changing anything but the fragment loads a new document.
    js(&mut e, "location.search = 'q=1'; 1");
    assert_eq!(e.take_script_navigation().as_deref(), Some(format!("{url}?q=1#top").as_str()), "the fragment stays");
    js(&mut e, "location.pathname = '/other.html'; 1");
    assert_eq!(e.take_script_navigation().as_deref(), Some("file:///other.html#top"));
}

#[test]
fn tapping_a_fragment_link_makes_a_history_entry() {
    let (mut e, url) = open("tap", "");
    e.render();
    let r = js(&mut e, "var r = document.getElementById('top').getBoundingClientRect(); [r.left + 2, r.top + r.height / 2].join()");
    let xy: Vec<f32> = r.split(',').map(|v| v.parse().unwrap()).collect();
    let scale = e.render_scale();
    e.handle_click(xy[0] * scale, xy[1] * scale);
    assert_eq!(js(&mut e, "location.hash + ',' + history.length"), "#end,2");
    assert_eq!(e.take_url_change().as_deref(), Some(format!("{url}#end").as_str()));
}

#[test]
fn url_keeps_its_query_as_written_until_search_params_change_it() {
    let (mut e, _) = open("url", "");
    let r = js(
        &mut e,
        "var u = new URL('https://x.test/p?a&b=c%20d#h'); var before = u.href;\
         u.searchParams.set('b', 'e f'); [before, u.href, u.search, new URL('?a', 'https://x.test/p').href].join('|')",
    );
    assert_eq!(r, "https://x.test/p?a&b=c%20d#h|https://x.test/p?a=&b=e+f#h|?a=&b=e+f|https://x.test/p?a");
}
