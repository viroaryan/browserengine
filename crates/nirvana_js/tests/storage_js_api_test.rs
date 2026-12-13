//! End-to-end JS API tests for `indexedDB`, `IDBKeyRange`, `caches` (`CacheStorage`/`Cache`),
//! and `navigator.storage` (`estimate`, `persist`, `persisted`, `getDirectory` OPFS).

use std::cell::RefCell;
use std::rc::Rc;

use nirvana_js::{JsRuntime, StorageBackend};

fn make_runtime(origin: &str, url: &str) -> JsRuntime {
    JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        origin,
        Rc::new(RefCell::new(nirvana_net::cookie::CookieJar::new())),
        url,
    )
}

#[test]
fn js_indexeddb_full_upgrade_crud_index_cursor_and_abort() {
    let mut rt = make_runtime("https://idb.nirvana.test", "https://idb.nirvana.test/");
    rt.eval(
        r#"
        globalThis.__log = [];
        const req = indexedDB.open('todos', 1);
        req.onupgradeneeded = function(ev) {
            const db = ev.target.result;
            const store = db.createObjectStore('tasks', { keyPath: 'id', autoIncrement: true });
            store.createIndex('by_done', 'done', { unique: false });
            store.createIndex('by_tag', 'tags', { multiEntry: true });
        };
        req.onsuccess = function(ev) {
            const db = ev.target.result;
            const tx = db.transaction(['tasks'], 'readwrite');
            const st = tx.objectStore('tasks');
            st.add({ title: 'Build WASM', done: 1, tags: ['core', 'jit'] });
            st.add({ title: 'Build IDB', done: 1, tags: ['core', 'storage'] });
            st.add({ title: 'Build WebGL', done: 0, tags: ['gpu'] });
            tx.oncomplete = function() {
                const rtx = db.transaction(['tasks'], 'readonly');
                const rst = rtx.objectStore('tasks');
                rst.count().onsuccess = function(ce) { globalThis.__log.push('count:' + ce.target.result); };
                rst.index('by_tag').getAll(IDBKeyRange.only('core')).onsuccess = function(ge) {
                    globalThis.__log.push('core:' + ge.target.result.map(x => x.title).join('|'));
                };
                const seen = [];
                rst.openCursor(IDBKeyRange.bound(1, 3), 'prev').onsuccess = function(cue) {
                    const cur = cue.target.result;
                    if (cur) {
                        seen.push(cur.key + ':' + cur.value.title);
                        cur.continue();
                    } else {
                        globalThis.__log.push('cursor:' + seen.join(','));
                    }
                };
            };
        };
        "#,
    )
    .expect("idb script ok");
    rt.step_timers(10);

    let out = rt.eval("globalThis.__log.join(' ; ')").unwrap();
    assert_eq!(
        out,
        "count:3 ; core:Build WASM|Build IDB ; cursor:3:Build WebGL,2:Build IDB,1:Build WASM"
    );
}

#[test]
fn js_caches_and_navigator_storage_opfs_end_to_end() {
    let mut rt = make_runtime("https://pwa.nirvana.test", "https://pwa.nirvana.test/index.html");
    rt.eval(
        r#"
        globalThis.__done = null;
        (async () => {
            const cache = await caches.open('static-v1');
            await cache.put('/bundle.js?v=42', {
                status: 200,
                statusText: 'OK',
                headers: { 'Content-Type': 'application/javascript' },
                text: () => Promise.resolve('console.log("cached")')
            });
            const hit = await caches.match('/bundle.js?v=99', { ignoreSearch: true });
            const body = await hit.text();
            const ckeys = await caches.keys();

            // OPFS via navigator.storage.getDirectory()
            const root = await navigator.storage.getDirectory();
            const dir = await root.getDirectoryHandle('notes', { create: true });
            const fh = await dir.getFileHandle('todo.txt', { create: true });
            const w = await fh.createWritable();
            await w.write('Nirvana OPFS works!');
            await w.close();
            const f = await fh.getFile();
            const ftext = await f.text();

            const persisted = await navigator.storage.persist();
            const est = await navigator.storage.estimate();

            globalThis.__done = JSON.stringify({
                body,
                ckeys,
                ftext,
                persisted,
                hasUsage: est.usage > 0 && est.quota > est.usage
            });
        })();
        "#,
    )
    .expect("cache + opfs script ok");
    rt.step_timers(10);

    let res = rt.eval("globalThis.__done").unwrap();
    assert_eq!(
        res,
        r#"{"body":"console.log(\"cached\")","ckeys":["static-v1"],"ftext":"Nirvana OPFS works!","persisted":true,"hasUsage":true}"#
    );
}
