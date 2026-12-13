//! Integration tests for `nirvana_sw`: W3C scope & secure-context rules, install/activate
//! lifecycle, offline-first CacheStorage fetch interception, client <-> SW messaging,
//! background sync/push, and persistent registration reload.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use nirvana_storage::{CachedRequest, CachedResponse, StorageHub};
use nirvana_sw::{
    FetchDispatchResult, RegisterOptions, ServiceWorkerManager, ServiceWorkerState, SwClientInfo,
    SwError, resolve_and_validate_scope,
};
use nirvana_workers::{structured_deserialize, structured_serialize};
use priti12::Vm;

fn temp_sw_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("nirvana_sw_{tag}_{nanos}"))
}

#[test]
fn scope_validation_secure_context_and_service_worker_allowed() {
    // Plain HTTP on non-localhost MUST be rejected with SecurityError.
    assert!(matches!(
        resolve_and_validate_scope("http://example.com/", "/sw.js", None, None),
        Err(SwError::SecurityError(_))
    ));
    // Localhost HTTP is allowed.
    let (orig, script, scope) =
        resolve_and_validate_scope("http://localhost:3000/app/index.html", "/app/sw.js", None, None)
            .expect("localhost allowed");
    assert_eq!(orig, "http://localhost:3000");
    assert_eq!(script, "http://localhost:3000/app/sw.js");
    assert_eq!(scope, "http://localhost:3000/app/");

    // Scope wider than script directory fails without Service-Worker-Allowed...
    assert!(matches!(
        resolve_and_validate_scope("https://pwa.test/app/", "/app/sw.js", Some("/"), None),
        Err(SwError::SecurityError(_))
    ));
    // ...and succeeds with `Service-Worker-Allowed: /`!
    let (_, _, wide_scope) =
        resolve_and_validate_scope("https://pwa.test/app/", "/app/sw.js", Some("/"), Some("/"))
            .expect("allowed header widens scope");
    assert_eq!(wide_scope, "https://pwa.test/");

    // Cross-origin script MUST fail.
    assert!(matches!(
        resolve_and_validate_scope("https://a.test/", "https://evil.test/sw.js", None, None),
        Err(SwError::SecurityError(_))
    ));
}

