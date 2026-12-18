//! A second matcher for patterns without backreferences: a Pike VM (Thompson NFA
//! simulation with capture slots) whose running time is linear in the input length
//! times the program size, whatever the pattern.
//!
//! The backtracking interpreter in [`super::exec`] is fast on ordinary patterns but takes
//! exponential time on patterns like `(a+)+$` or `(x|x)*y` against input that almost
//! matches. Here every thread of the NFA advances in lockstep, one input unit at a time,
//! and two threads that reach the same program state at the same position are merged
//! (the one with higher backtracking priority survives). That keeps the work per input
//! unit bounded by the number of states while producing exactly the match, and the
//! captures, that the backtracker would have produced: threads are kept in backtracking
//! priority order, and a thread that reaches `Match` cuts every lower-priority thread.
//!
//! ECMAScript details that a textbook Pike VM gets wrong are modelled exactly:
//! - **Empty iterations.** An optional iteration of a quantifier that consumed nothing
//!   fails (RepeatMatcher step 2.b). A thread carries a small bit mask: entering an
//!   iteration of a quantifier whose body can match empty sets its bit, consuming a unit
//!   clears the whole mask, and the end of the iteration fails if the bit is still set.
//!   The mask is part of the state identity, so merging stays exact.
//! - **Capture reset.** Each iteration starts by clearing the captures of its body.
//! - **Counted repetition.** `x{m,n}` is unrolled to `m` mandatory copies and `n - m`
//!   nested optional copies, so a failed optional copy never lets a later one run.
//! - **Lookaround.** A lookaround is an assertion whose body is a separate program run
//!   anchored at the position (right-to-left for lookbehind), memoised per position, so
//!   each one costs at most one run per position. A positive lookaround is atomic: the
//!   captures of its body come from the body's highest-priority match, which is what the
//!   memo keeps and what every thread passing the assertion receives. A negative one
//!   leaves its captures undefined.
//!
//! Patterns this matcher cannot run (backreferences, or an expansion that would be too
//! large) are reported as [`Ineligible`] and stay with the backtracker.

use super::ast::{AssertKind, ClassSet, Node, ScopedFlags};
use super::charset::{self, CharSet};
use super::compile::{MatchSet, Program};
use super::exec::{Unit, is_line_terminator, is_word};

/// Slot value for an unset capture.
pub const NONE: usize = usize::MAX;
/// Largest program (in instructions, all lookarounds included) this matcher builds.
const MAX_INSTS: usize = 250_000;
/// Quantifiers with a body that can match empty, per program, that the state mask can
/// track. Each one doubles the possible states of an instruction.
const MAX_BITS: u32 = 8;
/// Thread steps one search may take before giving up (a 10 MB input against a program
/// of a few hundred states stays well inside this).
pub const MAX_WORK: u64 = 4_000_000_000;

/// Why a pattern stays with the backtracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ineligible {
    Backreference,
    TooLarge,
    TooManyEmptyLoops,
}

impl std::fmt::Display for Ineligible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Ineligible::Backreference => "pattern has a backreference",
            Ineligible::TooLarge => "pattern expands to too many states",
            Ineligible::TooManyEmptyLoops => "pattern has too many quantifiers that can match empty",
        })
    }
}

/// The search ran out of its work budget.
#[derive(Debug, Clone, Copy)]
pub struct WorkLimit;

#[derive(Clone, Debug, PartialEq)]
pub enum PInst {
    /// Consume one unit equal to the given one.
    Char(u32),
    /// Consume one unit in `sets[idx]`.
    Set(u32),
    Assert { kind: AssertKind, multiline: bool, unicode_ignore_case: bool },
    /// Fork: `next` has priority over `alt`.
    Split { next: u32, alt: u32 },
    Jmp(u32),
    /// Store the current position into capture slot `slot`.
    Save(u32),
    /// Reset capture slots `from..to`.
    ClearCaps { from: u32, to: u32 },
    /// Start of an optional iteration of a quantifier whose body can match empty.
    EmptyEnter(u32),
    /// End of that iteration: fails when nothing was consumed since its `EmptyEnter`.
    EmptyCheck(u32),
    /// Lookaround number `id` must hold here.
    Look(u32),
    Match,
}

impl PInst {
    fn consumes(&self) -> bool {
        matches!(self, PInst::Char(_) | PInst::Set(_))
    }
}

/// One instruction sequence: the main pattern, or a lookaround body.
#[derive(Clone, Debug)]
pub struct Prog {
    pub insts: Vec<PInst>,
    /// Matches right to left (a lookbehind body).
    pub back: bool,
    /// Empty-iteration bits used by this program.
    pub bits: u32,
}

