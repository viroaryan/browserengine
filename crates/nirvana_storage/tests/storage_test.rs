//! Integration tests for `nirvana_storage`: IndexedDB v2/v3, CacheStorage, OPFS,
//! QuotaManager, and CRC-32 `NSDB` disk persistence / WAL torn-write recovery.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use nirvana_storage::wal::{append_wal_frame, read_wal_frames};
use nirvana_storage::{
    CacheQueryOptions, CachedRequest, CachedResponse, CursorDirection, IdbKey, IdbKeyRange,
    IndexOptions, KeyPath, ObjectStoreOptions, OpfsKind, StorageError, StorageHub, TransactionMode,
};
use nirvana_workers::structured_serialize;
use priti12::Vm;

fn temp_storage_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("nirvana_storage_{tag}_{nanos}"))
}

fn ser(vm: &mut Vm, js: &str) -> nirvana_workers::SerializedRecord {
    let v = vm.eval(js).expect("js eval");
    structured_serialize(vm, &v, &[]).expect("serialize")
}

#[test]
fn idb_key_total_ordering_key_range_and_binary_codec() {
    assert!(IdbKey::number(f64::NAN).is_err());
    assert!(IdbKey::date(f64::NAN).is_err());
    assert_eq!(IdbKey::number(-0.0).unwrap(), IdbKey::number(0.0).unwrap());

    // Spec precedence: Number < Date < String < Binary < Array.
    let ordered = vec![
        IdbKey::number(-10.0).unwrap(),
        IdbKey::number(0.0).unwrap(),
        IdbKey::number(42.5).unwrap(),
        IdbKey::date(1_700_000_000_000.0).unwrap(),
        IdbKey::string("A"),
        IdbKey::string("a"),
        IdbKey::string("नमस्ते"),
        IdbKey::binary(vec![0x01, 0x02]),
        IdbKey::binary(vec![0x01, 0x03]),
        IdbKey::array(vec![IdbKey::number(1.0).unwrap(), IdbKey::string("a")]).unwrap(),
        IdbKey::array(vec![IdbKey::number(1.0).unwrap(), IdbKey::string("b")]).unwrap(),
    ];
    for w in ordered.windows(2) {
        assert!(w[0] < w[1], "expected {:?} < {:?}", w[0], w[1]);
    }

    // Binary encode/decode roundtrip for every key type.
    for k in &ordered {
        let mut buf = Vec::new();
        k.encode(&mut buf);
        let mut pos = 0;
        let dec = IdbKey::decode(&buf, &mut pos).expect("decode key");
        assert_eq!(&dec, k);
        assert_eq!(pos, buf.len());
    }

    // IDBKeyRange validation & inclusion.
    assert!(
        IdbKeyRange::bound(
            IdbKey::number(10.0).unwrap(),
            IdbKey::number(5.0).unwrap(),
            false,
            false
        )
        .is_err()
    );
    assert!(
        IdbKeyRange::bound(
            IdbKey::number(5.0).unwrap(),
            IdbKey::number(5.0).unwrap(),
            true,
            false
        )
        .is_err()
    );
    let r = IdbKeyRange::bound(
        IdbKey::number(2.0).unwrap(),
        IdbKey::number(5.0).unwrap(),
        true,
        false,
    )
    .unwrap();
    assert!(!r.includes(&IdbKey::number(2.0).unwrap()));
    assert!(r.includes(&IdbKey::number(3.0).unwrap()));
    assert!(r.includes(&IdbKey::number(5.0).unwrap()));
    assert!(!r.includes(&IdbKey::number(6.0).unwrap()));
}

