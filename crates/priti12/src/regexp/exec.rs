//! Backtracking interpreter for compiled patterns.
//!
//! Choice points and state changes live on an explicit heap stack (an undo log), so the
//! length of the input never translates into native recursion: only lookaround nesting
//! recurses, and that is bounded by the pattern's own nesting. A step budget and a
//! stack-size cap turn catastrophic backtracking into an error instead of a hang.

use super::ast::AssertKind;
use super::charset;
use super::compile::{Inst, Program};

const NONE: usize = usize::MAX;
/// Instructions plus backtracks one search may execute.
pub const MAX_STEPS: u64 = 25_000_000;
/// Backtrack stack entries one search may hold.
const MAX_STACK: usize = 12_000_000;

#[derive(Debug)]
pub struct Limit;

#[derive(Clone, Copy, Debug)]
enum Bt {
    Branch { pc: u32, pos: usize },
    Cap { slot: u32, old: usize },
    Count { reg: u32, old: u64 },
    LoopPos { reg: u32, old: usize },
    /// Greedy single-unit repetition: give back one unit per backtrack.
    Greedy { pc: u32, min_pos: usize, pos: usize, back: bool },
    /// Lazy single-unit repetition: take one more unit per backtrack.
    Lazy { inst: u32, pos: usize, remaining: u64 },
    Barrier,
}

/// A unit of matcher input: a byte of an ASCII string, or a UTF-16 unit / code point.
pub trait Unit: Copy {
    fn u(self) -> u32;
}

impl Unit for u8 {
    #[inline(always)]
    fn u(self) -> u32 {
        self as u32
    }
}

impl Unit for u32 {
    #[inline(always)]
    fn u(self) -> u32 {
        self
    }
}

pub struct Exec<'a, U: Unit> {
    prog: &'a Program,
    units: &'a [U],
    pub caps: Vec<usize>,
    counts: Vec<u64>,
    loop_pos: Vec<usize>,
    stack: Vec<Bt>,
    pub steps: u64,
    /// Step budget of this search (`MAX_STEPS` unless lowered with [`Self::set_max_steps`]).
    max_steps: u64,
    guard: crate::stack::StackGuard,
}

#[inline]
pub(super) fn is_line_terminator(c: u32) -> bool {
    matches!(c, 0x0A | 0x0D | 0x2028 | 0x2029)
}

#[inline]
pub(super) fn is_word(c: u32, extended: bool) -> bool {
    matches!(c, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A) || (extended && (c == 0x17F || c == 0x212A))
}

/// Buffers one search needs, kept between searches of the same regex so a tokenizer
/// loop does not allocate four vectors per `exec`.
#[derive(Default, Debug)]
pub struct Scratch {
    caps: Vec<usize>,
    counts: Vec<u64>,
    loop_pos: Vec<usize>,
    stack: Vec<Bt>,
}

/// Backtrack entries a kept `Scratch` may hold on to; a search that needed more gives the
/// memory back instead of pinning it to the regex.
const KEEP_STACK: usize = 1 << 14;

impl<'a, U: Unit> Exec<'a, U> {
    /// A matcher over `units`, reusing the buffers of an earlier search (or fresh ones
    /// from `Scratch::default()`).
    pub fn with_scratch(prog: &'a Program, units: &'a [U], group_count: usize, sc: Scratch) -> Self {
        let Scratch { mut caps, mut counts, mut loop_pos, mut stack } = sc;
        caps.clear();
        caps.resize(2 * group_count + 2, NONE);
        counts.clear();
        counts.resize(prog.loops, 0);
        loop_pos.clear();
        loop_pos.resize(prog.loops, 0);
        stack.clear();
        Self { prog, units, caps, counts, loop_pos, stack, steps: 0, max_steps: MAX_STEPS, guard: crate::stack::StackGuard::new() }
    }

    /// Lowers the step budget: a caller with a linear-time fallback gives up on
    /// backtracking early instead of spending the whole budget first.
    pub fn set_max_steps(&mut self, n: u64) {
        self.max_steps = n.min(MAX_STEPS);
    }

    /// Length of the input in matcher units.
    pub fn units_len(&self) -> usize {
        self.units.len()
    }

    /// The buffers of this search, for the next one.
    pub fn into_scratch(self) -> Scratch {
        let mut stack = self.stack;
        if stack.capacity() > KEEP_STACK {
            stack = Vec::new();
        }
        Scratch { caps: self.caps, counts: self.counts, loop_pos: self.loop_pos, stack }
    }

    /// Tries to match at exactly `start`. Returns the end position.
    pub fn try_at(&mut self, start: usize) -> Result<Option<usize>, Limit> {
        self.caps.fill(NONE);
        self.stack.clear();
        self.run(0, start)
    }

