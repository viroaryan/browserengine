//! Dynamic op counts for the main interpreter loop (feature `op-stats`, profiling only).

use crate::bytecode::Op;
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::Discriminant;

thread_local! {
    static COUNTS: RefCell<HashMap<Discriminant<Op>, (u64, Op)>> = RefCell::new(HashMap::new());
}

#[inline]
pub(crate) fn count(op: &Op) {
    COUNTS.with(|c| c.borrow_mut().entry(std::mem::discriminant(op)).or_insert((0, *op)).0 += 1);
}

/// The counts so far, most frequent first, as `(count, op name)`.
pub fn snapshot() -> Vec<(u64, String)> {
    COUNTS.with(|c| {
        let mut v: Vec<_> = c
            .borrow()
            .values()
            .map(|(n, op)| {
                let s = format!("{op:?}");
                let name = s.split(['(', ' ', '{']).next().unwrap_or("").to_string();
                (*n, name)
            })
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v
    })
}