impl Prog {
    fn state_count(&self) -> usize {
        self.insts.len() << self.bits
    }
}

#[derive(Clone, Debug)]
pub struct LookDef {
    pub prog: Prog,
    pub negative: bool,
    /// Capture slots `from..to` of the groups inside a positive lookaround's body, which
    /// a successful assertion hands to the thread.
    pub caps: Option<(u32, u32)>,
}

/// A pattern compiled for the Pike VM.
#[derive(Clone, Debug)]
pub struct Pike {
    pub main: Prog,
    pub looks: Vec<LookDef>,
    pub sets: Vec<MatchSet>,
    /// Capture slots: 2 per group plus the whole match.
    pub nslots: usize,
}

impl Pike {
    /// Total instruction count over the main program and every lookaround body.
    pub fn size(&self) -> usize {
        self.main.insts.len() + self.looks.iter().map(|l| l.prog.insts.len()).sum::<usize>()
    }
}

// ============================================================================
// Pattern analysis
// ============================================================================

/// True when `n` can match without consuming input (assertions count as empty).
pub fn nullable(n: &Node) -> bool {
    match n {
        Node::Empty | Node::Assert(_) | Node::Look { .. } | Node::Backref(_) | Node::NamedBackref(_) => true,
        Node::Char(_) | Node::Dot => false,
        Node::Class(cs) => cs.strings.iter().any(|s| s.is_empty()),
        Node::Seq(items) => items.iter().all(nullable),
        Node::Alt(alts) => alts.iter().any(nullable),
        Node::Group { body, .. } | Node::NonCap { body, .. } => nullable(body),
        Node::Repeat { body, min, max, .. } => *min == 0 || *max == Some(0) || nullable(body),
    }
}

/// The smallest and largest capturing group index inside `n`.
fn group_range(n: &Node) -> Option<(usize, usize)> {
    let mut range: Option<(usize, usize)> = None;
    let mut stack = vec![n];
    while let Some(n) = stack.pop() {
        match n {
            Node::Group { index, body } => {
                range = Some(match range {
                    None => (*index, *index),
                    Some((a, b)) => (a.min(*index), b.max(*index)),
                });
                stack.push(body);
            }
            Node::Seq(v) | Node::Alt(v) => stack.extend(v.iter()),
            Node::NonCap { body, .. } | Node::Look { body, .. } | Node::Repeat { body, .. } => stack.push(body),
            _ => {}
        }
    }
    range
}

/// Checks the structural condition, before any expansion: no backreference anywhere.
pub fn check_eligible(n: &Node) -> Result<(), Ineligible> {
    let mut stack = vec![n];
    while let Some(n) = stack.pop() {
        match n {
            Node::Backref(_) | Node::NamedBackref(_) => return Err(Ineligible::Backreference),
            Node::Seq(v) | Node::Alt(v) => stack.extend(v.iter()),
            Node::Group { body, .. } | Node::NonCap { body, .. } | Node::Repeat { body, .. } | Node::Look { body, .. } => stack.push(body),
            _ => {}
        }
    }
    Ok(())
}

/// Instructions `n` expands to (saturating), used to refuse huge unrollings before
/// building them.
fn expanded_size(n: &Node) -> u64 {
    match n {
        Node::Empty => 0,
        Node::Char(_) | Node::Dot | Node::Assert(_) => 1,
        Node::Class(cs) => {
            if cs.strings.is_empty() {
                1
            } else {
                cs.strings.iter().map(|s| s.len() as u64 + 2).sum::<u64>() + 2
            }
        }
        Node::Seq(v) => v.iter().fold(0u64, |a, x| a.saturating_add(expanded_size(x))),
        Node::Alt(v) => v.iter().fold(0u64, |a, x| a.saturating_add(expanded_size(x)).saturating_add(2)),
        Node::Group { body, .. } => expanded_size(body).saturating_add(2),
        Node::NonCap { body, .. } => expanded_size(body),
        Node::Look { body, .. } => expanded_size(body).saturating_add(2),
        Node::Repeat { body, min, max, .. } => {
            let b = expanded_size(body).saturating_add(4);
            let copies = match max {
                Some(m) => (*m).max(*min),
                None => min.saturating_add(1),
            };
            b.saturating_mul(copies).saturating_add(2)
        }
        Node::Backref(_) | Node::NamedBackref(_) => 1,
    }
}

// ============================================================================
// Compilation
// ============================================================================

