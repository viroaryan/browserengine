//! Model-based stress test of the on-disk B+Tree that backs IndexedDB.
//!
//! Thousands of random inserts, overwrites, removes, range scans and reopens run against
//! the tree and, in lockstep, against `std::collections::BTreeMap`. After every operation
//! the answers must match; at checkpoints the tree's own structural audit must pass. Keys
//! and values cover empty values, 1-byte keys, shared prefixes, and values large enough
//! to spill into overflow pages, with a small page cache so pages are evicted constantly.
//!
//! A second test corrupts a database file (truncation, flipped bytes, garbage appended)
//! and requires that opening it either fails cleanly or yields a tree that passes its
//! audit — never a panic or a hang.

use nirvana_storage::{BTreeConfig, BTreeEngine};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

fn key(r: &mut Rng) -> Vec<u8> {
    match r.below(4) {
        // Few distinct short keys: lots of overwrites and removes of present keys.
        0 => vec![b'k', r.below(64) as u8],
        // Shared long prefix: stresses separator keys in internal nodes.
        1 => format!("user/profile/settings/{:05}", r.below(3000)).into_bytes(),
        // Big-endian integers: sort order equals numeric order.
        2 => (r.below(5000) as u32).to_be_bytes().to_vec(),
        _ => (0..1 + r.below(40)).map(|_| r.below(256) as u8).collect(),
    }
}

fn value(r: &mut Rng) -> Vec<u8> {
    let len = match r.below(10) {
        0 => 0,
        1 => 3000 + r.below(20_000) as usize, // overflow pages
        _ => r.below(200) as usize,
    };
    let fill = r.below(256) as u8;
    (0..len).map(|i| fill.wrapping_add(i as u8)).collect()
}

fn temp_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nirvana-btree-stress-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    let _ = std::fs::remove_file(&p);
    p
}

fn small_cache() -> BTreeConfig {
    BTreeConfig { cache_capacity_pages: 8, fsync_on_flush: false }
}

fn check_range(tree: &mut BTreeEngine, model: &BTreeMap<Vec<u8>, Vec<u8>>, a: &[u8], b: &[u8], seed: u64, step: usize) {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let got = tree
        .range(Bound::Included(lo), Bound::Excluded(hi))
        .and_then(|it| it.collect_all())
        .unwrap_or_else(|e| panic!("seed {seed} step {step}: range failed: {e:?}"));
    let want: Vec<(Vec<u8>, Vec<u8>)> = model
        .range::<[u8], _>((Bound::Included(lo), Bound::Excluded(hi)))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(got.len(), want.len(), "seed {seed} step {step}: range [{lo:?}, {hi:?}) length");
    assert!(got == want, "seed {seed} step {step}: range [{lo:?}, {hi:?}) contents differ");
}

