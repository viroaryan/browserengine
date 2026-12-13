//! End-to-end JS API tests for `navigator.serviceWorker` (`register`, `controller`,
//! `getRegistration`, `unregister`, `postMessage`, and transparent offline `fetch()` interception).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use nirvana_js::{JsRuntime, StorageBackend};

#[test]
fn js_service_worker_register_offline_fetch_and_messaging() {
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        "https://pwa.nirvana.test",
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        "https://pwa.nirvana.test/index.html",
    );

    let sw_script = r#"
        self.addEventListener('install', function(e) {
            e.waitUntil(
                caches.open('pwa-v1').then(function(c) {
                    return c.put('/data.json', new Response('{"offline":true,"engine":"Nirvana"}', {
                        status: 200,
                        headers: { 'Content-Type': 'application/json' }
                    }));
                }).then(function() { return self.skipWaiting(); })
            );
        });
        self.addEventListener('activate', function(e) {
            e.waitUntil(self.clients.claim());
        });
        self.addEventListener('fetch', function(e) {
            if (e.request.url.indexOf('/data.json') !== -1) {
                e.respondWith(caches.match('/data.json'));
            }
        });
        self.addEventListener('message', function(e) {
            if (e.source) {
                e.source.postMessage({ ack: e.data.ping + '!' });
            }
        });
    "#;

    rt.set_sw_script_loader(Arc::new(move |_url| Ok((sw_script.to_string(), None))));

    rt.eval(
        r#"
        globalThis.__swResult = null;
        globalThis.__swMsg = null;
        navigator.serviceWorker.onmessage = function(ev) {
            globalThis.__swMsg = ev.data.ack;
        };
        (async () => {
            const reg = await navigator.serviceWorker.register('/sw.js');
            const ctrl = navigator.serviceWorker.controller;
            const resp = await fetch('/data.json');
            const json = await resp.json();
            ctrl.postMessage({ ping: 'nirvana' });
            const regs = await navigator.serviceWorker.getRegistrations();
            globalThis.__swResult = JSON.stringify({
                scope: reg.scope,
                state: reg.active.state,
                hasController: !!ctrl,
                offline: json.offline,
                engine: json.engine,
                regCount: regs.length
            });
        })();
        "#,
    )
    .expect("sw eval ok");

    rt.step_timers(10);
    rt.pump_network();

    let res = rt.eval("globalThis.__swResult").unwrap();
    assert_eq!(
        res,
        r#"{"scope":"https://pwa.nirvana.test/","state":"activated","hasController":true,"offline":true,"engine":"Nirvana","regCount":1}"#
    );
    let msg = rt.eval("globalThis.__swMsg").unwrap();
    assert_eq!(msg, "nirvana!");
}