struct Builder {
    sets: Vec<MatchSet>,
    looks: Vec<LookDef>,
    unicode: bool,
    max_char: u32,
    total: usize,
}

struct ProgBuilder {
    insts: Vec<PInst>,
    back: bool,
    bits: u32,
}

impl ProgBuilder {
    fn pc(&self) -> u32 {
        self.insts.len() as u32
    }

    fn emit(&mut self, i: PInst) -> u32 {
        self.insts.push(i);
        self.insts.len() as u32 - 1
    }

    fn patch_alt(&mut self, at: u32, target: u32) {
        if let PInst::Split { alt, .. } = &mut self.insts[at as usize] {
            *alt = target;
        }
    }

    fn patch_next(&mut self, at: u32, target: u32) {
        if let PInst::Split { next, .. } = &mut self.insts[at as usize] {
            *next = target;
        }
    }
}

/// Compiles a parsed pattern for the Pike VM.
pub fn build(root: &Node, flags: ScopedFlags, unicode: bool, group_count: usize) -> Result<Pike, Ineligible> {
    check_eligible(root)?;
    if expanded_size(root) > MAX_INSTS as u64 {
        return Err(Ineligible::TooLarge);
    }
    let mut b = Builder {
        sets: Vec::new(),
        looks: Vec::new(),
        unicode,
        max_char: if unicode { charset::MAX_CP } else { 0xFFFF },
        total: 0,
    };
    let mut p = ProgBuilder { insts: Vec::new(), back: false, bits: 0 };
    p.emit(PInst::Save(0));
    b.node(&mut p, root, flags)?;
    p.emit(PInst::Save(1));
    p.emit(PInst::Match);
    b.total += p.insts.len();
    if b.total > MAX_INSTS {
        return Err(Ineligible::TooLarge);
    }
    let main = Prog { insts: p.insts, back: false, bits: p.bits };
    Ok(Pike { main, looks: b.looks, sets: b.sets, nslots: 2 * group_count + 2 })
}

/// Compiles the pattern to run right to left (for finding where a match starts, given
/// where it ends). The program has no capture slots that matter and no lookaround.
pub fn build_reverse(root: &Node, flags: ScopedFlags, unicode: bool) -> Result<(Prog, Vec<MatchSet>), Ineligible> {
    check_eligible(root)?;
    if expanded_size(root) > MAX_INSTS as u64 {
        return Err(Ineligible::TooLarge);
    }
    let mut b = Builder {
        sets: Vec::new(),
        looks: Vec::new(),
        unicode,
        max_char: if unicode { charset::MAX_CP } else { 0xFFFF },
        total: 0,
    };
    let mut p = ProgBuilder { insts: Vec::new(), back: true, bits: 0 };
    b.node(&mut p, root, flags)?;
    p.emit(PInst::Match);
    if p.insts.len() > MAX_INSTS {
        return Err(Ineligible::TooLarge);
    }
    Ok((Prog { insts: p.insts, back: true, bits: p.bits }, b.sets))
}

impl Builder {
    fn set(&mut self, s: CharSet) -> u32 {
        // Reuse an identical set: unrolled repetitions would otherwise multiply them.
        if let Some(i) = self.sets.iter().position(|m| m.set.ranges() == s.ranges()) {
            return i as u32;
        }
        self.sets.push(MatchSet::new(s));
        (self.sets.len() - 1) as u32
    }

    fn check_size(&self, p: &ProgBuilder) -> Result<(), Ineligible> {
        if self.total + p.insts.len() > MAX_INSTS { Err(Ineligible::TooLarge) } else { Ok(()) }
    }

    fn dot_set(&self, f: ScopedFlags) -> CharSet {
        if f.dot_all { CharSet::all(self.max_char) } else { charset::line_terminators().complement(self.max_char) }
    }

