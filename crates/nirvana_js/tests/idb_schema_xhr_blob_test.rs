//! IndexedDB schema attributes (Dexie reads `objectStoreNames.contains`, a store's
//! `keyPath`, `autoIncrement` and `indexNames`, and each index's attributes) and
//! XMLHttpRequest on blob: URLs (axios on `URL.createObjectURL` links).
use std::cell::RefCell;
use std::rc::Rc;

use nirvana_html::parse_html;
use nirvana_js::runtime::JsRuntime;

#[test]
fn store_schema_and_blob_xhr() {
    let mut rt = JsRuntime::new();
    rt.set_url("https://example.com/");
    rt.bind_dom(Rc::new(RefCell::new(parse_html("<html><body></body></html>")))).unwrap();
    rt.eval(
        r#"
        globalThis.out = [];
        var req = indexedDB.open('shop', 1);
        req.onupgradeneeded = function () {
          var db = req.result;
          var s = db.createObjectStore('items', { keyPath: 'id', autoIncrement: true });
          s.createIndex('by_price', 'price', { unique: false });
          s.createIndex('by_tags', 'tags', { multiEntry: true });
          db.createObjectStore('notes');
          var tx = req.transaction;
          out.push(db.objectStoreNames.contains('items'), db.objectStoreNames.item(0), tx.objectStoreNames.contains('notes'));
          out.push(s.keyPath, s.autoIncrement, Array.from(s.indexNames).join('/'), s.indexNames.contains('by_tags'));
          var i = s.index('by_tags');
          out.push(i.keyPath, i.unique, i.multiEntry, tx.objectStore('notes').keyPath === null, tx.objectStore('notes').autoIncrement);
        };
        var x = new XMLHttpRequest();
        x.open('GET', URL.createObjectURL(new Blob(['{"n":3}'], { type: 'application/json' })));
        x.responseType = 'json';
        x.onload = function () { out.push('xhr ' + x.status + ' ' + x.response.n + ' ' + x.getResponseHeader('content-type')); };
        x.send();
        "#,
    )
    .unwrap();
    for _ in 0..20 {
        rt.step_timers(10);
    }
    assert_eq!(
        rt.eval("out.join(',')").unwrap(),
        "true,items,true,id,true,by_price/by_tags,true,tags,false,true,true,false,xhr 200 3 application/json"
    );
}