    /// Finds the leftmost match at or after `start`.
    pub fn search(&mut self, start: usize, sticky: bool) -> Result<Option<(usize, usize)>, Limit> {
        let len = self.units.len();
        if sticky {
            return Ok(self.try_at(start)?.map(|e| (start, e)));
        }
        let prog = self.prog;
        // A leading `^` without `m` can only match at 0: try there and nowhere else, with
        // no scan of the rest of the input. A lexer that matches /^token/ against the
        // remaining source (the classic tokenizer loop) would otherwise read the whole
        // input on every token.
        if prog.anchored_start {
            if start > 0 {
                return Ok(None);
            }
            if !starts_with_units(self.units, &prog.prefix) {
                return Ok(None);
            }
            if let Some(first) = &prog.first
                && !self.units.first().is_some_and(|&u| first.contains(u.u()))
            {
                return Ok(None);
            }
            self.steps += 1;
            return Ok(self.try_at(0)?.map(|e| (0, e)));
        }
        let mut pos = start;
        // A match starting at `p` consumes the required literal at or after `p`, so no
        // match can start after the literal's last occurrence.
        let mut last_start = len;
        if !prog.required.is_empty() {
            let need = &prog.required[..];
            if start > len || len - start < need.len() {
                return Ok(None);
            }
            match rfind_units(&self.units[start..], need) {
                Some(off) => last_start = start + off,
                None => return Ok(None),
            }
        }
        while pos <= last_start {
            if prog.anchored_start && pos > 0 {
                return Ok(None);
            }
            if !prog.prefix.is_empty() {
                let p0 = prog.prefix[0];
                match self.units[pos.min(len)..].iter().position(|&u| u.u() == p0) {
                    Some(off) => pos += off,
                    None => return Ok(None),
                }
                if pos + prog.prefix.len() > len {
                    return Ok(None);
                }
                if !starts_with_units(&self.units[pos..], &prog.prefix) {
                    pos += 1;
                    continue;
                }
            } else if let Some(first) = &prog.first {
                while pos < len && !first.contains(self.units[pos].u()) {
                    pos += 1;
                }
                if pos >= len {
                    return Ok(None);
                }
            }
            self.steps += 1;
            if let Some(end) = self.try_at(pos)? {
                return Ok(Some((pos, end)));
            }
            pos += 1;
        }
        Ok(None)
    }

    #[inline]
    fn step(&self, pos: usize, back: bool) -> Option<(usize, u32)> {
        if back {
            if pos == 0 { None } else { Some((pos - 1, self.units[pos - 1].u())) }
        } else if pos < self.units.len() {
            Some((pos + 1, self.units[pos].u()))
        } else {
            None
        }
    }

    #[inline]
    fn push(&mut self, b: Bt) -> Result<(), Limit> {
        if self.stack.len() >= MAX_STACK {
            return Err(Limit);
        }
        self.stack.push(b);
        Ok(())
    }

    #[inline]
    fn set_cap(&mut self, slot: u32, val: usize) -> Result<(), Limit> {
        let old = self.caps[slot as usize];
        if old != val {
            self.push(Bt::Cap { slot, old })?;
            self.caps[slot as usize] = val;
        }
        Ok(())
    }

    /// Pops until a choice point; restores state on the way. `None` when exhausted
    /// (the stack bottom or a lookaround barrier, which is consumed).
    fn backtrack(&mut self) -> Result<Option<(usize, usize)>, Limit> {
        loop {
            self.steps += 1;
            if self.steps > self.max_steps {
                return Err(Limit);
            }
            let Some(b) = self.stack.pop() else { return Ok(None) };
            match b {
                Bt::Branch { pc, pos } => return Ok(Some((pc as usize, pos))),
                Bt::Cap { slot, old } => self.caps[slot as usize] = old,
                Bt::Count { reg, old } => self.counts[reg as usize] = old,
                Bt::LoopPos { reg, old } => self.loop_pos[reg as usize] = old,
                Bt::Barrier => return Ok(None),
                Bt::Greedy { pc, min_pos, pos, back } => {
                    let np = if back { pos + 1 } else { pos - 1 };
                    if np != min_pos {
                        self.stack.push(Bt::Greedy { pc, min_pos, pos: np, back });
                    }
                    return Ok(Some((pc as usize, np)));
                }
                Bt::Lazy { inst, pos, remaining } => {
                    let Inst::RepeatSet { idx, back, .. } = self.prog.insts[inst as usize] else {
                        unreachable!("lazy entry for a non-repeat instruction")
                    };
                    let Some((np, u)) = self.step(pos, back) else { continue };
                    if !self.prog.sets[idx as usize].contains(u) {
                        continue;
                    }
                    if remaining > 1 {
                        self.stack.push(Bt::Lazy { inst, pos: np, remaining: remaining - 1 });
                    }
                    return Ok(Some((inst as usize + 1, np)));
                }
            }
        }
    }