    fn node(&mut self, p: &mut ProgBuilder, n: &Node, f: ScopedFlags) -> Result<(), Ineligible> {
        self.check_size(p)?;
        match n {
            Node::Empty => {}
            Node::Seq(items) => {
                if p.back {
                    for it in items.iter().rev() {
                        self.node(p, it, f)?;
                    }
                } else {
                    for it in items {
                        self.node(p, it, f)?;
                    }
                }
            }
            Node::Alt(alts) => self.alt(p, alts, f)?,
            Node::Char(c) => {
                p.emit(PInst::Char(*c));
            }
            Node::Dot => {
                let s = self.dot_set(f);
                let idx = self.set(s);
                p.emit(PInst::Set(idx));
            }
            Node::Class(cs) => self.class(p, cs, f)?,
            Node::Assert(kind) => {
                p.emit(PInst::Assert { kind: *kind, multiline: f.multiline, unicode_ignore_case: self.unicode && f.ignore_case });
            }
            Node::Group { index, body } => {
                let (open, close) = (2 * *index as u32 + 2, 2 * *index as u32 + 3);
                if p.back {
                    p.emit(PInst::Save(close));
                    self.node(p, body, f)?;
                    p.emit(PInst::Save(open));
                } else {
                    p.emit(PInst::Save(open));
                    self.node(p, body, f)?;
                    p.emit(PInst::Save(close));
                }
            }
            Node::NonCap { mods, body } => {
                let mut g = f;
                if let Some((add, remove)) = mods {
                    g.ignore_case = (g.ignore_case || add.ignore_case) && !remove.ignore_case;
                    g.multiline = (g.multiline || add.multiline) && !remove.multiline;
                    g.dot_all = (g.dot_all || add.dot_all) && !remove.dot_all;
                }
                self.node(p, body, g)?;
            }
            Node::Repeat { body, min, max, greedy, first_cap, end_cap } => {
                self.repeat(p, body, *min, *max, *greedy, *first_cap, *end_cap, f)?;
            }
            Node::Backref(_) | Node::NamedBackref(_) => return Err(Ineligible::Backreference),
            Node::Look { ahead, negative, body } => {
                let mut lp = ProgBuilder { insts: Vec::new(), back: !*ahead, bits: 0 };
                self.node(&mut lp, body, f)?;
                lp.emit(PInst::Match);
                self.total += lp.insts.len();
                self.check_size(p)?;
                let id = self.looks.len() as u32;
                let caps = if *negative { None } else { group_range(body).map(|(a, b)| (2 * a as u32 + 2, 2 * b as u32 + 4)) };
                self.looks.push(LookDef { prog: Prog { insts: lp.insts, back: lp.back, bits: lp.bits }, negative: *negative, caps });
                p.emit(PInst::Look(id));
            }
        }
        Ok(())
    }

    fn alt(&mut self, p: &mut ProgBuilder, alts: &[Node], f: ScopedFlags) -> Result<(), Ineligible> {
        let mut jumps = Vec::new();
        for (i, a) in alts.iter().enumerate() {
            if i + 1 < alts.len() {
                let split = p.emit(PInst::Split { next: 0, alt: 0 });
                p.patch_next(split, split + 1);
                self.node(p, a, f)?;
                jumps.push(p.emit(PInst::Jmp(0)));
                let here = p.pc();
                p.patch_alt(split, here);
            } else {
                self.node(p, a, f)?;
            }
        }
        let end = p.pc();
        for j in jumps {
            p.insts[j as usize] = PInst::Jmp(end);
        }
        Ok(())
    }

    fn class(&mut self, p: &mut ProgBuilder, cs: &ClassSet, f: ScopedFlags) -> Result<(), Ineligible> {
        if cs.strings.is_empty() {
            let idx = self.set(cs.chars.clone());
            p.emit(PInst::Set(idx));
            return Ok(());
        }
        // Same order as the backtracker: strings longest first, then single characters.
        let mut strings: Vec<&Vec<u32>> = cs.strings.iter().collect();
        strings.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let mut alts: Vec<Node> = strings
            .into_iter()
            .map(|s| {
                Node::Seq(
                    s.iter()
                        .map(|&c| {
                            if f.ignore_case {
                                let mut set = CharSet::single(c);
                                set.close_over_case(self.unicode);
                                Node::Class(ClassSet::from_chars(set))
                            } else {
                                Node::Char(c)
                            }
                        })
                        .collect(),
                )
            })
            .collect();
        if !cs.chars.is_empty() {
            alts.push(Node::Class(ClassSet::from_chars(cs.chars.clone())));
        }
        self.alt(p, &alts, f)
    }

