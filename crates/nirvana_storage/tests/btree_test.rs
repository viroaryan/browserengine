//! Comprehensive stress & integrity tests for `nirvana_storage::btree` (sovereign 4096-byte paged B+Tree).
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Bound;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use nirvana_storage::{
    BTreeConfig, BTreeEngine, BTreeWriteBatch, CompositeKeyEncoder, PAGE_SIZE, SharedBTree,
    StorageError,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_btree_path(tag: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir().join(format!("nirvana_btree_{tag}_{pid}_{n}.nbt"))
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

#[test]
fn test_stress_5000_inserts_random_deletes_and_invariant_audits() {
    let mut tree = BTreeEngine::in_memory().unwrap();
    let mut oracle = BTreeMap::<Vec<u8>, Vec<u8>>::new();
    let mut rng = Lcg::new(0x5EED_CAFE_1234_5678);

    // Insert 5,500 pseudo-random keys (triggers multi-level internal & leaf splits)
    let total = 5_500usize;
    let mut keys = Vec::with_capacity(total);
    for i in 0..total {
        let r = rng.next_u64();
        let key = format!("k:{r:016x}:{i:05}").into_bytes();
        let val = format!(
            "payload-{i:06}-{:016x}-record-body-for-multi-level-btree-fanout-exercise-0123456789",
            r
        )
        .into_bytes();
        assert_eq!(tree.insert(&key, &val).unwrap(), oracle.insert(key.clone(), val));
        keys.push(key);
    }

    assert_eq!(tree.len(), total as u64);
    assert!(tree.height() >= 3, "5,500 entries should build height >= 3 (got {})", tree.height());
    let audit_full = tree.verify_invariants().unwrap();
    assert_eq!(audit_full.entry_count, total as u64);

    // Spot-check all 5,500 keys + update 500 keys
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(tree.get(k).unwrap().as_deref(), Some(oracle[k].as_slice()));
        if i % 11 == 0 {
            let new_val = format!("updated-value-{i}").into_bytes();
            let old = tree.insert(k, &new_val).unwrap();
            assert_eq!(old.as_deref(), Some(oracle[k].as_slice()));
            oracle.insert(k.clone(), new_val);
        }
    }

    // Shuffle keys and delete 4,800 of them (87% deletion -> heavy borrow, merge & root collapse)
    let mut del_order = keys.clone();
    for i in (1..del_order.len()).rev() {
        let j = (rng.next_u64() as usize) % (i + 1);
        del_order.swap(i, j);
    }

    for (idx, k) in del_order.iter().take(4_800).enumerate() {
        let removed = tree.remove(k).unwrap();
        let expected = oracle.remove(k);
        assert_eq!(removed, expected, "mismatch removing key #{idx}");
        if idx % 1_200 == 1_199 {
            let audit = tree.verify_invariants().unwrap();
            assert_eq!(audit.entry_count, oracle.len() as u64);
        }
    }

    let stats = tree.stats();
    assert!(stats.leaf_splits > 50);
    assert!(stats.borrows + stats.merges > 20);
    assert!(stats.free_pages > 0, "freed pages should be tracked in free list");

    let audit_after = tree.verify_invariants().unwrap();
    assert_eq!(audit_after.entry_count, oracle.len() as u64);

    // Verify full forward range scan matches oracle exactly
    let scanned = tree.range(Bound::Unbounded, Bound::Unbounded).unwrap().collect_all().unwrap();
    let expected_all: Vec<(Vec<u8>, Vec<u8>)> =
        oracle.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    assert_eq!(scanned, expected_all);

    // Delete remaining keys down to completely empty tree
    for k in del_order.iter().skip(4_800) {
        assert_eq!(tree.remove(k).unwrap(), oracle.remove(k));
    }
    assert!(tree.is_empty());
    assert_eq!(tree.height(), 0);
    let audit_empty = tree.verify_invariants().unwrap();
    assert_eq!(audit_empty.entry_count, 0);
}

#[test]
fn test_forward_reverse_range_and_prefix_scans() {
    let mut tree = BTreeEngine::in_memory().unwrap();
    for i in 0..600u32 {
        let k = format!("item/{:04}", i).into_bytes();
        let v = format!("val-{i}").into_bytes();
        tree.insert(&k, &v).unwrap();
    }
    for i in 0..100u32 {
        let k = format!("other/{:04}", i).into_bytes();
        let v = format!("oth-{i}").into_bytes();
        tree.insert(&k, &v).unwrap();
    }

    // Forward inclusive/exclusive bounds
    let fwd = tree
        .range(Bound::Included(b"item/0100".as_slice()), Bound::Excluded(b"item/0125".as_slice()))
        .unwrap()
        .collect_all()
        .unwrap();
    assert_eq!(fwd.len(), 25);
    assert_eq!(fwd.first().unwrap().0, b"item/0100");
    assert_eq!(fwd.last().unwrap().0, b"item/0124");

    // Reverse range scan
    let rev = tree
        .rev_range(
            Bound::Excluded(b"item/0099".as_slice()),
            Bound::Included(b"item/0124".as_slice()),
        )
        .unwrap()
        .collect_all()
        .unwrap();
    let mut rev_flipped = rev;
    rev_flipped.reverse();
    assert_eq!(rev_flipped, fwd);

    // Prefix scan
    let pref = tree.prefix_scan(b"other/", None).unwrap();
    assert_eq!(pref.len(), 100);
    assert_eq!(pref[0].0, b"other/0000");
    assert_eq!(pref[99].0, b"other/0099");

    let pref_lim = tree.prefix_scan(b"item/", Some(10)).unwrap();
    assert_eq!(pref_lim.len(), 10);

    assert_eq!(tree.min_entry().unwrap().unwrap().0, b"item/0000");
    assert_eq!(tree.max_entry().unwrap().unwrap().0, b"other/0099");
}

#[test]
fn test_large_overflow_values_reopen_and_delete() {
    let path = temp_btree_path("overflow");
    let big_val_1: Vec<u8> = (0..12_345).map(|i| (i % 251) as u8).collect();
    let big_val_2: Vec<u8> = (0..25_000).map(|i| ((i * 7) % 253) as u8).collect();

    {
        let mut tree = BTreeEngine::open(&path).unwrap();
        tree.insert(b"blob-1", &big_val_1).unwrap();
        tree.insert(b"blob-2", &big_val_2).unwrap();
        tree.insert(b"small", b"tiny").unwrap();
        assert_eq!(tree.get(b"blob-1").unwrap().as_deref(), Some(big_val_1.as_slice()));
        assert_eq!(tree.get(b"blob-2").unwrap().as_deref(), Some(big_val_2.as_slice()));
        let audit = tree.verify_invariants().unwrap();
        assert!(audit.overflow_pages >= 9);
        tree.flush().unwrap();
    }

    // Reopen from disk and verify overflow values + update + delete reclaim overflow pages
    {
        let mut tree = BTreeEngine::open(&path).unwrap();
        assert_eq!(tree.get(b"blob-1").unwrap().as_deref(), Some(big_val_1.as_slice()));
        assert_eq!(tree.get(b"blob-2").unwrap().as_deref(), Some(big_val_2.as_slice()));
        assert_eq!(tree.get(b"small").unwrap().as_deref(), Some(b"tiny".as_slice()));

        let prev = tree.remove(b"blob-2").unwrap();
        assert_eq!(prev.as_deref(), Some(big_val_2.as_slice()));
        let audit = tree.verify_invariants().unwrap();
        assert_eq!(audit.entry_count, 2);
        assert!(audit.free_pages >= 6);
        tree.flush().unwrap();
    }

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_disk_reopen_5000_keys_and_crc32_crash_integrity() {
    let path = temp_btree_path("persist_crc");
    let count = 5_000usize;

    {
        let mut tree = BTreeEngine::open_with_config(
            &path,
            BTreeConfig { cache_capacity_pages: 16, fsync_on_flush: true },
        )
        .unwrap();
        for i in 0..count {
            let k = format!("doc:{i:06}").into_bytes();
            let v = format!("body-content-{i:06}").into_bytes();
            tree.insert(&k, &v).unwrap();
        }
        tree.flush().unwrap();
        let st = tree.stats();
        assert!(st.cache_evictions > 0, "tiny 16-page cache must exercise LRU eviction");
    }

    // Reopen with cold cache and verify all 5,000 keys + structural audit
    {
        let mut tree = BTreeEngine::open(&path).unwrap();
        assert_eq!(tree.len(), count as u64);
        let audit = tree.verify_invariants().unwrap();
        assert_eq!(audit.entry_count, count as u64);
        for i in (0..count).step_by(7) {
            let k = format!("doc:{i:06}").into_bytes();
            let expected = format!("body-content-{i:06}").into_bytes();
            assert_eq!(tree.get(&k).unwrap().as_deref(), Some(expected.as_slice()));
        }
    }

    // Corrupt a single byte in Page 1 (data page) on disk and verify CRC-32 catches it!
    {
        let mut f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        f.seek(SeekFrom::Start(PAGE_SIZE as u64 + 40)).unwrap();
        let mut byte = [0u8; 1];
        f.read_exact(&mut byte).unwrap();
        byte[0] ^= 0xFF;
        f.seek(SeekFrom::Start(PAGE_SIZE as u64 + 40)).unwrap();
        f.write_all(&byte).unwrap();
        f.sync_all().unwrap();
    }

    {
        let mut tree = BTreeEngine::open(&path).unwrap();
        let err = tree.verify_invariants().unwrap_err();
        assert!(
            matches!(err, StorageError::IoError(ref msg) if msg.contains("CRC-32 mismatch")),
            "expected CRC-32 mismatch error, got {err:?}"
        );
    }

    // Corrupt Page 0 (meta page) and verify open() itself rejects it!
    {
        let mut f = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        f.seek(SeekFrom::Start(10)).unwrap();
        let mut byte = [0u8; 1];
        f.read_exact(&mut byte).unwrap();
        byte[0] ^= 0x01;
        f.seek(SeekFrom::Start(10)).unwrap();
        f.write_all(&byte).unwrap();
        f.sync_all().unwrap();
    }

    let open_err = BTreeEngine::open(&path).err().expect("corrupt meta page must fail open()");
    assert!(matches!(open_err, StorageError::IoError(ref msg) if msg.contains("CRC-32 mismatch")));

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_bulk_load_compaction_write_batch_and_composite_keys() {
    let path_compact = temp_btree_path("compact");

    // 1. Bottom-up bulk load of 2,500 sorted entries
    let sorted: Vec<(Vec<u8>, Vec<u8>)> = (0..2_500usize)
        .map(|i| (format!("row:{i:06}").into_bytes(), format!("v={i}").into_bytes()))
        .collect();
    let mut tree = BTreeEngine::in_memory().unwrap();
    assert_eq!(tree.bulk_load_sorted(&sorted, 0.85).unwrap(), 2_500);
    let audit = tree.verify_invariants().unwrap();
    assert_eq!(audit.entry_count, 2_500);
    let report = tree.space_report().unwrap();
    assert!(report.avg_leaf_fill_ratio > 0.70);

    // 2. Delete half, then compact to a fresh defragmented file
    for i in (0..2_500usize).step_by(2) {
        let k = format!("row:{i:06}").into_bytes();
        tree.remove(&k).unwrap();
    }
    let mut compacted = tree.compact_to_file(&path_compact, 0.90).unwrap();
    let c_audit = compacted.verify_invariants().unwrap();
    assert_eq!(c_audit.entry_count, 1_250);
    assert_eq!(c_audit.free_pages, 0);

    // 3. Atomic WriteBatch with read-your-own-writes & rollback on invalid key
    let mut batch = BTreeWriteBatch::new();
    batch.put(b"tx:a".to_vec(), b"1".to_vec());
    batch.put(b"tx:b".to_vec(), b"2".to_vec());
    assert_eq!(batch.get(&mut compacted, b"tx:a").unwrap().as_deref(), Some(b"1".as_slice()));
    // Add an illegal empty key to force rollback
    batch.put(Vec::new(), b"bad".to_vec());
    assert!(batch.commit(&mut compacted).is_err());
    // Neither tx:a nor tx:b should have persisted
    assert_eq!(compacted.get(b"tx:a").unwrap(), None);
    assert_eq!(compacted.get(b"tx:b").unwrap(), None);

    // 4. CompositeKeyEncoder preserves exact logical ordering for i64 and f64
    let vals = [-1000.5f64, -1.0, -0.0, 0.0, 0.5, 42.0, 1e9];
    let encoded: Vec<Vec<u8>> = vals
        .iter()
        .enumerate()
        .map(|(i, &f)| CompositeKeyEncoder::new().push_f64(f).push_i64(i as i64 - 3).finish())
        .collect();
    for w in encoded.windows(2) {
        assert!(w[0] < w[1], "CompositeKeyEncoder must preserve strict order");
    }

    // 5. SharedBTree thread-safe wrapper + CAS
    let shared = SharedBTree::in_memory().unwrap();
    shared.insert(b"k", b"v1").unwrap();
    assert!(shared.with_engine(|e| e.compare_and_swap(b"k", Some(b"v1"), Some(b"v2"))).unwrap());
    assert!(!shared.with_engine(|e| e.compare_and_swap(b"k", Some(b"v1"), Some(b"v3"))).unwrap());
    assert_eq!(shared.get(b"k").unwrap().as_deref(), Some(b"v2".as_slice()));

    let _ = std::fs::remove_file(&path_compact);
}