    /// Undoes every entry above `base` (inclusive of the barrier at `base`).
    fn unwind_to(&mut self, base: usize) {
        while self.stack.len() > base {
            match self.stack.pop().expect("entry") {
                Bt::Cap { slot, old } => self.caps[slot as usize] = old,
                Bt::Count { reg, old } => self.counts[reg as usize] = old,
                Bt::LoopPos { reg, old } => self.loop_pos[reg as usize] = old,
                _ => {}
            }
        }
    }

    /// Commits a successful positive lookaround: drops its choice points and barrier but
    /// keeps the undo entries so outer backtracking still restores captures.
    fn commit_from(&mut self, base: usize) {
        let mut w = base;
        for r in base..self.stack.len() {
            let e = self.stack[r];
            if matches!(e, Bt::Cap { .. } | Bt::Count { .. } | Bt::LoopPos { .. }) {
                self.stack[w] = e;
                w += 1;
            }
        }
        self.stack.truncate(w);
    }

    fn chars_eq(a: u32, b: u32, ignore_case: bool, unicode: bool) -> bool {
        a == b || (ignore_case && charset::canonical(a, unicode) == charset::canonical(b, unicode))
    }

    fn run(&mut self, mut pc: usize, mut pos: usize) -> Result<Option<usize>, Limit> {
        let prog = self.prog;
        let insts = &prog.insts;
        loop {
            self.steps += 1;
            if self.steps > self.max_steps {
                return Err(Limit);
            }
            let ok = match &insts[pc] {
                Inst::Char { c, back } => match self.step(pos, *back) {
                    Some((np, u)) if u == *c => {
                        pos = np;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Set { idx, back } => match self.step(pos, *back) {
                    Some((np, u)) if prog.sets[*idx as usize].contains(u) => {
                        pos = np;
                        pc += 1;
                        true
                    }
                    _ => false,
                },
                Inst::Assert { kind, multiline, unicode_ignore_case } => {
                    let u = self.units;
                    let ok = match kind {
                        AssertKind::Start => pos == 0 || (*multiline && is_line_terminator(u[pos - 1].u())),
                        AssertKind::End => pos == u.len() || (*multiline && is_line_terminator(u[pos].u())),
                        AssertKind::WordBoundary | AssertKind::NotWordBoundary => {
                            let a = pos > 0 && is_word(u[pos - 1].u(), *unicode_ignore_case);
                            let b = pos < u.len() && is_word(u[pos].u(), *unicode_ignore_case);
                            (a != b) == (*kind == AssertKind::WordBoundary)
                        }
                    };
                    if ok {
                        pc += 1;
                    }
                    ok
                }
                Inst::Split { next, alt } => {
                    self.push(Bt::Branch { pc: *alt as u32, pos })?;
                    pc = *next;
                    true
                }
                Inst::Jmp(t) => {
                    pc = *t;
                    true
                }
                Inst::Save(slot) => {
                    self.set_cap(*slot, pos)?;
                    pc += 1;
                    true
                }
                Inst::ClearCaps { from, to } => {
                    for s in *from..*to {
                        self.set_cap(s, NONE)?;
                    }
                    pc += 1;
                    true
                }
                Inst::Backref { groups, ignore_case, unicode, back } => {
                    let mut span = None;
                    for &g in groups.iter() {
                        let (s, e) = (self.caps[2 * g as usize + 2], self.caps[2 * g as usize + 3]);
                        if s != NONE && e != NONE {
                            span = Some((s, e));
                            break;
                        }
                    }
                    match span {
                        None => {
                            pc += 1;
                            true
                        }
                        Some((s, e)) => {
                            let len = e - s;
                            let u = self.units;
                            let start = if *back {
                                if pos < len { None } else { Some(pos - len) }
                            } else if pos + len <= u.len() {
                                Some(pos)
                            } else {
                                None
                            };
                            match start {
                                Some(st) if (0..len).all(|i| Self::chars_eq(u[st + i].u(), u[s + i].u(), *ignore_case, *unicode)) => {
                                    pos = if *back { st } else { st + len };
                                    pc += 1;
                                    true
                                }
                                _ => false,
                            }
                        }
                    }
                }
                Inst::LoopInit(reg) => {
                    let r = *reg as usize;
                    let old = self.counts[r];
                    self.push(Bt::Count { reg: *reg, old })?;
                    self.counts[r] = 0;
                    pc += 1;
                    true
                }
                Inst::LoopHead { reg, min, max, greedy, exit } => {
                    let c = self.counts[*reg as usize];
                    if c < *min {
                        pc += 1;
                    } else if c >= *max {
                        pc = *exit;
                    } else if *greedy {
                        self.push(Bt::Branch { pc: *exit as u32, pos })?;
                        pc += 1;
                    } else {
                        self.push(Bt::Branch { pc: pc as u32 + 1, pos })?;
                        pc = *exit;
                    }
                    true
                }
                Inst::LoopEnter(reg) => {
                    let r = *reg as usize;
                    let old = self.loop_pos[r];
                    self.push(Bt::LoopPos { reg: *reg, old })?;
                    self.loop_pos[r] = pos;
                    pc += 1;
                    true
                }
                Inst::LoopTail { reg, min, head } => {
                    let r = *reg as usize;
                    let c = self.counts[r];
                    if c >= *min && pos == self.loop_pos[r] {
                        false
                    } else {
                        self.push(Bt::Count { reg: *reg, old: c })?;
                        self.counts[r] = c.saturating_add(1);
                        pc = *head;
                        true
                    }
                }
                Inst::RepeatSet { idx, min, max, greedy, back } => {
                    let set = &prog.sets[*idx as usize];
                    let mut p = pos;
                    let mut ok = true;
                    let mut n = 0u64;
                    while n < *min {
                        match self.step(p, *back) {
                            Some((np, u)) if set.contains(u) => p = np,
                            _ => {
                                ok = false;
                                break;
                            }
                        }
                        n += 1;
                    }
                    if ok {
                        let extra = max - min;
                        if *greedy {
                            let min_pos = p;
                            let mut k = 0u64;
                            while k < extra {
                                match self.step(p, *back) {
                                    Some((np, u)) if set.contains(u) => p = np,
                                    _ => break,
                                }
                                k += 1;
                            }
                            self.steps += k / 8;
                            if p != min_pos {
                                self.push(Bt::Greedy { pc: pc as u32 + 1, min_pos, pos: p, back: *back })?;
                            }
                        } else if extra > 0 {
                            self.push(Bt::Lazy { inst: pc as u32, pos: p, remaining: extra })?;
                        }
                        pos = p;
                        pc += 1;
                    }
                    ok
                }
                Inst::Look { negative, end } => {
                    if self.guard.exceeded() {
                        return Err(Limit);
                    }
                    let (negative, end) = (*negative, *end);
                    let base = self.stack.len();
                    self.push(Bt::Barrier)?;
                    let r = self.run(pc + 1, pos)?;
                    match (r.is_some(), negative) {
                        (true, false) => {
                            self.commit_from(base);
                            pc = end;
                            true
                        }
                        (true, true) => {
                            self.unwind_to(base);
                            false
                        }
                        (false, true) => {
                            pc = end;
                            true
                        }
                        (false, false) => false,
                    }
                }
                Inst::LookEnd | Inst::Match => return Ok(Some(pos)),
            };
            if !ok {
                match self.backtrack()? {
                    Some((p, q)) => {
                        pc = p;
                        pos = q;
                    }
                    None => return Ok(None),
                }
            }
        }
    }
}

/// True when the program needs a literal that `units[start..]` does not contain, so no
/// match can start at or after `start`.
pub fn lacks_required<U: Unit>(prog: &Program, units: &[U], start: usize) -> bool {
    let need = &prog.required[..];
    if need.is_empty() {
        return false;
    }
    let len = units.len();
    start > len || len - start < need.len() || rfind_units(&units[start..], need).is_none()
}

/// The start of the last occurrence of `need` (non-empty) in `hay`: a scan for its first
/// unit, comparing the rest only there.
fn rfind_units<U: Unit>(hay: &[U], need: &[u32]) -> Option<usize> {
    let n = need.len();
    if n == 0 || hay.len() < n {
        return if n == 0 { Some(hay.len()) } else { None };
    }
    let (first, rest) = (need[0], &need[1..]);
    let mut i = hay.len() - n + 1;
    while i > 0 {
        i -= 1;
        if hay[i].u() == first && starts_with_units(&hay[i + 1..], rest) {
            return Some(i);
        }
    }
    None
}

#[inline]
fn starts_with_units<U: Unit>(hay: &[U], need: &[u32]) -> bool {
    hay.len() >= need.len() && hay.iter().zip(need).all(|(&h, &n)| h.u() == n)
}
