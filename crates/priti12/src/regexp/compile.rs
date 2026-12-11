//! Lowers a pattern tree to a program for the backtracking interpreter in
//! [`super::exec`]. Lookbehind bodies are compiled to match right-to-left.

use super::ast::{AssertKind, ClassSet, Node, ScopedFlags};
use super::charset::{self, CharSet};

/// A set as used by the interpreter: membership test with an ASCII fast path.
#[derive(Clone, Debug)]
pub struct MatchSet {
    pub ascii: u128,
    pub set: CharSet,
}

impl MatchSet {
    pub fn new(set: CharSet) -> Self {
        Self { ascii: set.ascii_mask(), set }
    }

    #[inline]
    pub fn contains(&self, c: u32) -> bool {
        if c < 128 { (self.ascii >> c) & 1 != 0 } else { self.set.contains(c) }
    }
}

#[derive(Clone, Debug)]
pub enum Inst {
    /// Consume one unit equal to the given one.
    Char { c: u32, back: bool },
    /// Consume one unit that is in `sets[idx]`.
    Set { idx: u32, back: bool },
    Assert { kind: AssertKind, multiline: bool, unicode_ignore_case: bool },
    /// Continue at `next`, recording `alt` as the backtrack alternative.
    Split { next: usize, alt: usize },
    Jmp(usize),
    /// Store the current position into capture slot `slot` (2 * group + 0/1).
    Save(u32),
    /// Reset capture slots `from..to` (each loop iteration starts with fresh captures).
    ClearCaps { from: u32, to: u32 },
    Backref { groups: Box<[u32]>, ignore_case: bool, unicode: bool, back: bool },
    /// Loop counter `reg` := 0.
    LoopInit(u32),
    /// Decide whether to run another iteration of loop `reg`; the body starts at the
    /// next instruction and `exit` follows the loop.
    LoopHead { reg: u32, min: u64, max: u64, greedy: bool, exit: usize },
    /// Records where the current iteration of loop `reg` starts.
    LoopEnter(u32),
    /// End of an iteration: rejects empty optional iterations, counts, jumps to `head`.
    LoopTail { reg: u32, min: u64, head: usize },
    /// Repetition of a single-unit matcher (`[a-z]*`, `.+?`, `x{2,5}`).
    RepeatSet { idx: u32, min: u64, max: u64, greedy: bool, back: bool },
    /// Lookaround; the body runs from the next instruction up to its `LookEnd`, and
    /// matching continues at `end`.
    Look { negative: bool, end: usize },
    LookEnd,
    Match,
}

pub struct Program {
    pub insts: Vec<Inst>,
    pub sets: Vec<MatchSet>,
    pub loops: usize,
    /// Units a match can start with when the pattern cannot match empty and begins
    /// with a consuming element (used to skip impossible start positions).
    pub first: Option<MatchSet>,
    /// The pattern can only match at position 0 (leading `^` without `m`).
    pub anchored_start: bool,
    /// A literal prefix every match starts with (no case folding).
    pub prefix: Vec<u32>,
    /// A literal every match consumes somewhere (no case folding).
    pub required: Vec<u32>,
}

struct Compiler {
    insts: Vec<Inst>,
    sets: Vec<MatchSet>,
    loops: u32,
    unicode: bool,
    max_char: u32,
}

pub fn compile(root: &Node, flags: ScopedFlags, unicode: bool) -> Result<Program, String> {
    let mut c = Compiler {
        insts: Vec::new(),
        sets: Vec::new(),
        loops: 0,
        unicode,
        max_char: if unicode { charset::MAX_CP } else { 0xFFFF },
    };
    c.insts.push(Inst::Save(0));
    c.node(root, flags, false)?;
    c.insts.push(Inst::Save(1));
    c.insts.push(Inst::Match);
    if c.insts.len() > 50_000_000 {
        return Err("regular expression too large".into());
    }
    let first = first_set(root, flags, unicode).map(MatchSet::new);
    let anchored_start = starts_anchored(root, flags);
    let prefix = literal_prefix(root);
    let required = if prefix.len() >= 2 { Vec::new() } else { required_literal(root) };
    Ok(Program { insts: c.insts, sets: c.sets, loops: c.loops as usize, first, anchored_start, prefix, required })
}