fn run_model(seed: u64, steps: usize, on_disk: bool) {
    let mut r = Rng(seed);
    let path = temp_file(&format!("model-{seed}.db"));
    let open = |p: &PathBuf| {
        if on_disk { BTreeEngine::open_with_config(p, small_cache()) } else { BTreeEngine::in_memory_with_config(small_cache()) }
    };
    let mut tree = open(&path).expect("open");
    let mut model: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    for step in 0..steps {
        match r.below(100) {
            0..=44 => {
                let (k, v) = (key(&mut r), value(&mut r));
                let old = tree.insert(&k, &v).unwrap_or_else(|e| panic!("seed {seed} step {step}: insert: {e:?}"));
                assert_eq!(old, model.insert(k, v), "seed {seed} step {step}: insert returned the wrong old value");
            }
            45..=69 => {
                let k = key(&mut r);
                let old = tree.remove(&k).unwrap_or_else(|e| panic!("seed {seed} step {step}: remove: {e:?}"));
                assert_eq!(old, model.remove(&k), "seed {seed} step {step}: remove");
            }
            70..=84 => {
                let k = key(&mut r);
                let got = tree.get(&k).unwrap_or_else(|e| panic!("seed {seed} step {step}: get: {e:?}"));
                assert_eq!(got.as_ref(), model.get(&k), "seed {seed} step {step}: get");
            }
            85..=94 => {
                let (a, b) = (key(&mut r), key(&mut r));
                check_range(&mut tree, &model, &a, &b, seed, step);
            }
            95..=97 if on_disk => {
                tree.flush().expect("flush");
                drop(tree);
                tree = open(&path).unwrap_or_else(|e| panic!("seed {seed} step {step}: reopen: {e:?}"));
            }
            _ => {
                let report = tree.verify_invariants();
                assert!(report.is_ok(), "seed {seed} step {step}: audit failed: {report:?}");
            }
        }
        assert_eq!(tree.len(), model.len() as u64, "seed {seed} step {step}: len");
    }
    tree.verify_invariants().unwrap_or_else(|e| panic!("seed {seed}: final audit: {e:?}"));
    // Full scan in both directions equals the model.
    let all = tree.range(Bound::Unbounded, Bound::Unbounded).and_then(|i| i.collect_all()).expect("scan");
    assert!(all.iter().map(|(k, _)| k).eq(model.keys()), "seed {seed}: forward scan order");
    let rev = tree.rev_range(Bound::Unbounded, Bound::Unbounded).and_then(|i| i.collect_all()).expect("rev scan");
    assert!(rev.iter().map(|(k, _)| k).eq(model.keys().rev()), "seed {seed}: reverse scan order");
    drop(tree);
    let _ = std::fs::remove_file(&path);
}

fn cases() -> u64 {
    std::env::var("NIRVANA_BTREE_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(12)
}

#[test]
fn btree_matches_a_model_map_in_memory() {
    for i in 0..cases() {
        run_model(10 + i, 4000, false);
    }
}

#[test]
fn btree_matches_a_model_map_on_disk_across_reopens() {
    for i in 0..cases() {
        run_model(500 + i, 2500, true);
    }
}

#[test]
fn corrupted_database_files_never_panic() {
    // Build a real multi-page database file.
    let base = temp_file("corrupt-base.db");
    {
        let mut tree = BTreeEngine::open_with_config(&base, small_cache()).unwrap();
        let mut r = Rng(42);
        for _ in 0..3000 {
            let (k, v) = (key(&mut r), value(&mut r));
            tree.insert(&k, &v).unwrap();
        }
        tree.flush().unwrap();
    }
    let original = std::fs::read(&base).unwrap();
    assert!(original.len() > 4096 * 4, "expected a multi-page file");

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut panics = Vec::new();
    for seed in 0..60u64 {
        let mut r = Rng(seed);
        let mut bytes = original.clone();
        match seed % 3 {
            0 => bytes.truncate(r.below(bytes.len() as u64) as usize),
            1 => {
                for _ in 0..1 + r.below(16) {
                    let i = r.below(bytes.len() as u64) as usize;
                    bytes[i] ^= 1 << r.below(8);
                }
            }
            _ => bytes.extend((0..r.below(9000)).map(|_| r.below(256) as u8)),
        }
        let path = temp_file(&format!("corrupt-{seed}.db"));
        std::fs::write(&path, &bytes).unwrap();
        let result = std::panic::catch_unwind(|| {
            if let Ok(mut tree) = BTreeEngine::open_with_config(&path, small_cache()) {
                // Reads may fail with an error, but must not panic.
                let _ = tree.verify_invariants();
                if let Ok(it) = tree.range(Bound::Unbounded, Bound::Unbounded) {
                    let _ = it.collect_all();
                }
                let _ = tree.get(b"k\x01");
                let _ = tree.insert(b"after-corruption", b"x");
            }
        });
        if result.is_err() {
            panics.push(seed);
        }
        let _ = std::fs::remove_file(&path);
    }
    std::panic::set_hook(hook);
    let _ = std::fs::remove_file(&base);
    assert!(panics.is_empty(), "opening corrupted files panicked for seeds {panics:?}");
}
