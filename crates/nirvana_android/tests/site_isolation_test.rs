//! One site's cookies and storage never reach another site: localStorage and IndexedDB
//! are per origin (another port is another origin), and cookies are per host.

use nirvana_engine::engine::NirvanaEngine;
use nirvana_engine::tabs::{TabId, TabManager};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const PAGE: &str = "<!DOCTYPE html><html><head><title>S</title></head><body><p>site</p></body></html>";

/// Serves `PAGE` on loopback, setting `set_cookie` if given, and records each request.
fn serve(set_cookie: Option<&'static str>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 8192];
            let n = stream.read(&mut buf).unwrap_or(0);
            log.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).to_string());
            let cookie = set_cookie.map(|c| format!("Set-Cookie: {c}\r\n")).unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n{cookie}Content-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
        }
    });
    (port, seen)
}

fn engine(m: &mut TabManager, id: TabId) -> &mut NirvanaEngine {
    m.tab_mut(id).and_then(|t| t.engine.as_mut()).expect("tab is live")
}

fn open(m: &mut TabManager, id: TabId, url: &str) {
    engine(m, id).navigate(url).expect("loopback navigation");
    m.commit_navigation(id);
}

fn js(m: &mut TabManager, id: TabId, script: &str) -> String {
    let e = engine(m, id);
    e.evaluate_js(&format!("globalThis.__out = 'pending'; {script}")).expect("script runs");
    for _ in 0..20 {
        e.step_timers(10);
    }
    e.evaluate_js("String(globalThis.__out)").unwrap_or_else(|err| format!("error: {err}"))
}

#[test]
fn local_storage_and_indexeddb_stay_with_their_origin() {
    let (a, _) = serve(None);
    let (b, _) = serve(None);
    let mut m = TabManager::new();
    let t = m.create_tab(false, 320, 480);
    open(&mut m, t, &format!("http://127.0.0.1:{a}/"));
    assert_eq!(js(&mut m, t, "localStorage.setItem('k', 'A-secret'); __out = localStorage.getItem('k');"), "A-secret");
    let write = "const r = indexedDB.open('db', 1);
        r.onupgradeneeded = (ev) => ev.target.result.createObjectStore('s');
        r.onsuccess = (ev) => { const tx = ev.target.result.transaction('s', 'readwrite');
            tx.objectStore('s').put('A-secret', 'k'); tx.oncomplete = () => { __out = 'saved'; }; };";
    assert_eq!(js(&mut m, t, write), "saved");

    // Another port is another origin, in the same tab and in a new one.
    for tab in [t, m.create_tab(false, 320, 480)] {
        open(&mut m, tab, &format!("http://127.0.0.1:{b}/"));
        assert_eq!(js(&mut m, tab, "__out = localStorage.getItem('k');"), "null", "localStorage leaked across origins");
        let read = "const r = indexedDB.open('db', 1);
            r.onupgradeneeded = (ev) => ev.target.result.createObjectStore('s');
            r.onsuccess = (ev) => { const g = ev.target.result.transaction('s').objectStore('s').get('k');
                g.onsuccess = () => { __out = String(g.result); }; };";
        assert_eq!(js(&mut m, tab, read), "undefined", "IndexedDB leaked across origins");
    }

    // And the first origin still has its own data.
    open(&mut m, t, &format!("http://127.0.0.1:{a}/"));
    assert_eq!(js(&mut m, t, "__out = localStorage.getItem('k');"), "A-secret");
}

#[test]
fn cookies_are_sent_only_to_the_host_that_set_them() {
    let (a, a_seen) = serve(Some("session=A-secret; Path=/"));
    let (b, b_seen) = serve(None);
    let mut m = TabManager::new();
    let t = m.create_tab(false, 320, 480);
    open(&mut m, t, &format!("http://127.0.0.1:{a}/"));
    assert!(js(&mut m, t, "__out = document.cookie;").contains("session=A-secret"), "the setting host sees it");
    js(&mut m, t, "document.cookie = 'script=A-too; path=/'; __out = 1;");

    // Same host again: both cookies go back.
    open(&mut m, t, &format!("http://127.0.0.1:{a}/again"));
    let again = a_seen.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(again.contains("session=A-secret") && again.contains("script=A-too"), "{again}");

    // Another host: none of them.
    open(&mut m, t, &format!("http://localhost:{b}/"));
    let other = b_seen.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(!other.is_empty(), "the other host was reached");
    assert!(!other.contains("A-secret") && !other.contains("A-too"), "cookie leaked to another host: {other}");
    assert_eq!(js(&mut m, t, "__out = document.cookie;"), "", "another host's page sees no cookies");
}

#[test]
fn private_tabs_share_no_cookies_or_storage_with_normal_tabs() {
    let (a, a_seen) = serve(Some("session=normal-secret; Path=/"));
    let mut m = TabManager::new();
    let normal = m.create_tab(false, 320, 480);
    open(&mut m, normal, &format!("http://127.0.0.1:{a}/"));
    js(&mut m, normal, "localStorage.setItem('k', 'normal-secret'); __out = 1;");

    let private = m.create_tab(true, 320, 480);
    open(&mut m, private, &format!("http://127.0.0.1:{a}/second"));
    let sent = a_seen.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(sent.starts_with("GET /second"), "{sent}");
    assert!(!sent.contains("normal-secret"), "the private tab sent the normal tab's cookie: {sent}");
    assert_eq!(js(&mut m, private, "__out = localStorage.getItem('k');"), "null");

    // What the private tab writes never reaches normal tabs.
    js(&mut m, private, "localStorage.setItem('p', 'private-secret'); document.cookie = 'p=private-secret'; __out = 1;");
    let later = m.create_tab(false, 320, 480);
    open(&mut m, later, &format!("http://127.0.0.1:{a}/third"));
    let sent = a_seen.lock().unwrap().last().cloned().unwrap_or_default();
    assert!(!sent.contains("private-secret"), "{sent}");
    assert_eq!(js(&mut m, later, "__out = localStorage.getItem('p');"), "null");
}
