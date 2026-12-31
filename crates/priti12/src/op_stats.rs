//! Dynamic op counts for the main interpreter loop (feature `op-stats`, profiling only).

use crate::bytecode::Op;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::Discriminant;

/// Count of each consecutive pair of op kinds, with one example of each op.
type PairCounts = HashMap<(Discriminant<Op>, Discriminant<Op>), (u64, Op, Op)>;

thread_local! {
    static COUNTS: RefCell<HashMap<Discriminant<Op>, (u64, Op)>> = RefCell::new(HashMap::new());
    static PAIRS: RefCell<PairCounts> = RefCell::new(HashMap::new());
    static PREV: Cell<Option<Op>> = const { Cell::new(None) };
}

#[inline]
pub(crate) fn count(op: &Op) {
    COUNTS.with(|c| c.borrow_mut().entry(std::mem::discriminant(op)).or_insert((0, *op)).0 += 1);
    let prev = PREV.with(|p| p.replace(Some(*op)));
    if let Some(p) = prev {
        PAIRS.with(|c| {
            c.borrow_mut()
                .entry((std::mem::discriminant(&p), std::mem::discriminant(op)))
                .or_insert((0, p, *op))
                .0 += 1
        });
    }
}

fn name(op: &Op) -> String {
    let s = format!("{op:?}");
    s.split(['(', ' ', '{']).next().unwrap_or("").to_string()
}

/// The counts so far, most frequent first, as `(count, op name)`.
pub fn snapshot() -> Vec<(u64, String)> {
    COUNTS.with(|c| {
        let mut v: Vec<_> = c.borrow().values().map(|(n, op)| (*n, name(op))).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        v
    })
}

/// Counts of consecutive executed op pairs, most frequent first, as `(count, "A B")`.
pub fn pairs() -> Vec<(u64, String)> {
    PAIRS.with(|c| {
        let mut v: Vec<_> = c.borrow().values().map(|(n, a, b)| (*n, format!("{} {}", name(a), name(b)))).collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.0));
        v
    })
}
