//! A lazily built DFA for answering "is there a match, and where does the leftmost
//! match end" in one pass over the input, with a table lookup per input unit.
//!
//! The DFA is built on the fly from the Pike VM program (see [`super::pike`]). A DFA
//! state is the ordered list of NFA threads alive just after consuming a unit, plus
//! whether new match attempts may still start, plus the class of the unit just consumed
//! (which the next boundary's `^`, `$`, `\b` and `\B` depend on). The epsilon closure is
//! computed when a transition is first taken, at which point both neighbours of the
//! boundary are known, so assertions need no special encoding.
//!
//! Leftmost-first semantics fall out of the thread order, exactly as in the Pike VM: the
//! closure visits threads in backtracking priority, the thread that starts a new match
//! attempt comes last, and reaching `Match` drops every thread after it. So the last
//! boundary at which a match was seen, before the DFA dies or the input ends, is the end
//! of the leftmost-first match.
//!
//! Input units are mapped to equivalence classes (units no instruction and no assertion
//! can tell apart), so the transition table has one column per class. States and
//! transitions are cached across searches of the same regex; when the cache grows past
//! its budget it is cleared, and a regex that keeps clearing it stops using the DFA.
//!
//! Patterns with lookaround are not handled here (the Pike VM runs them).

use std::collections::HashMap;

use super::ast::AssertKind;
use super::compile::MatchSet;
use super::exec::{Unit, is_line_terminator, is_word};
use super::pike::{PInst, Pike, Prog};

/// Transition not computed yet.
const UNKNOWN: u32 = u32::MAX;
/// The dead state: no thread left and no new attempt can start.
const DEAD: u32 = 0;
/// Set in a transition entry when a match ends at the boundary before the unit.
const MATCH_BIT: u32 = 1 << 31;
/// Cached states before the cache is cleared.
const MAX_STATES: usize = 4096;
/// Approximate bytes of transition table before the cache is cleared.
const MAX_TABLE_BYTES: usize = 8 << 20;
/// Cache clears after which the DFA gives up for good on this regex.
const MAX_CLEARS: u32 = 8;

/// The DFA could not finish (its cache kept overflowing); use another matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GaveUp;

/// What the assertions of a program can see of one neighbouring unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    /// No unit: the start or end of the input.
    Edge,
    LineTerm,
    /// An ASCII word character.
    Word,
    /// U+017F or U+212A: word characters only under `iu`.
    WordExt,
    Other,
}

impl Side {
    fn of(c: u32) -> Self {
        if is_line_terminator(c) {
            Side::LineTerm
        } else if is_word(c, false) {
            Side::Word
        } else if c == 0x17F || c == 0x212A {
            Side::WordExt
        } else {
            Side::Other
        }
    }

    fn line_term(self) -> bool {
        self == Side::LineTerm
    }

