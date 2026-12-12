//! Web notifications and site permissions: the page asks, the user answers once, the
//! answer is remembered per site, and notifications reach the app only when allowed.

use nirvana_html::parse_html;
use nirvana_js::permissions::{is_secure_origin, PageRequests, PermissionState, SitePermissions};
use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::rc::Rc;

struct Page {
    js: JsRuntime,
    store: Rc<RefCell<SitePermissions>>,
    outbox: Rc<RefCell<PageRequests>>,
}

fn page(origin: &str, store: Rc<RefCell<SitePermissions>>) -> Page {
    let dom = Rc::new(RefCell::new(parse_html("<html><body><p>hi</p></body></html>")));
    let mut js = JsRuntime::with_full_context(
        dom,
        Rc::new(RefCell::new(StorageBackend::new())),
        origin,
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("{origin}/app/index.html"),
    );
    let outbox = Rc::new(RefCell::new(PageRequests::new()));
    js.set_permission_stores(store.clone(), outbox.clone());
    Page { js, store, outbox }
}

fn eval(p: &mut Page, code: &str) -> String {
    p.js.eval(code).unwrap_or_else(|e| format!("error: {e}"))
}

fn settle(p: &mut Page) {
    for _ in 0..4 {
        p.js.step_timers(10);
    }
}

#[test]
fn asking_queues_one_prompt_and_the_answer_resolves_the_promise() {
    let store = Rc::new(RefCell::new(SitePermissions::new()));
    let mut p = page("https://chat.example", store);
    assert_eq!(eval(&mut p, "Notification.permission"), "default");
    eval(
        &mut p,
        "window.answers = []; Notification.requestPermission().then(function (s) { answers.push(s); });\
         Notification.requestPermission(function (s) { answers.push('cb:' + s); }); 0",
    );
    let prompts = p.outbox.borrow_mut().take_prompts();
    assert_eq!(prompts, vec![("https://chat.example".to_string(), "notifications".to_string())]);
    assert_eq!(eval(&mut p, "answers.length"), "0", "still waiting for the user");

    p.store.borrow_mut().set("https://chat.example", "notifications", Some(true));
    assert_eq!(eval(&mut p, "__nirvanaPermissionAnswered('notifications')"), "2");
    settle(&mut p);
    assert_eq!(eval(&mut p, "answers.join(',')"), "granted,cb:granted");
    assert_eq!(eval(&mut p, "Notification.permission"), "granted");

    // The same page cannot keep asking.
    eval(&mut p, "Notification.requestPermission(); 0");
    assert!(p.outbox.borrow_mut().take_prompts().is_empty());
}

#[test]
fn notifications_reach_the_app_only_when_allowed() {
    let store = Rc::new(RefCell::new(SitePermissions::new()));
    let mut p = page("https://mail.example", store.clone());
    eval(&mut p, "window.events = []; var n = new Notification('x'); n.onerror = function () { events.push('error'); }; 0");
    settle(&mut p);
    assert_eq!(eval(&mut p, "events.join(',')"), "error");
    assert!(p.outbox.borrow_mut().take_notifications().is_empty());

    store.borrow_mut().set("https://mail.example", "notifications", Some(true));
    eval(
        &mut p,
        "window.events = []; window.n2 = new Notification('New mail', { body: 'From Priya', icon: '/img/logo.png', tag: 'inbox' });\
         n2.onshow = function () { events.push('show'); };\
         n2.addEventListener('click', function () { events.push('click'); });\
         n2.onclose = function () { events.push('close'); }; 0",
    );
    settle(&mut p);
    let notes = p.outbox.borrow_mut().take_notifications();
    assert_eq!(notes.len(), 1);
    let n = &notes[0];
    assert_eq!((n.title.as_str(), n.body.as_str(), n.tag.as_str()), ("New mail", "From Priya", "inbox"));
    assert_eq!(n.icon, "https://mail.example/img/logo.png");
    assert_eq!(eval(&mut p, &format!("__nirvanaNotificationEvent({}, 'click')", n.id)), "true");
    assert_eq!(eval(&mut p, &format!("__nirvanaNotificationEvent({}, 'close')", n.id)), "true");
    assert_eq!(eval(&mut p, &format!("__nirvanaNotificationEvent({}, 'click')", n.id)), "false");
    assert_eq!(eval(&mut p, "events.join(',')"), "show,click,close");

    // A page that closes its own notification tells the app.
    eval(&mut p, "var n3 = new Notification('t'); n3.close(); 0");
    let mut out = p.outbox.borrow_mut();
    assert!(out.take_notifications().is_empty(), "closed before the app took it");
}