    /// One iteration of a quantifier body: optional iterations of a nullable body get an
    /// empty check, every iteration clears the body's captures.
    fn iteration(&mut self, p: &mut ProgBuilder, body: &Node, caps: (usize, usize), check: Option<u32>, f: ScopedFlags) -> Result<(), Ineligible> {
        if let Some(bit) = check {
            p.emit(PInst::EmptyEnter(bit));
        }
        if caps.0 < caps.1 {
            p.emit(PInst::ClearCaps { from: 2 * caps.0 as u32 + 2, to: 2 * caps.1 as u32 + 2 });
        }
        self.node(p, body, f)?;
        if let Some(bit) = check {
            p.emit(PInst::EmptyCheck(bit));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &mut self,
        p: &mut ProgBuilder,
        body: &Node,
        min: u64,
        max: Option<u64>,
        greedy: bool,
        first_cap: usize,
        end_cap: usize,
        f: ScopedFlags,
    ) -> Result<(), Ineligible> {
        let max_v = max.unwrap_or(u64::MAX);
        if max_v == 0 {
            return Ok(());
        }
        let caps = (first_cap, end_cap);
        for _ in 0..min {
            self.iteration(p, body, caps, None, f)?;
            self.check_size(p)?;
        }
        if max_v == min {
            return Ok(());
        }
        let check = if nullable(body) {
            if p.bits >= MAX_BITS {
                return Err(Ineligible::TooManyEmptyLoops);
            }
            p.bits += 1;
            Some(p.bits - 1)
        } else {
            None
        };
        if max.is_none() {
            // L: split(body, exit); body; jmp L; exit:
            let head = p.emit(PInst::Split { next: 0, alt: 0 });
            self.iteration(p, body, caps, check, f)?;
            p.emit(PInst::Jmp(head));
            let exit = p.pc();
            if greedy {
                p.insts[head as usize] = PInst::Split { next: head + 1, alt: exit };
            } else {
                p.insts[head as usize] = PInst::Split { next: exit, alt: head + 1 };
            }
            return Ok(());
        }
        // Nested optional copies: split(copy1, exit); copy1; split(copy2, exit); ...
        let optional = max_v - min;
        let mut splits = Vec::with_capacity(optional.min(1 << 16) as usize);
        for _ in 0..optional {
            let s = p.emit(PInst::Split { next: 0, alt: 0 });
            splits.push(s);
            self.iteration(p, body, caps, check, f)?;
            self.check_size(p)?;
        }
        let exit = p.pc();
        for s in splits {
            p.insts[s as usize] = if greedy { PInst::Split { next: s + 1, alt: exit } } else { PInst::Split { next: exit, alt: s + 1 } };
        }
        Ok(())
    }
}

// ============================================================================
// Execution
// ============================================================================

/// A set of small integers with O(1) insert, membership and clear.
#[derive(Default, Debug)]
struct SparseSet {
    dense: Vec<u32>,
    sparse: Vec<u32>,
}

impl SparseSet {
    fn with_capacity(n: usize) -> Self {
        Self { dense: Vec::with_capacity(n.min(1 << 16)), sparse: vec![0; n] }
    }

    #[inline]
    fn contains(&self, k: u32) -> bool {
        let i = self.sparse[k as usize] as usize;
        i < self.dense.len() && self.dense[i] == k
    }

    /// Inserts `k`; false when it was already present.
    #[inline]
    fn insert(&mut self, k: u32) -> bool {
        if self.contains(k) {
            return false;
        }
        self.sparse[k as usize] = self.dense.len() as u32;
        self.dense.push(k);
        true
    }

    #[inline]
    fn clear(&mut self) {
        self.dense.clear();
    }
}

/// The threads alive at one position, in priority order.
#[derive(Default, Debug)]
struct Threads {
    /// Every state reached at this position (consuming or not), for merging.
    seen: SparseSet,
    /// `(pc, mask)` of the threads waiting on a consuming instruction or at `Match`.
    live: Vec<(u32, u32)>,
    /// Capture slots of `live[i]` at `slots[i * nslots..]`.
    slots: Vec<usize>,
}

impl Threads {
    fn new(states: usize) -> Self {
        Self { seen: SparseSet::with_capacity(states), live: Vec::new(), slots: Vec::new() }
    }

    fn clear(&mut self) {
        self.seen.clear();
        self.live.clear();
        self.slots.clear();
    }
}

#[derive(Clone, Copy, Debug)]
enum Frame {
    Explore { pc: u32, mask: u32 },
    Restore { slot: u32, old: usize },
}

/// Buffers for running one program.
#[derive(Default, Debug)]
struct ProgState {
    clist: Threads,
    nlist: Threads,
    stack: Vec<Frame>,
    tmp: Vec<usize>,
}

impl ProgState {
    fn new(prog: &Prog, nslots: usize) -> Self {
        let n = prog.state_count();
        Self { clist: Threads::new(n), nlist: Threads::new(n), stack: Vec::new(), tmp: vec![NONE; nslots] }
    }
}

/// Memo of lookaround results per position: 0 unknown, 1 holds, 2 fails; and for a
/// positive lookaround with groups, the capture slots its body set.
#[derive(Default, Debug)]
struct LookMemo {
    at: Vec<u8>,
    caps: Vec<Option<Box<[usize]>>>,
}

/// Runs a [`Pike`] program over one input.
pub struct PikeExec<'a, U: Unit> {
    pike: &'a Pike,
    units: &'a [U],
    look_memo: Vec<LookMemo>,
    look_state: Vec<Option<ProgState>>,
    pub work: u64,
    max_work: u64,
    /// The capture slots of the last match.
    pub caps: Vec<usize>,
}