#[test]
fn idb_crud_indexes_multientry_cursors_and_tx_rollback() {
    let hub = StorageHub::in_memory();
    let origin = "https://app.nirvana.test";
    let mut vm = Vm::new();

    // Open v1 -> versionchange transaction.
    let open = hub.idb.open(origin, "notes", Some(1)).expect("open v1");
    assert_eq!(open.old_version, 0);
    assert_eq!(open.new_version, 1);
    let utx = open.upgrade_tx.expect("upgrade tx");

    hub.idb
        .create_object_store(
            utx,
            "items",
            ObjectStoreOptions {
                key_path: Some(KeyPath::single("id").unwrap()),
                auto_increment: true,
            },
        )
        .expect("create store");
    hub.idb
        .create_index(
            utx,
            "items",
            "by_email",
            KeyPath::single("email").unwrap(),
            IndexOptions { unique: true, multi_entry: false },
        )
        .expect("unique index");
    hub.idb
        .create_index(
            utx,
            "items",
            "by_tag",
            KeyPath::single("tags").unwrap(),
            IndexOptions { unique: false, multi_entry: true },
        )
        .expect("multiEntry index");
    hub.idb.commit_tx(utx).expect("commit v1");

    // Version downgrade MUST throw VersionError.
    assert!(matches!(
        hub.idb.open(origin, "notes", Some(1)).map(|r| r.upgrade_tx),
        Ok(None)
    ));
    let up2 = hub.idb.open(origin, "notes", Some(2)).unwrap().upgrade_tx.unwrap();
    hub.idb.commit_tx(up2).unwrap();
    assert!(matches!(
        hub.idb.open(origin, "notes", Some(1)),
        Err(StorageError::VersionError(_))
    ));

    // Insert 3 records with autoIncrement keyPath injection.
    let tx = hub
        .idb
        .begin_tx(origin, "notes", &["items".into()], TransactionMode::ReadWrite)
        .unwrap();
    let k1 = hub
        .idb
        .add(tx, "items", ser(&mut vm, "({ email: 'a@x.io', tags: ['rust', 'web'] })"), None)
        .unwrap();
    let k2 = hub
        .idb
        .add(tx, "items", ser(&mut vm, "({ email: 'b@x.io', tags: ['rust', 'gpu'] })"), None)
        .unwrap();
    let k3 = hub
        .idb
        .add(tx, "items", ser(&mut vm, "({ email: 'c@x.io', tags: ['web'] })"), None)
        .unwrap();
    assert_eq!(k1, IdbKey::Number(1.0));
    assert_eq!(k2, IdbKey::Number(2.0));
    assert_eq!(k3, IdbKey::Number(3.0));

    // Unique index MUST reject duplicate email without corrupting store!
    let dup = hub.idb.add(
        tx,
        "items",
        ser(&mut vm, "({ email: 'a@x.io', tags: ['dup'] })"),
        None,
    );
    assert!(matches!(dup, Err(StorageError::ConstraintError(_))));
    assert_eq!(hub.idb.count(tx, "items", &IdbKeyRange::all()).unwrap(), 3);
    hub.idb.commit_tx(tx).unwrap();

    // Test transactional abort rollback: mutate & clear, then abort -> data MUST remain intact!
    let abort_tx = hub
        .idb
        .begin_tx(origin, "notes", &["items".into()], TransactionMode::ReadWrite)
        .unwrap();
    hub.idb.clear(abort_tx, "items").unwrap();
    assert_eq!(hub.idb.count(abort_tx, "items", &IdbKeyRange::all()).unwrap(), 0);
    hub.idb.abort_tx(abort_tx).unwrap();

    // ReadOnly transaction verifies rollback preserved all 3 records + multiEntry index + cursors.
    let rtx = hub
        .idb
        .begin_tx(origin, "notes", &["items".into()], TransactionMode::ReadOnly)
        .unwrap();
    assert_eq!(hub.idb.count(rtx, "items", &IdbKeyRange::all()).unwrap(), 3);
    assert_eq!(
        hub.idb
            .index_count(rtx, "items", "by_tag", &IdbKeyRange::only(IdbKey::string("rust")))
            .unwrap(),
        2
    );

    // Cursor: PrevUnique on by_tag -> ['web', 'rust', 'gpu'] (deduplicated, descending!).
    let mut cur = hub
        .idb
        .open_cursor(
            rtx,
            "items",
            Some("by_tag"),
            &IdbKeyRange::all(),
            CursorDirection::PrevUnique,
            true,
        )
        .unwrap();
    let mut seen_tags = Vec::new();
    while let Some(row) = cur.current() {
        seen_tags.push(row.key.clone());
        cur.continue_to(None).unwrap();
    }
    assert_eq!(
        seen_tags,
        vec![IdbKey::string("web"), IdbKey::string("rust"), IdbKey::string("gpu")]
    );

    // Cursor: Next on by_tag with continuePrimaryKey.
    let mut cur2 = hub
        .idb
        .open_cursor(
            rtx,
            "items",
            Some("by_tag"),
            &IdbKeyRange::all(),
            CursorDirection::Next,
            false,
        )
        .unwrap();
    assert_eq!(cur2.current().unwrap().key, IdbKey::string("gpu"));
    cur2.continue_primary_key(&IdbKey::string("rust"), &IdbKey::Number(2.0))
        .unwrap();
    assert_eq!(cur2.current().unwrap().key, IdbKey::string("rust"));
    assert_eq!(cur2.current().unwrap().primary_key, IdbKey::Number(2.0));
    hub.idb.commit_tx(rtx).unwrap();
}

