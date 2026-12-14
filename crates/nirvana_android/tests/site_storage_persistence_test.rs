//! IndexedDB is part of the profile: data a site writes in one tab is there after a
//! reload, in another tab and after an app restart, and never reaches a private tab.
//! Before this wiring every page load started with an empty in-memory IndexedDB.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::tabs::{TabId, TabManager};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;

const PAGE: &str = "<!DOCTYPE html><html><head><title>S</title></head><body><p>storage</p></body></html>";

/// Serves `PAGE` on loopback for every request, so pages get a real `http://127.0.0.1:port` origin.
fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    format!("http://{addr}/")
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nirvana-site-storage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn engine(m: &mut TabManager, id: TabId) -> &mut NirvanaEngine {
    m.tab_mut(id).and_then(|t| t.engine.as_mut()).expect("tab is live")
}

fn open(m: &mut TabManager, id: TabId, url: &str) {
    engine(m, id).navigate(url).expect("loopback navigation");
    m.commit_navigation(id);
}

/// Runs `script`, lets IndexedDB's asynchronous requests finish, then returns `__out`.
fn idb(m: &mut TabManager, id: TabId, script: &str) -> String {
    let e = engine(m, id);
    e.evaluate_js(&format!("globalThis.__out = 'pending'; {script}")).expect("script runs");
    for _ in 0..20 {
        e.step_timers(10);
    }
    e.evaluate_js("String(globalThis.__out)").unwrap_or_else(|err| format!("error: {err}"))
}

const WRITE: &str = "
    const r = indexedDB.open('notes', 1);
    r.onupgradeneeded = (ev) => ev.target.result.createObjectStore('n');
    r.onsuccess = (ev) => {
        const tx = ev.target.result.transaction('n', 'readwrite');
        tx.objectStore('n').put('मेरा नोट', 'first');
        tx.oncomplete = () => { globalThis.__out = 'saved'; };
    };
    r.onerror = () => { globalThis.__out = 'open failed'; };";

const READ: &str = "
    const r = indexedDB.open('notes', 1);
    r.onupgradeneeded = (ev) => ev.target.result.createObjectStore('n');
    r.onsuccess = (ev) => {
        const g = ev.target.result.transaction('n').objectStore('n').get('first');
        g.onsuccess = () => { globalThis.__out = String(g.result); };
    };
    r.onerror = () => { globalThis.__out = 'open failed'; };";

#[test]
fn indexeddb_survives_reload_new_tab_and_app_restart_but_not_private_tabs() {
    let url = serve();
    let dir = temp_dir("idb");
    {
        let mut m = TabManager::new();
        m.set_profile_dir(&dir).unwrap();
        let a = m.create_tab(false, 320, 480);
        open(&mut m, a, &url);
        assert_eq!(idb(&mut m, a, WRITE), "saved");

        open(&mut m, a, &url);
        assert_eq!(idb(&mut m, a, READ), "मेरा नोट", "after a reload");

        let b = m.create_tab(false, 320, 480);
        open(&mut m, b, &url);
        assert_eq!(idb(&mut m, b, READ), "मेरा नोट", "in another normal tab");

        let p = m.create_tab(true, 320, 480);
        open(&mut m, p, &url);
        assert_eq!(idb(&mut m, p, READ), "undefined", "a private tab must not see it");
        m.flush_profile().unwrap();
    }
    assert!(dir.join("site-storage").exists(), "site data is written under the profile");

    let mut m = TabManager::new();
    m.set_profile_dir(&dir).unwrap();
    let c = m.create_tab(false, 320, 480);
    open(&mut m, c, &url);
    assert_eq!(idb(&mut m, c, READ), "मेरा नोट", "after an app restart");

    // Clearing the tab's site data removes it.
    m.clear_data(c);
    open(&mut m, c, &url);
    assert_eq!(idb(&mut m, c, READ), "undefined", "after clearing site data");
    let _ = std::fs::remove_dir_all(&dir);
}