impl<'a, U: Unit> PikeExec<'a, U> {
    pub fn new(pike: &'a Pike, units: &'a [U]) -> Self {
        let nl = pike.looks.len();
        Self {
            pike,
            units,
            look_memo: (0..nl).map(|_| LookMemo::default()).collect(),
            look_state: (0..nl).map(|_| None).collect(),
            work: 0,
            max_work: MAX_WORK,
            caps: vec![NONE; pike.nslots],
        }
    }

    /// Lowers the work budget (tests use this to check the limit is enforced).
    pub fn set_max_work(&mut self, w: u64) {
        self.max_work = w;
    }

    #[inline]
    fn assert_ok(&self, kind: AssertKind, multiline: bool, uic: bool, pos: usize) -> bool {
        let u = self.units;
        match kind {
            AssertKind::Start => pos == 0 || (multiline && is_line_terminator(u[pos - 1].u())),
            AssertKind::End => pos == u.len() || (multiline && is_line_terminator(u[pos].u())),
            AssertKind::WordBoundary | AssertKind::NotWordBoundary => {
                let a = pos > 0 && is_word(u[pos - 1].u(), uic);
                let b = pos < u.len() && is_word(u[pos].u(), uic);
                (a != b) == (kind == AssertKind::WordBoundary)
            }
        }
    }

    /// Whether lookaround `id` holds at `pos`.
    fn look(&mut self, id: u32, pos: usize) -> Result<bool, WorkLimit> {
        let i = id as usize;
        let memo = &mut self.look_memo[i].at;
        if memo.is_empty() {
            memo.resize(self.units.len() + 1, 0);
        }
        match memo[pos] {
            1 => return Ok(true),
            2 => return Ok(false),
            _ => {}
        }
        let pike = self.pike;
        let def = &pike.looks[i];
        let holds = if let Some((from, to)) = def.caps {
            let mut st = self.look_state[i].take().unwrap_or_else(|| ProgState::new(&def.prog, pike.nslots));
            let found = self.run_caps(&def.prog, &mut st, pos);
            self.look_state[i] = Some(st);
            match found? {
                Some(slots) => {
                    let m = &mut self.look_memo[i].caps;
                    if m.is_empty() {
                        m.resize(self.units.len() + 1, None);
                    }
                    m[pos] = Some(slots[from as usize..to as usize].into());
                    true
                }
                None => false,
            }
        } else {
            let mut st = self.look_state[i].take().unwrap_or_else(|| ProgState::new(&def.prog, 0));
            let found = self.run_exists(&def.prog, &mut st, pos);
            self.look_state[i] = Some(st);
            found? != def.negative
        };
        self.look_memo[i].at[pos] = if holds { 1 } else { 2 };
        Ok(holds)
    }

    /// The highest-priority match of `prog` anchored at `pos`: its capture slots.
    fn run_caps(&mut self, prog: &Prog, st: &mut ProgState, pos: usize) -> Result<Option<Vec<usize>>, WorkLimit> {
        let ns = self.pike.nslots;
        st.clist.clear();
        let mut caps = std::mem::take(&mut st.tmp);
        caps.clear();
        caps.resize(ns, NONE);
        self.add_thread(prog, &mut st.clist, &mut st.stack, 0, 0, pos, &mut caps)?;
        let mut best: Option<Vec<usize>> = None;
        let mut pos = pos;
        loop {
            if st.clist.live.is_empty() {
                break;
            }
            let next = self.unit_at(pos, prog.back);
            st.nlist.clear();
            for i in 0..st.clist.live.len() {
                let (pc, _) = st.clist.live[i];
                let ok = match &prog.insts[pc as usize] {
                    PInst::Match => {
                        best = Some(st.clist.slots[i * ns..(i + 1) * ns].to_vec());
                        break;
                    }
                    PInst::Char(c) => next.is_some_and(|(_, u)| u == *c),
                    PInst::Set(idx) => next.is_some_and(|(_, u)| self.pike.sets[*idx as usize].contains(u)),
                    _ => false,
                };
                if ok && let Some((np, _)) = next {
                    caps.copy_from_slice(&st.clist.slots[i * ns..(i + 1) * ns]);
                    self.add_thread(prog, &mut st.nlist, &mut st.stack, pc + 1, 0, np, &mut caps)?;
                }
            }
            std::mem::swap(&mut st.clist, &mut st.nlist);
            match next {
                Some((np, _)) => pos = np,
                None => break,
            }
        }
        st.tmp = caps;
        Ok(best)
    }