impl Compiler {
    fn set(&mut self, s: CharSet) -> u32 {
        self.sets.push(MatchSet::new(s));
        (self.sets.len() - 1) as u32
    }

    fn emit(&mut self, i: Inst) -> usize {
        self.insts.push(i);
        self.insts.len() - 1
    }

    fn pc(&self) -> usize {
        self.insts.len()
    }

    fn patch_split_alt(&mut self, at: usize, target: usize) {
        if let Inst::Split { alt, .. } = &mut self.insts[at] {
            *alt = target;
        }
    }

    fn node(&mut self, n: &Node, f: ScopedFlags, back: bool) -> Result<(), String> {
        if self.insts.len() > 50_000_000 {
            return Err("regular expression too large".into());
        }
        match n {
            Node::Empty => {}
            Node::Seq(items) => {
                if back {
                    for it in items.iter().rev() {
                        self.node(it, f, back)?;
                    }
                } else {
                    for it in items {
                        self.node(it, f, back)?;
                    }
                }
            }
            Node::Alt(alts) => {
                let mut jumps = Vec::new();
                for (i, a) in alts.iter().enumerate() {
                    if i + 1 < alts.len() {
                        let split = self.emit(Inst::Split { next: 0, alt: 0 });
                        if let Inst::Split { next, .. } = &mut self.insts[split] {
                            *next = split + 1;
                        }
                        self.node(a, f, back)?;
                        jumps.push(self.emit(Inst::Jmp(0)));
                        let here = self.pc();
                        self.patch_split_alt(split, here);
                    } else {
                        self.node(a, f, back)?;
                    }
                }
                let end = self.pc();
                for j in jumps {
                    self.insts[j] = Inst::Jmp(end);
                }
            }
            Node::Char(c) => {
                self.emit(Inst::Char { c: *c, back });
            }
            Node::Dot => {
                let s = self.dot_set(f);
                let idx = self.set(s);
                self.emit(Inst::Set { idx, back });
            }
            Node::Class(cs) => self.class(cs, f, back)?,
            Node::Assert(kind) => {
                self.emit(Inst::Assert {
                    kind: *kind,
                    multiline: f.multiline,
                    unicode_ignore_case: self.unicode && f.ignore_case,
                });
            }
            Node::Group { index, body } => {
                let (open, close) = (2 * *index as u32 + 2, 2 * *index as u32 + 3);
                // Slots 0/1 hold the whole match; group n uses 2n+2 / 2n+3.
                if back {
                    self.emit(Inst::Save(close));
                    self.node(body, f, back)?;
                    self.emit(Inst::Save(open));
                } else {
                    self.emit(Inst::Save(open));
                    self.node(body, f, back)?;
                    self.emit(Inst::Save(close));
                }
            }
            Node::NonCap { mods, body } => {
                let mut g = f;
                if let Some((add, remove)) = mods {
                    if add.ignore_case {
                        g.ignore_case = true;
                    }
                    if add.multiline {
                        g.multiline = true;
                    }
                    if add.dot_all {
                        g.dot_all = true;
                    }
                    if remove.ignore_case {
                        g.ignore_case = false;
                    }
                    if remove.multiline {
                        g.multiline = false;
                    }
                    if remove.dot_all {
                        g.dot_all = false;
                    }
                }
                self.node(body, g, back)?;
            }
            Node::Repeat { body, min, max, greedy, first_cap, end_cap } => {
                self.repeat(body, *min, *max, *greedy, *first_cap, *end_cap, f, back)?;
            }
            Node::Backref(groups) => {
                self.emit(Inst::Backref {
                    groups: groups.iter().map(|&g| g as u32).collect(),
                    ignore_case: f.ignore_case,
                    unicode: self.unicode,
                    back,
                });
            }
            Node::NamedBackref(_) => return Err("Invalid named capture referenced".into()),
            Node::Look { ahead, negative, body } => {
                let at = self.emit(Inst::Look { negative: *negative, end: 0 });
                self.node(body, f, !*ahead)?;
                self.emit(Inst::LookEnd);
                let end = self.pc();
                if let Inst::Look { end: e, .. } = &mut self.insts[at] {
                    *e = end;
                }
            }
        }
        Ok(())
    }

