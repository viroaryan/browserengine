//! Profile tests: localStorage is shared by normal tabs, survives a tab being frozen and an
//! app restart, cookies survive a restart, and private tabs never touch any of it.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::tabs::{TabId, TabManager, COOKIES_FILE, LOCAL_STORAGE_FILE, MAX_LIVE_ENGINES};
use nirvana_net::cookie::parse_set_cookie;
use nirvana_url::Url;
use std::path::PathBuf;

const PAGE: &str = "<!DOCTYPE html><html><head><title>P</title></head><body><p>profile</p></body></html>";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nirvana-profile-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn engine(manager: &mut TabManager, id: TabId) -> &mut NirvanaEngine {
    manager.tab_mut(id).and_then(|t| t.engine.as_mut()).expect("tab is live")
}

fn open(manager: &mut TabManager, id: TabId) {
    engine(manager, id)
        .navigate(&format!("data:text/html,{PAGE}"))
        .expect("data: navigation");
    manager.commit_navigation(id);
}

fn js(manager: &mut TabManager, id: TabId, script: &str) -> String {
    engine(manager, id).evaluate_js(script).unwrap_or_else(|e| format!("error: {e}"))
}

#[test]
fn local_storage_is_shared_by_normal_tabs_but_session_storage_is_not() {
    let mut m = TabManager::new();
    let a = m.create_tab(false, 320, 480);
    open(&mut m, a);
    js(&mut m, a, "localStorage.setItem('theme','dark'); sessionStorage.setItem('draft','hi')");

    let b = m.create_tab(false, 320, 480);
    open(&mut m, b);
    assert_eq!(js(&mut m, b, "localStorage.getItem('theme')"), "dark");
    assert_eq!(js(&mut m, b, "String(sessionStorage.getItem('draft'))"), "null");
    assert_eq!(js(&mut m, b, "localStorage.length"), "1");
    assert_eq!(js(&mut m, b, "localStorage.key(0)"), "theme");
}

#[test]
fn private_tabs_keep_their_own_storage() {
    let mut m = TabManager::new();
    let normal = m.create_tab(false, 320, 480);
    open(&mut m, normal);
    js(&mut m, normal, "localStorage.setItem('k','normal')");

    let private = m.create_tab(true, 320, 480);
    open(&mut m, private);
    assert_eq!(js(&mut m, private, "String(localStorage.getItem('k'))"), "null");
    js(&mut m, private, "localStorage.setItem('k','secret')");
    assert_eq!(js(&mut m, normal, "localStorage.getItem('k')"), "normal");
}

#[test]
fn storage_survives_a_tab_being_frozen_to_save_memory() {
    let mut m = TabManager::new();
    let first = m.create_tab(false, 320, 480);
    open(&mut m, first);
    js(&mut m, first, "localStorage.setItem('cart','3 items'); sessionStorage.setItem('step','2')");

    let private = m.create_tab(true, 320, 480);
    open(&mut m, private);
    js(&mut m, private, "localStorage.setItem('p','kept')");

    for _ in 0..MAX_LIVE_ENGINES + 1 {
        let id = m.create_tab(false, 320, 480);
        open(&mut m, id);
    }
    assert!(m.tab(first).unwrap().needs_restore(), "first tab should be frozen");
    assert!(m.tab(private).unwrap().needs_restore(), "private tab should be frozen");

    for id in [first, private] {
        m.select(id);
        let url = m.restore(id).expect("restore").expect("has a page");
        engine(&mut m, id).navigate(&url).expect("re-navigate");
        m.commit_navigation(id);
    }
    assert_eq!(js(&mut m, first, "localStorage.getItem('cart')"), "3 items");
    assert_eq!(js(&mut m, first, "sessionStorage.getItem('step')"), "2");
    assert_eq!(js(&mut m, private, "localStorage.getItem('p')"), "kept");
    assert_eq!(js(&mut m, first, "String(localStorage.getItem('p'))"), "null");
}

#[test]
fn cookies_and_storage_survive_an_app_restart() {
    let dir = temp_dir("restart");
    {
        let mut m = TabManager::new();
        assert_eq!(m.set_profile_dir(&dir).unwrap().cookies, 0);
        let id = m.create_tab(false, 320, 480);
        open(&mut m, id);
        js(&mut m, id, "localStorage.setItem('lang','hi-IN'); localStorage.setItem('multi','a\\tb\\nc')");
        let site = Url::parse("https://mail.example.com/").unwrap();
        let jar = m.shared_cookies();
        jar.borrow_mut()
            .store(parse_set_cookie("sid=abc; Max-Age=86400; Secure; HttpOnly", "mail.example.com", "/").unwrap(), &site);
        jar.borrow_mut().store(parse_set_cookie("temp=1", "mail.example.com", "/").unwrap(), &site);

        // A private tab's data is never written.
        let p = m.create_tab(true, 320, 480);
        open(&mut m, p);
        js(&mut m, p, "localStorage.setItem('incognito','yes')");

        // Opening the private tab's page already saved the earlier changes; nothing the
        // private tab did is new to save.
        m.flush_profile().unwrap();
        assert!(!m.flush_profile().unwrap(), "nothing new to write");
    }
    assert!(dir.join(COOKIES_FILE).exists() && dir.join(LOCAL_STORAGE_FILE).exists());
    let saved = std::fs::read_to_string(dir.join(LOCAL_STORAGE_FILE)).unwrap();
    assert!(!saved.contains("incognito"));

    let mut m = TabManager::new();
    let load = m.set_profile_dir(&dir).unwrap();
    assert_eq!(load.cookies, 1, "only the persistent cookie comes back");
    assert_eq!(load.storage_entries, 2);
    let id = m.create_tab(false, 320, 480);
    open(&mut m, id);
    assert_eq!(js(&mut m, id, "localStorage.getItem('lang')"), "hi-IN");
    assert_eq!(js(&mut m, id, "localStorage.getItem('multi')"), "a\tb\nc");
    let header = engine(&mut m, id).cookie_header("https://mail.example.com/inbox");
    assert_eq!(header.as_deref(), Some("sid=abc"));

    // Clearing data from settings also clears the saved copy.
    m.clear_data(id);
    let mut fresh = TabManager::new();
    let load = fresh.set_profile_dir(&dir).unwrap();
    assert_eq!((load.cookies, load.storage_entries), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_profile_file_loads_nothing_and_does_not_crash() {
    let dir = temp_dir("damaged");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(COOKIES_FILE), b"\xff\xfe garbage").unwrap();
    std::fs::write(dir.join(LOCAL_STORAGE_FILE), "NIRVANA-LOCALSTORAGE 1\nbad%ZZ\tk\tv\nonly-two\tfields\n").unwrap();
    let mut m = TabManager::new();
    let load = m.set_profile_dir(&dir).unwrap();
    assert_eq!((load.cookies, load.storage_entries), (0, 0));
    let id = m.create_tab(false, 320, 480);
    open(&mut m, id);
    js(&mut m, id, "localStorage.setItem('ok','1')");
    assert!(m.flush_profile().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