    /// Adds the state `(pc, mask)` at `pos` and everything reachable from it without
    /// consuming input to `list`, in priority order. `caps` is restored on return.
    #[allow(clippy::too_many_arguments)]
    fn add_thread(&mut self, prog: &Prog, list: &mut Threads, stack: &mut Vec<Frame>, pc0: u32, mask0: u32, pos: usize, caps: &mut [usize]) -> Result<(), WorkLimit> {
        let bits = prog.bits;
        let nslots = caps.len();
        stack.push(Frame::Explore { pc: pc0, mask: mask0 });
        while let Some(fr) = stack.pop() {
            let (mut pc, mut mask) = match fr {
                Frame::Restore { slot, old } => {
                    caps[slot as usize] = old;
                    continue;
                }
                Frame::Explore { pc, mask } => (pc, mask),
            };
            loop {
                self.work += 1;
                let key = (pc << bits) | mask;
                if !list.seen.insert(key) {
                    break;
                }
                match &prog.insts[pc as usize] {
                    PInst::Jmp(t) => pc = *t,
                    PInst::Split { next, alt } => {
                        stack.push(Frame::Explore { pc: *alt, mask });
                        pc = *next;
                    }
                    PInst::Save(s) => {
                        if (*s as usize) < nslots {
                            stack.push(Frame::Restore { slot: *s, old: caps[*s as usize] });
                            caps[*s as usize] = pos;
                        }
                        pc += 1;
                    }
                    PInst::ClearCaps { from, to } => {
                        for s in *from..(*to).min(nslots as u32) {
                            stack.push(Frame::Restore { slot: s, old: caps[s as usize] });
                            caps[s as usize] = NONE;
                        }
                        pc += 1;
                    }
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
                        if self.assert_ok(*kind, *multiline, *unicode_ignore_case, pos) {
                            pc += 1;
                        } else {
                            break;
                        }
                    }
                    PInst::Look(id) => {
                        if !self.look(*id, pos)? {
                            break;
                        }
                        if let Some((from, to)) = self.pike.looks[*id as usize].caps
                            && (to as usize) <= nslots
                            && let Some(Some(vals)) = self.look_memo[*id as usize].caps.get(pos)
                        {
                            for (k, slot) in (from..to).enumerate() {
                                stack.push(Frame::Restore { slot, old: caps[slot as usize] });
                                caps[slot as usize] = vals[k];
                            }
                        }
                        pc += 1;
                    }
                    PInst::Char(_) | PInst::Set(_) | PInst::Match => {
                        list.live.push((pc, mask));
                        list.slots.extend_from_slice(caps);
                        break;
                    }
                }
            }
        }
        if self.work > self.max_work { Err(WorkLimit) } else { Ok(()) }
    }

    #[inline]
    fn unit_at(&self, pos: usize, back: bool) -> Option<(usize, u32)> {
        if back {
            if pos == 0 { None } else { Some((pos - 1, self.units[pos - 1].u())) }
        } else if pos < self.units.len() {
            Some((pos + 1, self.units[pos].u()))
        } else {
            None
        }
    }

    /// Whether `prog` matches anchored at `pos` (any length, either direction).
    fn run_exists(&mut self, prog: &Prog, st: &mut ProgState, pos: usize) -> Result<bool, WorkLimit> {
        st.clist.clear();
        st.tmp.clear();
        let mut caps = std::mem::take(&mut st.tmp);
        self.add_thread(prog, &mut st.clist, &mut st.stack, 0, 0, pos, &mut caps)?;
        let mut pos = pos;
        let result = loop {
            if st.clist.live.is_empty() {
                break false;
            }
            if st.clist.live.iter().any(|&(pc, _)| prog.insts[pc as usize] == PInst::Match) {
                break true;
            }
            let Some((npos, u)) = self.unit_at(pos, prog.back) else { break false };
            st.nlist.clear();
            for i in 0..st.clist.live.len() {
                let (pc, _) = st.clist.live[i];
                let ok = match &prog.insts[pc as usize] {
                    PInst::Char(c) => *c == u,
                    PInst::Set(idx) => self.pike.sets[*idx as usize].contains(u),
                    _ => false,
                };
                if ok {
                    self.add_thread(prog, &mut st.nlist, &mut st.stack, pc + 1, 0, npos, &mut caps)?;
                }
            }
            std::mem::swap(&mut st.clist, &mut st.nlist);
            pos = npos;
        };
        st.tmp = caps;
        Ok(result)
    }

    /// Finds the leftmost-first match at or after `start` (only at `start` when
    /// `sticky`), with the backtracker's priorities. On success the slots are in
    /// [`Self::caps`] and the result is `(start, end)`.
    pub fn search(&mut self, prog_info: Option<&Program>, start: usize, sticky: bool) -> Result<Option<(usize, usize)>, WorkLimit> {
        let pike = self.pike;
        let prog = &pike.main;
        let len = self.units.len();
        if start > len {
            return Ok(None);
        }
        let anchored = prog_info.is_some_and(|p| p.anchored_start);
        if anchored && start > 0 && !sticky {
            return Ok(None);
        }
        let mut st = ProgState::new(prog, pike.nslots);
        let mut caps = std::mem::take(&mut st.tmp);
        let mut matched: Option<Vec<usize>> = None;
        let mut pos = start;
        if !sticky {
            match self.next_candidate(prog_info, pos) {
                Some(p) => pos = p,
                None => return Ok(None),
            }
        }
        let ns = pike.nslots;
        loop {
            if matched.is_none() && (!sticky || pos == start) && (!anchored || pos == 0) {
                caps.fill(NONE);
                self.add_thread(prog, &mut st.clist, &mut st.stack, 0, 0, pos, &mut caps)?;
            }
            if st.clist.live.is_empty() {
                if matched.is_some() || sticky || anchored || pos >= len {
                    break;
                }
                // Nothing in flight: jump to the next position a match can start at.
                match self.next_candidate(prog_info, pos + 1) {
                    Some(p) => {
                        pos = p;
                        st.clist.clear();
                        continue;
                    }
                    None => break,
                }
            }
            let next = if pos < len { Some((pos + 1, self.units[pos].u())) } else { None };
            st.nlist.clear();
            for i in 0..st.clist.live.len() {
                let (pc, _) = st.clist.live[i];
                let ok = match &prog.insts[pc as usize] {
                    PInst::Match => {
                        matched = Some(st.clist.slots[i * ns..(i + 1) * ns].to_vec());
                        // Lower-priority threads can never win now.
                        break;
                    }
                    PInst::Char(c) => next.is_some_and(|(_, u)| u == *c),
                    PInst::Set(idx) => next.is_some_and(|(_, u)| pike.sets[*idx as usize].contains(u)),
                    _ => false,
                };
                if ok {
                    let np = pos + 1;
                    caps.copy_from_slice(&st.clist.slots[i * ns..(i + 1) * ns]);
                    self.add_thread(prog, &mut st.nlist, &mut st.stack, pc + 1, 0, np, &mut caps)?;
                }
            }
            std::mem::swap(&mut st.clist, &mut st.nlist);
            if pos >= len {
                break;
            }
            pos += 1;
        }
        match matched {
            Some(m) => {
                let r = (m[0], m[1]);
                self.caps = m;
                Ok(Some(r))
            }
            None => Ok(None),
        }
    }

    /// The first position at or after `pos` where a match could start, using the
    /// literal prefix or first-unit set of the backtracking program.
    fn next_candidate(&self, info: Option<&Program>, pos: usize) -> Option<usize> {
        let len = self.units.len();
        let Some(info) = info else { return Some(pos) };
        if !info.prefix.is_empty() {
            let p0 = info.prefix[0];
            let mut p = pos;
            loop {
                let off = self.units[p.min(len)..].iter().position(|&u| u.u() == p0)?;
                p += off;
                if p + info.prefix.len() > len {
                    return None;
                }
                if self.units[p..p + info.prefix.len()].iter().zip(&info.prefix).all(|(a, b)| a.u() == *b) {
                    return Some(p);
                }
                p += 1;
            }
        }
        if let Some(first) = &info.first {
            let off = self.units[pos.min(len)..].iter().position(|&u| first.contains(u.u()))?;
            return Some(pos + off);
        }
        Some(pos)
    }
}

/// Consuming instructions of `prog`.
pub fn consuming_states(prog: &Prog) -> usize {
    prog.insts.iter().filter(|i| i.consumes()).count()
}