    fn dot_set(&self, f: ScopedFlags) -> CharSet {
        if f.dot_all {
            CharSet::all(self.max_char)
        } else {
            charset::line_terminators().complement(self.max_char)
        }
    }

    fn class(&mut self, cs: &ClassSet, f: ScopedFlags, back: bool) -> Result<(), String> {
        if cs.strings.is_empty() {
            let idx = self.set(cs.chars.clone());
            self.emit(Inst::Set { idx, back });
            return Ok(());
        }
        // Strings first, longest first, then the single characters.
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
        let node = Node::Alt(alts);
        self.node(&node, f, back)
    }

    fn single_unit_set(&self, n: &Node, f: ScopedFlags) -> Option<CharSet> {
        match n {
            Node::Char(c) => Some(CharSet::single(*c)),
            Node::Dot => Some(self.dot_set(f)),
            Node::Class(cs) if cs.strings.is_empty() => Some(cs.chars.clone()),
            Node::NonCap { mods: None, body } => self.single_unit_set(body, f),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &mut self,
        body: &Node,
        min: u64,
        max: Option<u64>,
        greedy: bool,
        first_cap: usize,
        end_cap: usize,
        f: ScopedFlags,
        back: bool,
    ) -> Result<(), String> {
        let max_v = max.unwrap_or(u64::MAX);
        if max_v == 0 {
            return Ok(());
        }
        if min == 1 && max_v == 1 {
            return self.node(body, f, back);
        }
        if first_cap == end_cap
            && let Some(s) = self.single_unit_set(body, f)
        {
            let idx = self.set(s);
            self.emit(Inst::RepeatSet { idx, min, max: max_v, greedy, back });
            return Ok(());
        }
        // Small fixed counts of simple bodies are unrolled.
        if first_cap == end_cap && min == max_v && min <= 4 && node_size(body) <= 8 {
            for _ in 0..min {
                self.node(body, f, back)?;
            }
            return Ok(());
        }
        let reg = self.loops;
        self.loops += 1;
        self.emit(Inst::LoopInit(reg));
        let head = self.emit(Inst::LoopHead { reg, min, max: max_v, greedy, exit: 0 });
        self.emit(Inst::LoopEnter(reg));
        if first_cap < end_cap {
            self.emit(Inst::ClearCaps { from: 2 * first_cap as u32 + 2, to: 2 * end_cap as u32 + 2 });
        }
        self.node(body, f, back)?;
        self.emit(Inst::LoopTail { reg, min, head });
        let exit = self.pc();
        if let Inst::LoopHead { exit: e, .. } = &mut self.insts[head] {
            *e = exit;
        }
        Ok(())
    }
}

fn node_size(n: &Node) -> usize {
    match n {
        Node::Seq(v) | Node::Alt(v) => v.iter().map(node_size).sum::<usize>() + 1,
        Node::Group { body, .. } | Node::NonCap { body, .. } | Node::Repeat { body, .. } | Node::Look { body, .. } => {
            node_size(body) + 2
        }
        _ => 1,
    }
}

/// The set of units a match must start with, if it is determined by a leading
/// consuming element and the pattern cannot match the empty string.
fn first_set(n: &Node, f: ScopedFlags, unicode: bool) -> Option<CharSet> {
    match first_info(n, f, unicode) {
        First::Set(s) => Some(s),
        _ => None,
    }
}

enum First {
    /// Always consumes a unit from this set first.
    Set(CharSet),
    /// Matches empty without inspecting input.
    Empty,
    /// Unknown.
    Any,
}

fn first_info(n: &Node, f: ScopedFlags, unicode: bool) -> First {
    let max = if unicode { charset::MAX_CP } else { 0xFFFF };
    match n {
        Node::Empty => First::Empty,
        Node::Char(c) => First::Set(CharSet::single(*c)),
        Node::Dot => First::Set(if f.dot_all { CharSet::all(max) } else { charset::line_terminators().complement(max) }),
        Node::Class(cs) if cs.strings.is_empty() => First::Set(cs.chars.clone()),
        Node::Class(cs) => {
            if cs.strings.iter().any(|s| s.is_empty()) {
                return First::Any;
            }
            let mut s = cs.chars.clone();
            for st in &cs.strings {
                if f.ignore_case {
                    let mut x = CharSet::single(st[0]);
                    x.close_over_case(unicode);
                    s.add_set(&x);
                } else {
                    s.add(st[0]);
                }
            }
            First::Set(s)
        }
        Node::Seq(items) => {
            for it in items {
                match first_info(it, f, unicode) {
                    First::Empty => continue,
                    other => return other,
                }
            }
            First::Empty
        }
        Node::Alt(alts) => {
            let mut acc = CharSet::new();
            for a in alts {
                match first_info(a, f, unicode) {
                    First::Set(s) => acc.add_set(&s),
                    _ => return First::Any,
                }
            }
            First::Set(acc)
        }
        Node::Group { body, .. } | Node::NonCap { mods: None, body } => first_info(body, f, unicode),
        Node::Repeat { body, min, .. } if *min >= 1 => first_info(body, f, unicode),
        Node::Assert(AssertKind::Start) => First::Empty,
        _ => First::Any,
    }
}

fn starts_anchored(n: &Node, f: ScopedFlags) -> bool {
    match n {
        Node::Assert(AssertKind::Start) => !f.multiline,
        Node::Seq(items) => items.first().is_some_and(|it| starts_anchored(it, f)),
        Node::Alt(alts) => !alts.is_empty() && alts.iter().all(|a| starts_anchored(a, f)),
        Node::Group { body, .. } | Node::NonCap { mods: None, body } => starts_anchored(body, f),
        _ => false,
    }
}

fn literal_prefix(n: &Node) -> Vec<u32> {
    let mut out = Vec::new();
    fn walk(n: &Node, out: &mut Vec<u32>) -> bool {
        match n {
            Node::Char(c) => {
                out.push(*c);
                true
            }
            Node::Seq(items) => {
                for it in items {
                    if !walk(it, out) {
                        return false;
                    }
                }
                true
            }
            Node::NonCap { mods: None, body } => walk(body, out),
            _ => false,
        }
    }
    walk(n, &mut out);
    out
}

/// The longest run of literal characters that every match must consume, found in the
/// mandatory top-level sequence. Lets a search fail fast, or stop early, when the input
/// lacks it.
fn required_literal(n: &Node) -> Vec<u32> {
    fn walk(n: &Node, cur: &mut Vec<u32>, best: &mut Vec<u32>) {
        match n {
            Node::Char(c) => cur.push(*c),
            Node::Seq(items) => {
                for it in items {
                    walk(it, cur, best);
                }
            }
            Node::Group { body, .. } | Node::NonCap { body, .. } => walk(body, cur, best),
            Node::Repeat { body, min, max, .. } if *min >= 1 && *max == Some(*min) && *min <= 16 => {
                for _ in 0..*min {
                    walk(body, cur, best);
                }
            }
            Node::Empty => {}
            Node::Repeat { body, min, .. } if *min >= 1 => {
                flush(cur, best);
                walk(body, cur, best);
                flush(cur, best);
            }
            _ => flush(cur, best),
        }
    }
    fn flush(cur: &mut Vec<u32>, best: &mut Vec<u32>) {
        if cur.len() > best.len() {
            *best = cur.clone();
        }
        cur.clear();
    }
    let (mut cur, mut best) = (Vec::new(), Vec::new());
    walk(n, &mut cur, &mut best);
    flush(&mut cur, &mut best);
    best
}