    fn word(self, extended: bool) -> bool {
        self == Side::Word || (extended && self == Side::WordExt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct StateKey {
    /// Program counters of the threads, in priority order; each just consumed a unit.
    kernel: Box<[u32]>,
    /// New match attempts may still start (unanchored search, no match seen yet).
    restart: bool,
    /// The unit before the boundary this state's closure is computed at.
    prev: Side,
}

/// Maps input units to equivalence classes.
#[derive(Debug, Clone)]
struct Classes {
    ascii: [u8; 128],
    /// `(first unit, class)` for units >= 128, sorted by first unit.
    upper: Vec<(u32, u16)>,
    /// A representative unit per class.
    reps: Vec<u32>,
}

impl Classes {
    #[inline]
    fn of(&self, u: u32) -> u16 {
        if u < 128 {
            return self.ascii[u as usize] as u16;
        }
        let i = self.upper.partition_point(|&(lo, _)| lo <= u);
        // `upper[0]` starts at 128, so `i >= 1`.
        self.upper[i - 1].1
    }

    fn count(&self) -> usize {
        self.reps.len()
    }

    /// Splits the unit space at every boundary that an instruction or an assertion of
    /// `prog` can see, then merges intervals that every test treats the same.
    fn build(prog: &Prog, sets: &[MatchSet], max_char: u32) -> Self {
        let mut cuts: Vec<u32> = vec![0, 128, max_char + 1];
        let mut chars: Vec<u32> = Vec::new();
        let mut used_sets: Vec<u32> = Vec::new();
        for i in &prog.insts {
            match i {
                PInst::Char(c) => chars.push(*c),
                PInst::Set(idx) => used_sets.push(*idx),
                _ => {}
            }
        }
        chars.sort_unstable();
        chars.dedup();
        used_sets.sort_unstable();
        used_sets.dedup();
        for &c in &chars {
            cuts.push(c);
            cuts.push(c + 1);
        }
        for &s in &used_sets {
            for &(lo, hi) in sets[s as usize].set.ranges() {
                cuts.push(lo);
                cuts.push(hi.saturating_add(1));
            }
        }
        for c in [0x0A, 0x0D, 0x2028, 0x2029, 0x17F, 0x212A] {
            cuts.push(c);
            cuts.push(c + 1);
        }
        for (lo, hi) in [(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)] {
            cuts.push(lo);
            cuts.push(hi + 1);
        }
        cuts.retain(|&c| c <= max_char + 1);
        cuts.sort_unstable();
        cuts.dedup();
        // Signature of an interval: membership in each char and set, plus its side.
        let signature = |u: u32| -> (Vec<bool>, Side) {
            let mut v = Vec::with_capacity(chars.len() + used_sets.len());
            for &c in &chars {
                v.push(u == c);
            }
            for &s in &used_sets {
                v.push(sets[s as usize].contains(u));
            }
            (v, Side::of(u))
        };
        let mut by_sig: HashMap<(Vec<bool>, Side), u16> = HashMap::new();
        let mut reps: Vec<u32> = Vec::new();
        let mut intervals: Vec<(u32, u16)> = Vec::new();
        for w in cuts.windows(2) {
            let (lo, hi) = (w[0], w[1]);
            if lo >= hi {
                continue;
            }
            let sig = signature(lo);
            let next = reps.len() as u16;
            let cls = *by_sig.entry(sig).or_insert_with(|| {
                reps.push(lo);
                next
            });
            intervals.push((lo, cls));
        }
        let mut ascii = [0u8; 128];
        let mut upper: Vec<(u32, u16)> = Vec::new();
        for (k, &(lo, cls)) in intervals.iter().enumerate() {
            let hi = intervals.get(k + 1).map(|x| x.0).unwrap_or(max_char + 1);
            if lo < 128 {
                for u in lo..hi.min(128) {
                    ascii[u as usize] = cls as u8;
                }
            }
            if hi > 128 {
                let start = lo.max(128);
                if upper.last().is_none_or(|&(_, c)| c != cls) {
                    upper.push((start, cls));
                }
            }
        }
        // ASCII classes must fit a byte: with more than 256 classes overall, the DFA is
        // not built (see `Dfa::new`).
        Self { ascii, upper, reps }
    }
}

/// Buffers for computing one closure.
#[derive(Default, Debug)]
struct Closure {
    seen_dense: Vec<u32>,
    seen_sparse: Vec<u32>,
    stack: Vec<(u32, u32)>,
    /// Consuming threads found, in priority order.
    found: Vec<u32>,
}

impl Closure {
    #[inline]
    fn insert(&mut self, k: u32) -> bool {
        let i = self.seen_sparse[k as usize] as usize;
        if i < self.seen_dense.len() && self.seen_dense[i] == k {
            return false;
        }
        self.seen_sparse[k as usize] = self.seen_dense.len() as u32;
        self.seen_dense.push(k);
        true
    }
}

/// The lazily built DFA of one regex.
#[derive(Debug)]
pub struct Dfa {
    prog: Prog,
    sets: Vec<MatchSet>,
    classes: Classes,
    /// Whether `\b`/`\B` treat U+017F and U+212A as word characters somewhere.
    has_asserts: bool,
    keys: Vec<StateKey>,
    map: HashMap<StateKey, u32>,
    /// `trans[state * stride + class]`; the last column is the end of input.
    trans: Vec<u32>,
    stride: usize,
    closure: Closure,
    clears: u32,
    /// Per state: no thread in flight, only the next match attempt (a forward start state).
    idle: Vec<bool>,
    /// Cached start states by `[unanchored][side]`.
    starts: [[u32; 5]; 2],
    /// Units a match can start with, from the backtracking program, used to skip over
    /// input while the DFA is idle.
    accel: Option<MatchSet>,
    /// Runs right to left (built from a reversed program, used to find match starts).
    back: bool,
    /// Longest-match semantics: reaching `Match` keeps every thread alive.
    longest: bool,
    /// Searches that ran on the DFA (statistics for tests).
    pub searches: u64,
}

impl Dfa {
    /// Builds an empty DFA for the main program of `pike`, or `None` when the program
    /// uses lookaround or has too many unit classes.
    pub fn new(pike: &Pike, unicode: bool) -> Option<Self> {
        if !pike.looks.is_empty() {
            return None;
        }
        Self::from_prog(&pike.main, &pike.sets, unicode, false)
    }

    /// A DFA over `prog` (forward leftmost-first, or for a reversed program, backward
    /// longest-match), or `None` when the program uses lookaround or has too many unit
    /// classes.
    pub fn from_prog(prog: &Prog, sets: &[MatchSet], unicode: bool, longest: bool) -> Option<Self> {
        if prog.insts.iter().any(|i| matches!(i, PInst::Look(_))) {
            return None;
        }
        let max_char = if unicode { super::charset::MAX_CP } else { 0xFFFF };
        let classes = Classes::build(prog, sets, max_char);
        if classes.count() > 255 {
            return None;
        }
        let has_asserts = prog.insts.iter().any(|i| matches!(i, PInst::Assert { .. }));
        let stride = classes.count() + 1;
        let n = prog.insts.len() << prog.bits;
        let mut d = Self {
            prog: prog.clone(),
            sets: sets.to_vec(),
            classes,
            has_asserts,
            keys: Vec::new(),
            map: HashMap::new(),
            trans: Vec::new(),
            stride,
            closure: Closure { seen_sparse: vec![0; n], ..Closure::default() },
            clears: 0,
            idle: Vec::new(),
            starts: [[UNKNOWN; 5]; 2],
            accel: None,
            back: prog.back,
            longest,
            searches: 0,
        };
        d.reset();
        Some(d)
    }

    /// Number of unit classes (for tests).
    pub fn class_count(&self) -> usize {
        self.classes.count()
    }

    /// Cached states (for tests).
    pub fn state_count(&self) -> usize {
        self.keys.len()
    }

    /// True once the cache overflowed too often for the DFA to be worth running.
    pub fn exhausted(&self) -> bool {
        self.clears >= MAX_CLEARS
    }

    /// Lets an idle forward search skip to the next unit in `first` (the set every
    /// match starts with).
    pub fn set_accel(&mut self, first: Option<MatchSet>) {
        self.accel = first;
    }

    fn reset(&mut self) {
        self.keys.clear();
        self.map.clear();
        self.trans.clear();
        self.idle.clear();
        self.starts = [[UNKNOWN; 5]; 2];
        // State 0 is the dead state; every transition out of it stays dead.
        let dead = StateKey { kernel: Box::new([]), restart: false, prev: Side::Edge };
        self.keys.push(dead);
        self.idle.push(false);
        self.trans.extend(std::iter::repeat_n(DEAD, self.stride));
    }

    fn side(&self, u: u32) -> Side {
        if self.has_asserts { Side::of(u) } else { Side::Other }
    }

    fn intern(&mut self, key: StateKey) -> u32 {
        if key.kernel.is_empty() && !key.restart {
            return DEAD;
        }
        if let Some(&id) = self.map.get(&key) {
            return id;
        }
        let id = self.keys.len() as u32;
        self.idle.push(key.kernel.is_empty() && key.restart);
        self.keys.push(key.clone());
        self.map.insert(key, id);
        self.trans.extend(std::iter::repeat_n(UNKNOWN, self.stride));
        id
    }

    fn over_budget(&self) -> bool {
        self.keys.len() > MAX_STATES || self.trans.len() * 4 > MAX_TABLE_BYTES
    }

    /// The epsilon closure of `key` at a boundary followed by `next` (`None` at the end
    /// of input). Fills `closure.found` with consuming threads in priority order and
    /// returns whether a match ends at this boundary.
    fn close(&mut self, key: &StateKey, next: Option<u32>) -> bool {
        let prog = &self.prog;
        let bits = prog.bits;
        let c = &mut self.closure;
        c.seen_dense.clear();
        c.found.clear();
        c.stack.clear();
        let next_side = match next {
            None => Side::Edge,
            Some(u) => Side::of(u),
        };
        // Assertions look at the units left and right of the boundary; a reversed
        // program meets the right one first.
        let (left, right) = if self.back { (next_side, key.prev) } else { (key.prev, next_side) };
        let longest = self.longest;
        let mut matched = false;
        // Seeds are explored in priority order: kernel threads, then a new attempt.
        let mut seeds: Vec<u32> = key.kernel.to_vec();
        if key.restart {
            seeds.push(0);
        }
        for &seed in &seeds {
            c.stack.push((seed, 0));
            while let Some((pc0, mask0)) = c.stack.pop() {
                let (mut pc, mut mask) = (pc0, mask0);
                loop {
                    let k = (pc << bits) | mask;
                    if !c.insert(k) {
                        break;
                    }
                    match &prog.insts[pc as usize] {
                        PInst::Jmp(t) => pc = *t,
                        PInst::Split { next, alt } => {
                            c.stack.push((*alt, mask));
                            pc = *next;
                        }
                        PInst::Save(_) | PInst::ClearCaps { .. } => pc += 1,
                        PInst::EmptyEnter(b) => {
                            mask |= 1 << b;
                            pc += 1;
                        }
                        PInst::EmptyCheck(b) => {
                            if mask & (1 << b) != 0 {
                                break;
                            }
                            pc += 1;
                        }
                        PInst::Assert { kind, multiline, unicode_ignore_case } => {
                            let ok = match kind {
                                AssertKind::Start => left == Side::Edge || (*multiline && left.line_term()),
                                AssertKind::End => right == Side::Edge || (*multiline && right.line_term()),
                                AssertKind::WordBoundary | AssertKind::NotWordBoundary => {
                                    let a = left.word(*unicode_ignore_case);
                                    let b = right.word(*unicode_ignore_case);
                                    (a != b) == (*kind == AssertKind::WordBoundary)
                                }
                            };
                            if !ok {
                                break;
                            }
                            pc += 1;
                        }
                        PInst::Match => {
                            if longest {
                                matched = true;
                                break;
                            }
                            // Everything after this thread has lower priority.
                            c.stack.clear();
                            return true;
                        }
                        PInst::Char(_) | PInst::Set(_) => {
                            c.found.push(pc);
                            break;
                        }
                        PInst::Look(_) => break,
                    }
                }
            }
        }
        matched
    }

    /// Computes the transition of `state` on class `cls` (or the end of input when
    /// `cls == classes.count()`).
    fn compute(&mut self, state: u32, cls: usize) -> u32 {
        let key = self.keys[state as usize].clone();
        let eoi = cls == self.classes.count();
        let rep = if eoi { None } else { Some(self.classes.reps[cls]) };
        let matched = self.close(&key, rep);
        let entry = if let Some(u) = rep {
            let mut kernel: Vec<u32> = Vec::with_capacity(self.closure.found.len());
            for &pc in &self.closure.found {
                let ok = match &self.prog.insts[pc as usize] {
                    PInst::Char(c) => *c == u,
                    PInst::Set(idx) => self.sets[*idx as usize].contains(u),
                    _ => false,
                };
                if ok && !kernel.contains(&(pc + 1)) {
                    kernel.push(pc + 1);
                }
            }
            let next = StateKey { kernel: kernel.into_boxed_slice(), restart: key.restart && !matched, prev: self.side(u) };
            self.intern(next)
        } else {
            DEAD
        };
        let entry = if matched { entry | MATCH_BIT } else { entry };
        self.trans[state as usize * self.stride + cls] = entry;
        entry
    }

    /// The start state for a search beginning after a unit `prev` (`None` at the start
    /// of the input).
    fn start_state(&mut self, prev: Option<u32>, unanchored: bool) -> u32 {
        let side = match prev {
            None => Side::Edge,
            Some(u) => self.side(u),
        };
        let slot = (unanchored as usize, side as usize);
        let cached = self.starts[slot.0][slot.1];
        if cached != UNKNOWN {
            return cached;
        }
        let key = StateKey { kernel: if unanchored { Box::new([]) } else { Box::new([0]) }, restart: unanchored, prev: side };
        let id = self.intern(key);
        self.starts[slot.0][slot.1] = id;
        id
    }

    /// Finds the end of the leftmost-first match starting at or after `start` (only at
    /// `start` when `anchored`). Positions are unit indices.
    pub fn find_end<U: Unit>(&mut self, units: &[U], start: usize, anchored: bool) -> Result<Option<usize>, GaveUp> {
        debug_assert!(!self.back && !self.longest);
        if self.exhausted() {
            return Err(GaveUp);
        }
        self.searches += 1;
        let len = units.len();
        if start > len {
            return Ok(None);
        }
        let prev = if start == 0 { None } else { Some(units[start - 1].u()) };
        let mut state = self.start_state(prev, !anchored);
        let mut last: Option<usize> = None;
        let mut pos = start;
        let stride = self.stride;
        while pos < len {
            if self.idle[state as usize]
                && let Some(first) = &self.accel
            {
                // No thread in flight: no match can start before the next unit in the
                // first set.
                let Some(off) = units[pos..].iter().position(|u| first.contains(u.u())) else {
                    return Ok(last);
                };
                if off > 0 {
                    pos += off;
                    state = self.start_state(Some(units[pos - 1].u()), true);
                }
            }
            let cls = self.classes.of(units[pos].u()) as usize;
            let mut t = self.trans[state as usize * stride + cls];
            if t == UNKNOWN {
                t = self.step(&mut state, cls)?;
            }
            if t & MATCH_BIT != 0 {
                last = Some(pos);
            }
            state = t & !MATCH_BIT;
            if state == DEAD {
                return Ok(last);
            }
            pos += 1;
        }
        let eoi = self.classes.count();
        let t = self.step(&mut state, eoi)?;
        if t & MATCH_BIT != 0 {
            last = Some(len);
        }
        Ok(last)
    }

    /// One transition, computing it (and clearing an overfull cache) when needed.
    /// `state` may be renumbered by a clear, so the caller gets it back.
    fn step(&mut self, state: &mut u32, cls: usize) -> Result<u32, GaveUp> {
        let mut t = self.trans[*state as usize * self.stride + cls];
        if t == UNKNOWN {
            if self.over_budget() {
                let key = self.keys[*state as usize].clone();
                self.clears += 1;
                if self.exhausted() {
                    return Err(GaveUp);
                }
                self.reset();
                *state = self.intern(key);
            }
            t = self.compute(*state, cls);
        }
        Ok(t)
    }

    /// For a DFA built from the reversed program with longest-match semantics: the
    /// smallest `s >= lo` such that the pattern matches `units[s..end]`, scanning right
    /// to left from `end`.
    pub fn find_start<U: Unit>(&mut self, units: &[U], end: usize, lo: usize) -> Result<Option<usize>, GaveUp> {
        debug_assert!(self.back && self.longest);
        if self.exhausted() {
            return Err(GaveUp);
        }
        self.searches += 1;
        let right = if end < units.len() { Some(units[end].u()) } else { None };
        let mut state = self.start_state(right, false);
        let mut first: Option<usize> = None;
        let mut pos = end;
        let stride = self.stride;
        while pos > lo {
            let cls = self.classes.of(units[pos - 1].u()) as usize;
            let mut t = self.trans[state as usize * stride + cls];
            if t == UNKNOWN {
                t = self.step(&mut state, cls)?;
            }
            if t & MATCH_BIT != 0 {
                first = Some(pos);
            }
            state = t & !MATCH_BIT;
            if state == DEAD {
                return Ok(first);
            }
            pos -= 1;
        }
        // The boundary at `lo`: look at the unit to its left without consuming it.
        let cls = if lo > 0 { self.classes.of(units[lo - 1].u()) as usize } else { self.classes.count() };
        let t = self.step(&mut state, cls)?;
        if t & MATCH_BIT != 0 {
            first = Some(lo);
        }
        Ok(first)
    }
}
