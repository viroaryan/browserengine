//! Site permissions at the tab level: a page's request reaches the app as JSON, the answer
//! resolves the page's promise and is saved in the profile, notifications from an allowed
//! site reach the app, and private tabs never ask or show anything.

use nirvana_dom::DomTree;
use nirvana_engine::engine::{NirvanaEngine, PreparedNavigation};
use nirvana_engine::tabs::{TabId, TabManager, PERMISSIONS_FILE};
use nirvana_url::Url;
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nirvana-perms-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn engine(manager: &mut TabManager, id: TabId) -> &mut NirvanaEngine {
    manager.tab_mut(id).and_then(|t| t.engine.as_mut()).expect("tab is live")
}

/// Lands the tab on `url` without the network: an empty document at that address.
fn open(manager: &mut TabManager, id: TabId, url: &str) {
    let nav = PreparedNavigation {
        final_url: Url::parse(url).expect("url"),
        dom: DomTree::new(),
        download: None,
        page_title: None,
        parse_time_ms: 0.0,
        csp_policy: None,
        cross_origin_isolated: false,
        raw_set_cookies: Vec::new(),
        external_stylesheets: Vec::new(),
        external_stylesheet_sources: Vec::new(),
        external_stylesheet_urls: Vec::new(),
        decoded_images: Vec::new(),
        animated_images: Vec::new(),
        ordered_scripts: Vec::new(),
        prefetched_modules: Vec::new(),
        loaded_web_fonts: Vec::new(),
        blocked_delta: 0,
        budget_truncations: Vec::new(),
        http_status: 200,
        load_breakdown: String::new(),
        script_downloads: None,
        late_web_fonts: None,
    };
    engine(manager, id).apply_prepared_navigation(nav);
    manager.commit_navigation(id);
}

fn js(manager: &mut TabManager, id: TabId, script: &str) -> String {
    engine(manager, id).evaluate_js(script).unwrap_or_else(|e| format!("error: {e}"))
}

fn settle(manager: &mut TabManager, id: TabId) {
    for _ in 0..4 {
        engine(manager, id).step_timers(16);
    }
}

#[test]
fn request_reaches_the_app_and_the_answer_resolves_and_is_saved() {
    let dir = temp_dir("answer");
    let mut m = TabManager::new();
    m.set_profile_dir(&dir).expect("profile dir");
    let tab = m.create_tab(false, 320, 480);
    open(&mut m, tab, "https://chat.example/inbox");

    assert_eq!(js(&mut m, tab, "Notification.permission"), "default");
    js(&mut m, tab, "globalThis.answer = 'none'; Notification.requestPermission().then(p => { answer = p; })");
    let json = engine(&mut m, tab).take_site_requests_json().expect("a prompt waits");
    assert!(json.contains(r#""origin":"https://chat.example""#), "{json}");
    assert!(json.contains(r#""kind":"notifications""#), "{json}");
    assert!(engine(&mut m, tab).take_site_requests_json().is_none(), "drained once");

    assert!(engine(&mut m, tab).answer_permission("https://chat.example", "notifications", Some(true)));
    settle(&mut m, tab);
    assert_eq!(js(&mut m, tab, "answer"), "granted");
    assert_eq!(js(&mut m, tab, "Notification.permission"), "granted");

    js(&mut m, tab, "new Notification('New message', { body: 'Hi there', tag: 'm1' })");
    let json = engine(&mut m, tab).take_site_requests_json().expect("a notification waits");
    assert!(json.contains(r#""title":"New message""#), "{json}");
    assert!(json.contains(r#""body":"Hi there""#), "{json}");

    m.flush_profile().expect("flush");
    let saved = std::fs::read_to_string(dir.join(PERMISSIONS_FILE)).expect("permissions saved");
    assert!(saved.contains("https://chat.example"), "{saved}");

    // A restart reads the decision back, so the site isn't asked again.
    let mut again = TabManager::new();
    again.set_profile_dir(&dir).expect("profile dir");
    let tab = again.create_tab(false, 320, 480);
    open(&mut again, tab, "https://chat.example/");
    assert_eq!(js(&mut again, tab, "Notification.permission"), "granted");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_click_on_the_notification_reaches_the_page() {
    let mut m = TabManager::new();
    let tab = m.create_tab(false, 320, 480);
    open(&mut m, tab, "https://mail.example/");
    m.shared_permissions().borrow_mut().set("https://mail.example", "notifications", Some(true));
    js(&mut m, tab, "globalThis.clicked = 0; const n = new Notification('Mail'); n.onclick = () => { clicked++; };");
    let json = engine(&mut m, tab).take_site_requests_json().expect("notification");
    let id: u64 = json
        .split(r#""id":"#)
        .nth(1)
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|n| n.parse().ok())
        .expect("id in json");
    assert!(engine(&mut m, tab).notification_event(id, "click"));
    settle(&mut m, tab);
    assert_eq!(js(&mut m, tab, "clicked"), "1");
}

#[test]
fn a_block_is_remembered_and_the_site_cannot_ask_again() {
    let mut m = TabManager::new();
    let tab = m.create_tab(false, 320, 480);
    open(&mut m, tab, "https://spam.example/");
    js(&mut m, tab, "Notification.requestPermission()");
    assert!(engine(&mut m, tab).take_site_requests_json().is_some());
    assert!(engine(&mut m, tab).answer_permission("https://spam.example", "notifications", Some(false)));
    assert_eq!(js(&mut m, tab, "Notification.permission"), "denied");

    let other = m.create_tab(false, 320, 480);
    open(&mut m, other, "https://spam.example/again");
    js(&mut m, other, "Notification.requestPermission(); new Notification('Buy now')");
    assert!(engine(&mut m, other).take_site_requests_json().is_none(), "blocked site stays quiet");
}

#[test]
fn private_tabs_never_ask_and_never_see_saved_grants() {
    let mut m = TabManager::new();
    m.shared_permissions().borrow_mut().set("https://chat.example", "notifications", Some(true));
    let private = m.create_tab(true, 320, 480);
    open(&mut m, private, "https://chat.example/");
    assert_eq!(js(&mut m, private, "Notification.permission"), "denied");
    js(&mut m, private, "Notification.requestPermission(); new Notification('x')");
    assert!(engine(&mut m, private).take_site_requests_json().is_none());
    // Whatever happens in the private tab never reaches the normal profile.
    let _ = engine(&mut m, private).answer_permission("https://chat.example", "notifications", Some(false));
    assert_eq!(m.shared_permissions().borrow().get("https://chat.example", "notifications").as_str(), "granted");
    assert_eq!(js(&mut m, private, "Notification.permission"), "denied");
}

#[test]
fn insecure_pages_are_denied_without_a_prompt() {
    let mut m = TabManager::new();
    let tab = m.create_tab(false, 320, 480);
    open(&mut m, tab, "http://plain.example/");
    assert_eq!(js(&mut m, tab, "Notification.permission"), "denied");
    js(&mut m, tab, "Notification.requestPermission()");
    assert!(engine(&mut m, tab).take_site_requests_json().is_none());
}