#[test]
fn persistence_cache_vary_opfs_quota_and_wal_torn_tail_recovery() {
    let root = temp_storage_dir("full");
    let origin = "https://pwa.nirvana.test";
    let mut vm = Vm::new();

    {
        let hub = StorageHub::persistent(&root);
        // 1. Persist an IndexedDB database.
        let utx = hub.idb.open(origin, "appdb", Some(1)).unwrap().upgrade_tx.unwrap();
        hub.idb
            .create_object_store(utx, "kv", ObjectStoreOptions::default())
            .unwrap();
        hub.idb
            .put(utx, "kv", ser(&mut vm, "({ msg: 'survives restart' })"), Some(IdbKey::string("k1")))
            .unwrap();
        hub.idb.commit_tx(utx).unwrap();

        // 2. Persist CacheStorage with Vary: Accept-Encoding.
        hub.caches.open(origin, "v1").unwrap();
        let req_br = CachedRequest::new(
            "https://pwa.nirvana.test/app.js?v=1",
            "GET",
            vec![("Accept-Encoding".into(), "br".into())],
        );
        let resp_br = CachedResponse::new(
            200,
            vec![
                ("Content-Type".into(), "application/javascript".into()),
                ("Vary".into(), "Accept-Encoding".into()),
            ],
            b"console.log('br')".to_vec(),
        );
        hub.caches.put(origin, "v1", req_br, resp_br).unwrap();

        // Reject 206 Partial Content and Vary: * per spec.
        assert!(
            hub.caches
                .put(
                    origin,
                    "v1",
                    CachedRequest::get("https://pwa.nirvana.test/part"),
                    CachedResponse::new(206, vec![], vec![1, 2])
                )
                .is_err()
        );
        assert!(
            hub.caches
                .put(
                    origin,
                    "v1",
                    CachedRequest::get("https://pwa.nirvana.test/star"),
                    CachedResponse::new(200, vec![("Vary".into(), "*".into())], vec![])
                )
                .is_err()
        );

        // 3. Persist OPFS directory + file + random-access write_at + truncate.
        let sub = hub.opfs.get_directory(origin, &[], "docs", true).unwrap();
        let file = hub.opfs.get_file(origin, &sub, "hello.txt", true).unwrap();
        hub.opfs.write_file(origin, &file, b"Hello World".to_vec()).unwrap();
        hub.opfs.write_at(origin, &file, 6, b"Nirvana!").unwrap();
        assert!(hub.opfs.get_file(origin, &[], "../escape", true).is_err());
    }

    // Reopen fresh StorageHub from disk and verify everything survived with CRC integrity!
    {
        let hub2 = StorageHub::persistent(&root);
        let rtx = hub2
            .idb
            .begin_tx(origin, "appdb", &["kv".into()], TransactionMode::ReadOnly)
            .unwrap();
        let got = hub2
            .idb
            .get(rtx, "kv", &IdbKeyRange::only(IdbKey::string("k1")))
            .unwrap()
            .expect("persisted IDB record");
        let val = nirvana_workers::structured_deserialize(&mut vm, &got).unwrap();
        let msg = vm.get(&val, "msg").unwrap();
        assert_eq!(vm.to_string(&msg).unwrap().as_ref(), "survives restart");
        hub2.idb.commit_tx(rtx).unwrap();

        // CacheStorage Vary check: gzip request misses without ignoreVary, hits with ignoreVary + ignoreSearch!
        let req_gz = CachedRequest::new(
            "https://pwa.nirvana.test/app.js?v=999",
            "GET",
            vec![("Accept-Encoding".into(), "gzip".into())],
        );
        assert!(hub2.caches.match_request(origin, &req_gz, &CacheQueryOptions::default()).is_none());
        let hit = hub2
            .caches
            .match_request(
                origin,
                &req_gz,
                &CacheQueryOptions { ignore_search: true, ignore_vary: true, ..Default::default() },
            )
            .expect("cache hit with ignoreSearch + ignoreVary");
        assert_eq!(hit.body, b"console.log('br')");

        // OPFS survived restart with exact bytes!
        let entries = hub2.opfs.list_entries(origin, &["docs".into()]).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, OpfsKind::File);
        let (bytes, _) = hub2.opfs.read_file(origin, &["docs".into(), "hello.txt".into()]).unwrap();
        assert_eq!(bytes, b"Hello Nirvana!");

        // QuotaManager estimate & persist!
        let est = hub2.estimate(origin, 1024);
        assert!(est.usage > 1024);
        assert!(est.usage_details.indexed_db > 0);
        assert!(est.usage_details.caches > 0);
        assert!(est.usage_details.opfs > 0);
        assert!(hub2.quota.request_persist(origin));
        assert!(hub2.quota.is_persisted(origin));
        assert!(!hub2.quota.request_persist("http://insecure.example"));
    }

    // Verify WAL torn-tail crash recovery.
    let wal_path = root.join("test.wal");
    append_wal_frame(&wal_path, b"frame-1").unwrap();
    append_wal_frame(&wal_path, b"frame-2").unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&wal_path).unwrap();
        f.write_all(&[0xFF, 0x00, 0x12]).unwrap(); // simulated crash mid-write
    }
    let (frames, had_torn) = read_wal_frames(&wal_path).unwrap();
    assert!(had_torn);
    assert_eq!(frames, vec![b"frame-1".to_vec(), b"frame-2".to_vec()]);

    let _ = std::fs::remove_dir_all(&root);
}