#[test]
fn blocked_sites_insecure_pages_and_private_tabs_are_never_asked() {
    let store = Rc::new(RefCell::new(SitePermissions::new()));
    store.borrow_mut().set("https://spam.example", "notifications", Some(false));
    let mut p = page("https://spam.example", store.clone());
    assert_eq!(eval(&mut p, "Notification.permission"), "denied");
    eval(&mut p, "window.r = null; Notification.requestPermission().then(function (s) { r = s; }); 0");
    settle(&mut p);
    assert_eq!(eval(&mut p, "r"), "denied");
    assert!(p.outbox.borrow_mut().take_prompts().is_empty());

    let mut http = page("http://plain.example", store);
    assert_eq!(eval(&mut http, "Notification.permission"), "denied");

    let mut private = page("https://chat.example", Rc::new(RefCell::new(SitePermissions::deny_all())));
    assert_eq!(eval(&mut private, "Notification.permission"), "denied");
    eval(&mut private, "Notification.requestPermission(); 0");
    assert!(private.outbox.borrow_mut().take_prompts().is_empty());
}

#[test]
fn permissions_query_matches_and_fires_change() {
    let store = Rc::new(RefCell::new(SitePermissions::new()));
    let mut p = page("https://news.example", store.clone());
    eval(
        &mut p,
        "window.log = []; navigator.permissions.query({ name: 'notifications' }).then(function (st) {\
           log.push(st.state); st.onchange = function () { log.push('change:' + st.state); }; });\
         navigator.permissions.query({ name: 'geolocation' }).then(function (st) { log.push('geo:' + st.state); });\
         navigator.permissions.query({ name: 'bogus' }).catch(function (e) { log.push('bad:' + e.name); }); 0",
    );
    settle(&mut p);
    store.borrow_mut().set("https://news.example", "notifications", Some(false));
    eval(&mut p, "__nirvanaPermissionAnswered('notifications'); 0");
    settle(&mut p);
    assert_eq!(eval(&mut p, "log.join('|')"), "prompt|geo:denied|bad:TypeError|change:denied");
}

#[test]
fn decisions_save_and_load() {
    let mut s = SitePermissions::new();
    s.set("https://a.example", "notifications", Some(true));
    s.set("https://b.example:8443", "notifications", Some(false));
    s.set("https://c.example", "camera", Some(true));
    let text = s.to_persistent_string();
    let mut loaded = SitePermissions::new();
    assert_eq!(loaded.load_persistent_str(&text), 2);
    assert_eq!(loaded.get("https://a.example", "notifications"), PermissionState::Granted);
    assert_eq!(loaded.get("https://b.example:8443", "notifications"), PermissionState::Denied);
    assert_eq!(loaded.get("https://c.example", "notifications"), PermissionState::Default);
    assert_eq!(SitePermissions::new().load_persistent_str("garbage"), 0);
    assert!(is_secure_origin("http://localhost:3000") && !is_secure_origin("http://evil.localhost.example"));
}

#[test]
fn a_page_cannot_flood_the_notification_shade() {
    let store = Rc::new(RefCell::new(SitePermissions::new()));
    store.borrow_mut().set("https://loop.example", "notifications", Some(true));
    let mut p = page("https://loop.example", store);
    eval(&mut p, "for (var i = 0; i < 500; i++) new Notification('n' + i); 0");
    assert_eq!(p.outbox.borrow_mut().take_notifications().len(), nirvana_js::permissions::MAX_NOTIFICATIONS_PER_PAGE);
}