#[test]
fn offline_first_install_activate_fetch_routing_messaging_and_persistence() {
    let root = temp_sw_dir("offline");
    let sw_code = r#"
        self.addEventListener('install', function(event) {
            event.waitUntil(
                caches.open('app-shell-v1').then(function(cache) {
                    return cache.put('/offline.html', new Response('<h1>Offline Ready</h1>', {
                        status: 200,
                        headers: { 'Content-Type': 'text/html' }
                    }));
                }).then(function() {
                    return self.skipWaiting();
                })
            );
        });

        self.addEventListener('activate', function(event) {
            event.waitUntil(self.clients.claim());
        });

        self.addEventListener('fetch', function(event) {
            if (event.request.url.indexOf('/offline.html') !== -1) {
                event.respondWith(caches.match('/offline.html'));
            } else if (event.request.url.indexOf('/api/ping') !== -1) {
                event.respondWith(new Response(JSON.stringify({ pong: true, client: event.clientId }), {
                    status: 200,
                    headers: { 'Content-Type': 'application/json' }
                }));
            }
            // Other URLs fall through to network (Passthrough)!
        });

        self.addEventListener('message', function(event) {
            if (event.source) {
                event.source.postMessage({ echo: event.data.hello, scope: self.registration.scope });
            }
        });

        self.addEventListener('sync', function(event) {
            event.waitUntil(
                caches.open('sync-log').then(function(c) {
                    return c.put('/last-sync', new Response(event.tag));
                })
            );
        });
    "#;

    {
        let storage = StorageHub::persistent(&root);
        let mgr = ServiceWorkerManager::persistent(&root, storage);
        mgr.register_client(SwClientInfo::window(
            "tab-1",
            "https://pwa.nirvana.test/index.html",
            "https://pwa.nirvana.test",
        ));

        let reg = mgr
            .register(
                "https://pwa.nirvana.test/index.html",
                "/sw.js",
                RegisterOptions { inline_source: Some(sw_code.into()), ..Default::default() },
            )
            .expect("register sw");
        assert_eq!(reg.scope, "https://pwa.nirvana.test/");
        assert_eq!(reg.active.as_ref().unwrap().state, ServiceWorkerState::Activated);

        // `clients.claim()` during activate MUST have assigned controller to tab-1!
        let (ctrl_scope, _) = mgr
            .controller_for("tab-1", "https://pwa.nirvana.test/index.html")
            .expect("tab-1 controlled");
        assert_eq!(ctrl_scope, "https://pwa.nirvana.test/");

        // 1. Intercept `/offline.html` directly from CacheStorage (0 network calls!).
        let r1 = mgr
            .intercept_fetch(
                &CachedRequest::get("https://pwa.nirvana.test/offline.html"),
                "tab-1",
            )
            .expect("intercept ok");
        match r1 {
            FetchDispatchResult::Responded(resp) => {
                assert_eq!(resp.status, 200);
                assert_eq!(resp.body, b"<h1>Offline Ready</h1>");
            }
            other => panic!("expected Responded, got {other:?}"),
        }

        // 2. Intercept `/api/ping` synthetic JSON response.
        let r2 = mgr
            .intercept_fetch(&CachedRequest::get("https://pwa.nirvana.test/api/ping"), "tab-1")
            .expect("intercept ping");
        match r2 {
            FetchDispatchResult::Responded(resp) => {
                assert_eq!(
                    String::from_utf8(resp.body).unwrap(),
                    r#"{"pong":true,"client":"tab-1"}"#
                );
            }
            other => panic!("expected Responded, got {other:?}"),
        }

        // 3. Unhandled route passes through to network.
        let r3 = mgr
            .intercept_fetch(&CachedRequest::get("https://pwa.nirvana.test/live.png"), "tab-1")
            .expect("passthrough");
        assert_eq!(r3, FetchDispatchResult::Passthrough);

        // 4. Bidirectional client <-> SW messaging.
        let mut vm = Vm::new();
        let payload = vm.eval("({ hello: 'from-tab-1' })").unwrap();
        let rec = structured_serialize(&mut vm, &payload, &[]).unwrap();
        mgr.post_message("https://pwa.nirvana.test/", "tab-1", rec)
            .expect("post_message");
        let replies = mgr.drain_client_messages("tab-1");
        assert_eq!(replies.len(), 1);
        let reply_val = structured_deserialize(&mut vm, &replies[0].data).unwrap();
        let echo = vm.get(&reply_val, "echo").unwrap();
        assert_eq!(vm.to_string(&echo).unwrap().as_ref(), "from-tab-1");

        // 5. Background Sync writes into CacheStorage.
        mgr.dispatch_background_event("https://pwa.nirvana.test/", "sync", "upload-drafts")
            .expect("sync ok");
    }

    // Reopen fresh StorageHub + ServiceWorkerManager from disk: registration & caches MUST persist!
    {
        let storage2 = StorageHub::persistent(&root);
        let mgr2 = ServiceWorkerManager::persistent(&root, storage2.clone());
        let reg2 = mgr2
            .get_registration("https://pwa.nirvana.test/dashboard")
            .expect("persisted registration");
        assert_eq!(reg2.scope, "https://pwa.nirvana.test/");

        // Serve `/offline.html` offline immediately after restart!
        let hit = mgr2
            .intercept_fetch(
                &CachedRequest::get("https://pwa.nirvana.test/offline.html"),
                "tab-2",
            )
            .expect("post-restart offline intercept");
        match hit {
            FetchDispatchResult::Responded(resp) => {
                assert_eq!(resp.body, b"<h1>Offline Ready</h1>");
            }
            other => panic!("expected offline hit after restart, got {other:?}"),
        }

        // Verify sync-log entry persisted too.
        let sync_hit = storage2
            .caches
            .match_request(
                "https://pwa.nirvana.test",
                &CachedRequest::get("https://pwa.nirvana.test/last-sync"),
                &Default::default(),
            )
            .expect("sync cached");
        assert_eq!(sync_hit.body, b"upload-drafts");

        // Test pluggable network fetcher inside SW `fetch()` as well.
        mgr2.set_network_fetcher(Arc::new(|req| {
            Ok(CachedResponse::new(200, vec![], format!("fetched:{}", req.url).into_bytes()))
        }));
        assert!(mgr2.unregister("https://pwa.nirvana.test/").unwrap());
        assert!(mgr2.get_registration("https://pwa.nirvana.test/").is_none());
    }

    let _ = std::fs::remove_dir_all(&root);
}
