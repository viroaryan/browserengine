//! Pure-Rust ECMAScript regular expression parser and backtracking matcher.
//!
//! Supports flags `g`, `i`, `m`, `s`, `u`, `y` (plus `d`/`v`), character classes,
//! greedy and lazy quantifiers, capturing / non-capturing / named groups,
//! backreferences (`\1`, `\k<name>`), lookahead (`(?=...)`, `(?!...)`), and
//! lookbehind (`(?<=...)`, `(?<!...)`). Operates on UTF-16 code units (or Unicode
//! code points when `u` is set, mapped back to UTF-16 offsets) with a step cap
//! to prevent catastrophic backtracking hangs.

use std::collections::HashMap;
use std::rc::Rc;

const MAX_BACKTRACK_STEPS: usize = 5_000_000;

/// A search gave up after `MAX_BACKTRACK_STEPS` (catastrophic backtracking).
#[derive(Debug, Clone, Copy)]
pub struct BacktrackLimit;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegExpFlags {
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub unicode: bool,
    pub sticky: bool,
    pub has_indices: bool,
    pub unicode_sets: bool,
}

impl RegExpFlags {
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut f = Self::default();
        for ch in s.chars() {
            let slot = match ch {
                'g' => &mut f.global,
                'i' => &mut f.ignore_case,
                'm' => &mut f.multiline,
                's' => &mut f.dot_all,
                'u' => &mut f.unicode,
                'y' => &mut f.sticky,
                'd' => &mut f.has_indices,
                'v' => &mut f.unicode_sets,
                _ => return Err(format!("Invalid regular expression flags: '{s}'")),
            };
            if *slot {
                return Err(format!("Invalid regular expression flags: '{s}'"));
            }
            *slot = true;
        }
        if f.unicode && f.unicode_sets {
            return Err(format!("Invalid regular expression flags: '{s}'"));
        }
        Ok(f)
    }

    pub fn to_canonical_string(self) -> String {
        let mut out = String::with_capacity(8);
        if self.has_indices {
            out.push('d');
        }
        if self.global {
            out.push('g');
        }
        if self.ignore_case {
            out.push('i');
        }
        if self.multiline {
            out.push('m');
        }
        if self.dot_all {
            out.push('s');
        }
        if self.unicode {
            out.push('u');
        }
        if self.unicode_sets {
            out.push('v');
        }
        if self.sticky {
            out.push('y');
        }
        out
    }
}

#[derive(Clone, Debug)]
struct LiteralPrefilter {
    /// Required literal units (pre-folded when `ignore_case` is true).
    lit: Vec<u32>,
    /// Minimum offset from match start `pos`.
    min_prefix: usize,
    /// Maximum offset from match start `pos` (`None` if unbounded prefix like `.*`).
    max_prefix: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct CompiledRegExp {
    pub source: Rc<str>,
    pub flags: RegExpFlags,
    root: Node,
    prefilter: Option<LiteralPrefilter>,
    /// Precomputed 128-bit ASCII mask for the mandatory first unit consumed by `root`, if known.
    first_ascii_mask: Option<u128>,
    pub group_count: usize,
    pub named_groups: Vec<(Rc<str>, usize)>,
}

#[derive(Clone, Debug)]
pub struct MatchResult {
    /// UTF-16 code unit start offset.
    pub start: usize,
    /// UTF-16 code unit end offset.
    pub end: usize,
    /// Capture slots `1..=group_count` as UTF-16 `(start, end)` ranges.
    pub captures: Vec<Option<(usize, usize)>>,
}

#[derive(Clone, Debug)]
enum ClassAtom {
    Single(u32),
    Range(u32, u32),
    Digit(bool),
    Word(bool),
    Space(bool),
    UnicodeProp { name: String, negated: bool },
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Seq(Vec<Node>),
    Alt(Vec<Node>),
    Char(u32),
    Any,
    Class { negated: bool, items: Vec<ClassAtom>, ascii_mask: u128 },
    StartAnchor,
    EndAnchor,
    WordBoundary { negated: bool },
    Group { index: usize, body: Box<Node> },
    NonCap(Box<Node>),
    Repeat { body: Box<Node>, min: usize, max: Option<usize>, greedy: bool, cap_start: usize, cap_end: usize },
    Backref(usize),
    Lookahead { positive: bool, body: Box<Node> },
    Lookbehind { positive: bool, body: Box<Node> },
}

impl CompiledRegExp {
    pub fn compile(pattern: &str, flags_str: &str) -> Result<Self, String> {
        let flags = RegExpFlags::parse(flags_str)?;
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = PatternParser {
            chars: &chars,
            pos: 0,
            flags,
            group_count: 0,
            named_groups: Vec::new(),
            named_map: HashMap::new(),
            pending_named_refs: Vec::new(),
            guard: crate::stack::StackGuard::new(),
        };
        let mut root = p.parse_alt()?;
        if p.pos < p.chars.len() {
            return Err(format!("Unexpected ')' in regular expression /{pattern}/"));
        }
        if !p.pending_named_refs.is_empty() {
            // Resolve any forward named backreferences `\k<name>`.
            resolve_named_refs(&mut root, &p.pending_named_refs, &p.named_map)?;
        }
        let source_str = if pattern.is_empty() { "(?:)".to_string() } else { escape_source(pattern) };
        let prefilter = if !flags.sticky && !has_nested_quantifier(&root) {
            extract_prefilter(&root, flags.ignore_case)
        } else {
            None
        };
        let first_ascii_mask = compute_first_ascii_mask(&root, flags.ignore_case);
        Ok(Self {
            source: Rc::from(source_str),
            flags,
            root,
            prefilter,
            first_ascii_mask,
            group_count: p.group_count,
            named_groups: p.named_groups,
        })
    }

    /// Searches `input` starting at UTF-16 code-unit offset `start_utf16`.
    /// `Err` means the pattern backtracked past the step budget (catastrophic backtracking):
    /// the caller throws instead of hanging or silently reporting "no match".
    pub fn exec(&self, input: &str, start_utf16: usize) -> Result<Option<MatchResult>, BacktrackLimit> {
        let enc = Encoded::new(input, self.is_unicode());
        self.exec_encoded(&enc, start_utf16)
    }

    /// Whether matching works on code points (`u`/`v` flags) rather than UTF-16 units.
    pub fn is_unicode(&self) -> bool {
        self.flags.unicode || self.flags.unicode_sets
    }

    /// Like [`Self::exec`] on an input encoded once with [`Encoded::new`]: global searches
    /// over a long string reuse one encoding instead of re-encoding it per match.
    pub fn exec_encoded(&self, enc: &Encoded, start_utf16: usize) -> Result<Option<MatchResult>, BacktrackLimit> {
        let mut steps = 0;
        let r = self.exec_inner(enc, start_utf16, &mut steps);
        if steps > MAX_BACKTRACK_STEPS { Err(BacktrackLimit) } else { Ok(r) }
    }

    fn exec_inner(&self, enc: &Encoded, start_utf16: usize, steps_out: &mut usize) -> Option<MatchResult> {
        let (units, idx_to_utf16, utf16_to_idx) = (&enc.units, &enc.idx_to_utf16, &enc.utf16_to_idx);
        if start_utf16 > enc.len_utf16 {
            return None;
        }
        let start_idx = if enc.unicode { utf16_to_idx[start_utf16] } else { start_utf16 };

        let mut inline_caps = [None; 16];
        let mut heap_caps = if self.group_count > 16 { vec![None; self.group_count] } else { Vec::new() };
        let caps: &mut [Option<(usize, usize)>] = if self.group_count <= 16 {
            &mut inline_caps[..self.group_count]
        } else {
            &mut heap_caps
        };
        if self.flags.sticky {
            let mut m = Matcher { units, flags: self.flags, steps: 0, guard: crate::stack::StackGuard::new() };
            let r = m.match_node(&self.root, start_idx, caps, false);
            *steps_out = m.steps;
            if let Some(end_idx) = r {
                return Some(build_result(start_idx, end_idx, caps, idx_to_utf16));
            }
            return None;
        }

        let mut m = Matcher { units, flags: self.flags, steps: 0, guard: crate::stack::StackGuard::new() };
        let mut pos = start_idx;
        let max_pos = if self.first_ascii_mask.is_some() { units.len().saturating_sub(1) } else { units.len() };
        let mut cached_lit_hit: Option<usize> = None;
        if self.first_ascii_mask.is_some() && pos >= units.len() {
            return None;
        }
        while pos <= max_pos {
            if let Some(mask) = self.first_ascii_mask {
                while pos < units.len() {
                    let ch = units[pos];
                    if ch >= 128 || ((mask >> ch) & 1) != 0 {
                        break;
                    }
                    pos += 1;
                }
                if pos >= units.len() {
                    break;
                }
            }
            if let Some(pf) = &self.prefilter {
                let search_from = pos + pf.min_prefix;
                if search_from + pf.lit.len() > units.len() {
                    break;
                }
                let abs_hit = if let Some(h) = cached_lit_hit
                    && h >= search_from
                {
                    h
                } else {
                    let Some(rel_hit) = find_literal(&units[search_from..], &pf.lit, self.flags.ignore_case) else {
                        break;
                    };
                    let hit = search_from + rel_hit;
                    cached_lit_hit = Some(hit);
                    hit
                };
                if let Some(max_p) = pf.max_prefix {
                    let earliest = abs_hit.saturating_sub(max_p);
                    if earliest > pos {
                        pos = earliest;
                        continue;
                    }
                }
            }
            if !m.tick() {
                break;
            }
            if !caps.is_empty() {
                caps.fill(None);
            }
            let r = m.match_node(&self.root, pos, caps, false);
            *steps_out = m.steps;
            if m.steps > MAX_BACKTRACK_STEPS {
                return None;
            }
            if let Some(end_idx) = r {
                return Some(build_result(pos, end_idx, caps, idx_to_utf16));
            }
            pos += 1;
        }
        *steps_out = m.steps;
        None
    }

    /// Returns the next UTF-16 position after an empty match (handles surrogate pairs when `u` is set).
    pub fn advance_index(&self, input: &str, utf16_index: usize) -> usize {
        let units: Vec<u16> = input.encode_utf16().collect();
        if utf16_index >= units.len() {
            return utf16_index + 1;
        }
        if (self.flags.unicode || self.flags.unicode_sets)
            && (0xD800..=0xDBFF).contains(&units[utf16_index])
            && utf16_index + 1 < units.len()
            && (0xDC00..=0xDFFF).contains(&units[utf16_index + 1])
        {
            return utf16_index + 2;
        }
        utf16_index + 1
    }
}

fn escape_source(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push('\\');
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            '[' => {
                in_class = true;
                out.push(c);
            }
            ']' => {
                in_class = false;
                out.push(c);
            }
            '/' if !in_class => {
                out.push_str("\\/");
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

/// Encodes `input` into either Unicode code points (`unicode = true`) or UTF-16 code units,
/// along with bidirectional index maps between match units and UTF-16 code unit offsets.
/// A regex input converted to the matcher's units, with UTF-16 offset maps.
#[derive(Debug)]
pub struct Encoded {
    units: Vec<u32>,
    idx_to_utf16: Vec<usize>,
    utf16_to_idx: Vec<usize>,
    pub unicode: bool,
    pub ascii: bool,
    pub len_utf16: usize,
}

impl Encoded {
    pub fn new(input: &str, unicode: bool) -> Self {
        let ascii = input.is_ascii();
        let (units, idx_to_utf16, utf16_to_idx) = encode_input_known_ascii(input, unicode, ascii);
        let len_utf16 = if unicode {
            *idx_to_utf16.last().unwrap_or(&0)
        } else {
            units.len()
        };
        Self { units, idx_to_utf16, utf16_to_idx, unicode, ascii, len_utf16 }
    }
}

fn encode_input_known_ascii(input: &str, unicode: bool, ascii: bool) -> (Vec<u32>, Vec<usize>, Vec<usize>) {
    if !unicode {
        let units: Vec<u32> = if ascii {
            input.bytes().map(u32::from).collect()
        } else {
            input.encode_utf16().map(u32::from).collect()
        };
        return (units, Vec::new(), Vec::new());
    }
    let mut units = Vec::with_capacity(input.len());
    let mut idx_to_utf16 = Vec::with_capacity(input.len() + 1);
    let mut utf16_to_idx = Vec::with_capacity(input.len() + 1);
    let mut u16_off = 0usize;
    for ch in input.chars() {
        let idx = units.len();
        idx_to_utf16.push(u16_off);
        let len16 = ch.len_utf16();
        for _ in 0..len16 {
            utf16_to_idx.push(idx);
        }
        units.push(ch as u32);
        u16_off += len16;
    }
    idx_to_utf16.push(u16_off);
    utf16_to_idx.push(units.len());
    (units, idx_to_utf16, utf16_to_idx)
}

fn build_result(start: usize, end: usize, caps: &[Option<(usize, usize)>], idx_to_utf16: &[usize]) -> MatchResult {
    let map = |i: usize| if idx_to_utf16.is_empty() { i } else { idx_to_utf16[i] };
    MatchResult {
        start: map(start),
        end: map(end),
        captures: caps.iter().map(|c| c.map(|(a, b)| (map(a), map(b)))).collect(),
    }
}

// ---------------------------------------------------------------------------
// Parser

struct PatternParser<'a> {
    chars: &'a [char],
    pos: usize,
    flags: RegExpFlags,
    group_count: usize,
    named_groups: Vec<(Rc<str>, usize)>,
    named_map: HashMap<String, usize>,
    pending_named_refs: Vec<String>,
    /// Bounds group nesting so `((((...))))` is a SyntaxError, not a stack overflow.
    guard: crate::stack::StackGuard,
}

impl<'a> PatternParser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        if self.guard.exceeded() {
            return Err("regular expression too large: nesting too deep".into());
        }
        let mut branches = vec![self.parse_seq()?];
        while self.eat('|') {
            branches.push(self.parse_seq()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().expect("branch"))
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_seq(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let cap_start = self.group_count;
            let atom = self.parse_atom()?;
            let cap_end = self.group_count;
            let node = self.parse_quantifier(atom, cap_start, cap_end)?;
            items.push(node);
        }
        match items.len() {
            0 => Ok(Node::Empty),
            1 => Ok(items.pop().expect("item")),
            _ => Ok(Node::Seq(items)),
        }
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let Some(c) = self.next() else {
            return Ok(Node::Empty);
        };
        match c {
            '^' => Ok(Node::StartAnchor),
            '$' => Ok(Node::EndAnchor),
            '.' => Ok(Node::Any),
            '(' => self.parse_group(),
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            '*' | '+' | '?' => Err(format!("Nothing to repeat near '{c}'")),
            other => Ok(Node::Char(other as u32)),
        }
    }

    fn parse_group(&mut self) -> Result<Node, String> {
        if self.eat('?') {
            match self.peek() {
                Some(':') => {
                    self.pos += 1;
                    let body = self.parse_alt()?;
                    if !self.eat(')') {
                        return Err("Unterminated group in regular expression".into());
                    }
                    Ok(Node::NonCap(Box::new(body)))
                }
                Some('=') => {
                    self.pos += 1;
                    let body = self.parse_alt()?;
                    if !self.eat(')') {
                        return Err("Unterminated lookahead in regular expression".into());
                    }
                    Ok(Node::Lookahead { positive: true, body: Box::new(body) })
                }
                Some('!') => {
                    self.pos += 1;
                    let body = self.parse_alt()?;
                    if !self.eat(')') {
                        return Err("Unterminated lookahead in regular expression".into());
                    }
                    Ok(Node::Lookahead { positive: false, body: Box::new(body) })
                }
                Some('<') => {
                    self.pos += 1;
                    match self.peek() {
                        Some('=') => {
                            self.pos += 1;
                            let body = self.parse_alt()?;
                            if !self.eat(')') {
                                return Err("Unterminated lookbehind in regular expression".into());
                            }
                            Ok(Node::Lookbehind { positive: true, body: Box::new(body) })
                        }
                        Some('!') => {
                            self.pos += 1;
                            let body = self.parse_alt()?;
                            if !self.eat(')') {
                                return Err("Unterminated lookbehind in regular expression".into());
                            }
                            Ok(Node::Lookbehind { positive: false, body: Box::new(body) })
                        }
                        _ => {
                            // Named capturing group `(?<name>...)`
                            let mut name = String::new();
                            while let Some(ch) = self.next() {
                                if ch == '>' {
                                    break;
                                }
                                name.push(ch);
                            }
                            if name.is_empty() {
                                return Err("Invalid capture group name".into());
                            }
                            let idx = self.group_count;
                            self.group_count += 1;
                            self.named_map.insert(name.clone(), idx);
                            self.named_groups.push((Rc::from(name), idx));
                            let body = self.parse_alt()?;
                            if !self.eat(')') {
                                return Err("Unterminated named group in regular expression".into());
                            }
                            Ok(Node::Group { index: idx, body: Box::new(body) })
                        }
                    }
                }
                _ => {
                    // Modifier groups `(?i:...)` (ES2025): skip flags up to `:`
                    let save = self.pos;
                    while let Some(ch) = self.peek() {
                        if matches!(ch, 'i' | 'm' | 's' | '-') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    if self.eat(':') {
                        let body = self.parse_alt()?;
                        if !self.eat(')') {
                            return Err("Unterminated group in regular expression".into());
                        }
                        return Ok(Node::NonCap(Box::new(body)));
                    }
                    self.pos = save;
                    Err("Invalid group in regular expression".into())
                }
            }
        } else {
            let idx = self.group_count;
            self.group_count += 1;
            let body = self.parse_alt()?;
            if !self.eat(')') {
                return Err("Unterminated group in regular expression".into());
            }
            Ok(Node::Group { index: idx, body: Box::new(body) })
        }
    }

    fn make_class(&self, negated: bool, items: Vec<ClassAtom>) -> Node {
        let ascii_mask = compile_class_ascii_mask(&items, self.flags.ignore_case);
        Node::Class { negated, items, ascii_mask }
    }

    fn parse_class(&mut self) -> Result<Node, String> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ']' {
                self.pos += 1;
                return Ok(self.make_class(negated, items));
            }
            let first = self.parse_class_atom()?;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']')
                && let ClassAtom::Single(lo) = first {
                    let save = self.pos;
                    self.pos += 1; // consume '-'
                    let second = self.parse_class_atom()?;
                    if let ClassAtom::Single(hi) = second {
                        if lo > hi {
                            return Err("Range out of order in character class".into());
                        }
                        items.push(ClassAtom::Range(lo, hi));
                        continue;
                    }
                    // Not a simple range: restore and treat '-' as literal.
                    self.pos = save;
                }
            items.push(first);
        }
        Err("Unterminated character class in regular expression".into())
    }

    fn parse_class_atom(&mut self) -> Result<ClassAtom, String> {
        let c = self.next().ok_or_else(|| "Unterminated character class".to_string())?;
        if c != '\\' {
            return Ok(ClassAtom::Single(c as u32));
        }
        let esc = self.next().ok_or_else(|| "Trailing backslash in character class".to_string())?;
        match esc {
            'd' => Ok(ClassAtom::Digit(false)),
            'D' => Ok(ClassAtom::Digit(true)),
            'w' => Ok(ClassAtom::Word(false)),
            'W' => Ok(ClassAtom::Word(true)),
            's' => Ok(ClassAtom::Space(false)),
            'S' => Ok(ClassAtom::Space(true)),
            'b' => Ok(ClassAtom::Single(0x08)),
            'p' | 'P' if self.flags.unicode || self.flags.unicode_sets => {
                let name = self.parse_unicode_prop_name()?;
                Ok(ClassAtom::UnicodeProp { name, negated: esc == 'P' })
            }
            'p' | 'P' if self.flags.unicode || self.flags.unicode_sets => unreachable!(),
            _ => Ok(ClassAtom::Single(self.parse_char_escape(esc)?)),
        }
    }

    fn parse_escape(&mut self) -> Result<Node, String> {
        let esc = self.next().ok_or_else(|| "Trailing backslash in regular expression".to_string())?;
        match esc {
            'b' => Ok(Node::WordBoundary { negated: false }),
            'B' => Ok(Node::WordBoundary { negated: true }),
            'd' => Ok(self.make_class(false, vec![ClassAtom::Digit(false)])),
            'D' => Ok(self.make_class(false, vec![ClassAtom::Digit(true)])),
            'w' => Ok(self.make_class(false, vec![ClassAtom::Word(false)])),
            'W' => Ok(self.make_class(false, vec![ClassAtom::Word(true)])),
            's' => Ok(self.make_class(false, vec![ClassAtom::Space(false)])),
            'S' => Ok(self.make_class(false, vec![ClassAtom::Space(true)])),
            'p' | 'P' if self.flags.unicode || self.flags.unicode_sets => {
                let name = self.parse_unicode_prop_name()?;
                Ok(self.make_class(false, vec![ClassAtom::UnicodeProp { name, negated: esc == 'P' }]))
            }
            'k' if self.eat('<') => {
                let mut name = String::new();
                while let Some(ch) = self.next() {
                    if ch == '>' {
                        break;
                    }
                    name.push(ch);
                }
                if let Some(&idx) = self.named_map.get(&name) {
                    Ok(Node::Backref(idx))
                } else {
                    self.pending_named_refs.push(name.clone());
                    // Sentinel high bit encodes unresolved named ref index; resolved after full parse.
                    Ok(Node::Backref(usize::MAX - self.pending_named_refs.len() + 1))
                }
            }
            '1'..='9' => {
                let mut n = (esc as u32 - '0' as u32) as usize;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    self.pos += 1;
                    n = n.saturating_mul(10).saturating_add(d as usize);
                }
                Ok(Node::Backref(n - 1))
            }
            _ => Ok(Node::Char(self.parse_char_escape(esc)?)),
        }
    }

    fn parse_unicode_prop_name(&mut self) -> Result<String, String> {
        if !self.eat('{') {
            return Err("Invalid Unicode property escape".into());
        }
        let mut name = String::new();
        while let Some(ch) = self.next() {
            if ch == '}' {
                if !is_valid_unicode_prop(&name, self.flags.unicode_sets) {
                    return Err(format!("Invalid property name in regular expression: '{name}'"));
                }
                return Ok(name);
            }
            name.push(ch);
        }
        Err("Unterminated Unicode property escape".into())
    }

    fn parse_char_escape(&mut self, esc: char) -> Result<u32, String> {
        match esc {
            'n' => Ok('\n' as u32),
            'r' => Ok('\r' as u32),
            't' => Ok('\t' as u32),
            'v' => Ok(0x0B),
            'f' => Ok(0x0C),
            '0' => {
                // Legacy octal escape if followed by octal digit in non-unicode mode.
                if !self.flags.unicode && self.peek().is_some_and(|c| ('0'..='7').contains(&c)) {
                    let mut v = 0u32;
                    for _ in 0..2 {
                        if let Some(d) = self.peek().filter(|c| ('0'..='7').contains(c)) {
                            self.pos += 1;
                            v = v * 8 + (d as u32 - '0' as u32);
                        } else {
                            break;
                        }
                    }
                    Ok(v)
                } else {
                    Ok(0)
                }
            }
            'c' => {
                if let Some(ch) = self.peek().filter(|c| c.is_ascii_alphabetic()) {
                    self.pos += 1;
                    Ok((ch as u32) % 32)
                } else {
                    Ok('c' as u32)
                }
            }
            'x' => {
                if let Some(v) = self.read_hex(2) {
                    Ok(v)
                } else {
                    Ok('x' as u32)
                }
            }
            'u' => {
                if self.eat('{') {
                    let mut v = 0u32;
                    let mut digits = 0;
                    while let Some(ch) = self.next() {
                        if ch == '}' {
                            break;
                        }
                        let d = ch.to_digit(16).ok_or_else(|| "Invalid Unicode escape".to_string())?;
                        v = v.saturating_mul(16).saturating_add(d);
                        digits += 1;
                    }
                    if digits == 0 || v > 0x10_FFFF {
                        return Err("Invalid Unicode escape".into());
                    }
                    Ok(v)
                } else if let Some(v) = self.read_hex(4) {
                    Ok(v)
                } else {
                    Ok('u' as u32)
                }
            }
            other => Ok(other as u32),
        }
    }

    fn read_hex(&mut self, count: usize) -> Option<u32> {
        if self.pos + count > self.chars.len() {
            return None;
        }
        let mut v = 0u32;
        for i in 0..count {
            v = v * 16 + self.chars[self.pos + i].to_digit(16)?;
        }
        self.pos += count;
        Some(v)
    }

    fn parse_quantifier(&mut self, atom: Node, cap_start: usize, cap_end: usize) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.pos += 1;
                (0, None)
            }
            Some('+') => {
                self.pos += 1;
                (1, None)
            }
            Some('?') => {
                self.pos += 1;
                (0, Some(1))
            }
            Some('{') => {
                if let Some(bounds) = self.try_parse_brace_quantifier()? {
                    bounds
                } else {
                    return Ok(atom);
                }
            }
            _ => return Ok(atom),
        };
        let greedy = !self.eat('?');
        Ok(Node::Repeat { body: Box::new(atom), min, max, greedy, cap_start, cap_end })
    }

    fn try_parse_brace_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, String> {
        let save = self.pos;
        self.pos += 1; // '{'
        let Some(min) = self.read_usize() else {
            self.pos = save;
            return Ok(None);
        };
        if self.eat('}') {
            return Ok(Some((min, Some(min))));
        }
        if !self.eat(',') {
            self.pos = save;
            return Ok(None);
        }
        if self.eat('}') {
            return Ok(Some((min, None)));
        }
        let Some(max) = self.read_usize() else {
            self.pos = save;
            return Ok(None);
        };
        if !self.eat('}') {
            self.pos = save;
            return Ok(None);
        }
        if max < min {
            return Err("Numbers out of order in {} quantifier".into());
        }
        Ok(Some((min, Some(max))))
    }

    fn read_usize(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut n = 0usize;
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            self.pos += 1;
            n = n.saturating_mul(10).saturating_add(d as usize);
        }
        (self.pos > start).then_some(n)
    }
}

fn resolve_named_refs(node: &mut Node, pending: &[String], map: &HashMap<String, usize>) -> Result<(), String> {
    match node {
        Node::Backref(idx) if *idx >= usize::MAX - pending.len() => {
            let p_idx = usize::MAX - *idx;
            if let Some(name) = pending.get(p_idx) {
                if let Some(&target) = map.get(name) {
                    *idx = target;
                } else {
                    return Err(format!("Invalid named capture referenced: '{name}'"));
                }
            }
        }
        Node::Seq(list) | Node::Alt(list) => {
            for n in list {
                resolve_named_refs(n, pending, map)?;
            }
        }
        Node::Group { body, .. }
        | Node::NonCap(body)
        | Node::Repeat { body, .. }
        | Node::Lookahead { body, .. }
        | Node::Lookbehind { body, .. } => resolve_named_refs(body, pending, map)?,
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Backtracking matcher

struct Matcher<'a> {
    units: &'a [u32],
    flags: RegExpFlags,
    steps: usize,
    /// The backtracking matcher recurses per matched unit; once it has used its
    /// stack budget the match is abandoned like a backtrack-limit overrun.
    guard: crate::stack::StackGuard,
}

type Cont<'b, 'a> = &'b dyn Fn(&mut Matcher<'a>, usize, &mut [Option<(usize, usize)>]) -> Option<usize>;

impl<'a> Matcher<'a> {
    fn tick(&mut self) -> bool {
        self.steps += 1;
        if self.steps & 31 == 0 && self.guard.exceeded() {
            self.steps = MAX_BACKTRACK_STEPS + 1;
        }
        self.steps <= MAX_BACKTRACK_STEPS
    }

    /// Matches `node` starting at `pos` (moving right when `!backward`, or left when `backward`).
    fn match_node(
        &mut self,
        node: &Node,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        backward: bool,
    ) -> Option<usize> {
        self.match_cont(node, pos, caps, backward, &|_, p, _| Some(p))
    }

    fn match_cont(
        &mut self,
        node: &Node,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        backward: bool,
        cont: Cont<'_, 'a>,
    ) -> Option<usize> {
        if !self.tick() {
            return None;
        }
        match node {
            Node::Empty => cont(self, pos, caps),
            Node::Seq(items) => self.match_seq(items, 0, pos, caps, backward, cont),
            Node::Alt(branches) => {
                if caps.len() <= 1 {
                    for b in branches {
                        if let Some(end) = self.match_cont(b, pos, caps, backward, cont) {
                            return Some(end);
                        }
                    }
                    return None;
                }
                let saved = caps.to_vec();
                for b in branches {
                    caps.copy_from_slice(&saved);
                    if let Some(end) = self.match_cont(b, pos, caps, backward, cont) {
                        return Some(end);
                    }
                }
                caps.copy_from_slice(&saved);
                None
            }
            Node::Char(expected) => {
                let (next_pos, ch) = self.step_char(pos, backward)?;
                if self.chars_equal(ch, *expected) {
                    cont(self, next_pos, caps)
                } else {
                    None
                }
            }
            Node::Any => {
                let (next_pos, ch) = self.step_char(pos, backward)?;
                if self.flags.dot_all || !is_line_terminator(ch) {
                    cont(self, next_pos, caps)
                } else {
                    None
                }
            }
            Node::Class { negated, items, ascii_mask } => {
                let (next_pos, ch) = self.step_char(pos, backward)?;
                let hit = if ch < 128 {
                    ((*ascii_mask >> ch) & 1) != 0
                } else {
                    items.iter().any(|it| self.class_atom_matches(it, ch))
                };
                if hit != *negated {
                    cont(self, next_pos, caps)
                } else {
                    None
                }
            }
            Node::StartAnchor => {
                let ok = pos == 0 || (self.flags.multiline && pos > 0 && is_line_terminator(self.units[pos - 1]));
                if ok { cont(self, pos, caps) } else { None }
            }
            Node::EndAnchor => {
                let ok = pos == self.units.len()
                    || (self.flags.multiline && pos < self.units.len() && is_line_terminator(self.units[pos]));
                if ok { cont(self, pos, caps) } else { None }
            }
            Node::WordBoundary { negated } => {
                let left = pos > 0 && is_word_char(self.units[pos - 1]);
                let right = pos < self.units.len() && is_word_char(self.units[pos]);
                let is_boundary = left != right;
                if is_boundary != *negated { cont(self, pos, caps) } else { None }
            }
            Node::NonCap(body) => self.match_cont(body, pos, caps, backward, cont),
            Node::Group { index, body } => {
                let idx = *index;
                let prev = caps[idx];
                let res = self.match_cont(body, pos, caps, backward, &|m, end_pos, caps| {
                    let (a, b) = if backward { (end_pos, pos) } else { (pos, end_pos) };
                    let before = caps[idx];
                    caps[idx] = Some((a, b));
                    if let Some(final_pos) = cont(m, end_pos, caps) {
                        return Some(final_pos);
                    }
                    caps[idx] = before;
                    None
                });
                if res.is_none() {
                    caps[idx] = prev;
                }
                res
            }
            Node::Repeat { body, min, max, greedy, cap_start, cap_end } => {
                if *cap_start == *cap_end && is_single_unit(body) {
                    self.match_repeat_single(body, *min, *max, *greedy, pos, caps, backward, cont)
                } else {
                    self.match_repeat(body, *min, *max, *greedy, *cap_start, *cap_end, 0, pos, caps, backward, cont)
                }
            }
            Node::Backref(idx) => {
                if *idx >= caps.len() {
                    // Out-of-range numeric escape (e.g. `\8` with no 8th group): succeeds as empty
                    // if no group exists, or matches literal; spec treats missing capture as empty.
                    return cont(self, pos, caps);
                }
                let Some((a, b)) = caps[*idx] else {
                    return cont(self, pos, caps);
                };
                let slice = &self.units[a..b];
                if backward {
                    if pos < slice.len() {
                        return None;
                    }
                    let start = pos - slice.len();
                    for (i, &expected) in slice.iter().enumerate() {
                        if !self.chars_equal(self.units[start + i], expected) {
                            return None;
                        }
                    }
                    cont(self, start, caps)
                } else {
                    if pos + slice.len() > self.units.len() {
                        return None;
                    }
                    for (i, &expected) in slice.iter().enumerate() {
                        if !self.chars_equal(self.units[pos + i], expected) {
                            return None;
                        }
                    }
                    cont(self, pos + slice.len(), caps)
                }
            }
            Node::Lookahead { positive, body } => {
                let saved = (caps.len() > 1).then(|| caps.to_vec());
                let matched = self.match_node(body, pos, caps, false).is_some();
                if matched == *positive {
                    if !*positive
                        && let Some(ref sv) = saved
                    {
                        caps.copy_from_slice(sv);
                    }
                    if let Some(end) = cont(self, pos, caps) {
                        return Some(end);
                    }
                }
                if let Some(ref sv) = saved {
                    caps.copy_from_slice(sv);
                }
                None
            }
            Node::Lookbehind { positive, body } => {
                let saved = (caps.len() > 1).then(|| caps.to_vec());
                let matched = self.match_node(body, pos, caps, true).is_some();
                if matched == *positive {
                    if !*positive
                        && let Some(ref sv) = saved
                    {
                        caps.copy_from_slice(sv);
                    }
                    if let Some(end) = cont(self, pos, caps) {
                        return Some(end);
                    }
                }
                if let Some(ref sv) = saved {
                    caps.copy_from_slice(sv);
                }
                None
            }
        }
    }

    fn match_seq(
        &mut self,
        items: &[Node],
        idx: usize,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        backward: bool,
        cont: Cont<'_, 'a>,
    ) -> Option<usize> {
        if idx >= items.len() {
            return cont(self, pos, caps);
        }
        let item = if backward { &items[items.len() - 1 - idx] } else { &items[idx] };
        self.match_cont(item, pos, caps, backward, &|m, next_pos, caps| {
            m.match_seq(items, idx + 1, next_pos, caps, backward, cont)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn match_repeat_single(
        &mut self,
        body: &Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        backward: bool,
        cont: Cont<'_, 'a>,
    ) -> Option<usize> {
        let mut cur = pos;
        for _ in 0..min {
            let (next, ch) = self.step_char(cur, backward)?;
            if !self.matches_single_unit(body, ch) {
                return None;
            }
            cur = next;
        }
        let max_extra = max.map_or(usize::MAX, |m| m.saturating_sub(min));
        let mut extra = 0usize;
        let mut probe = cur;
        while extra < max_extra {
            let Some((next, ch)) = self.step_char(probe, backward) else {
                break;
            };
            if !self.matches_single_unit(body, ch) {
                break;
            }
            probe = next;
            extra += 1;
        }
        if greedy {
            for k in (0..=extra).rev() {
                if !self.tick() {
                    return None;
                }
                let next_pos = if backward { cur - k } else { cur + k };
                if let Some(end) = cont(self, next_pos, caps) {
                    return Some(end);
                }
            }
        } else {
            for k in 0..=extra {
                if !self.tick() {
                    return None;
                }
                let next_pos = if backward { cur - k } else { cur + k };
                if let Some(end) = cont(self, next_pos, caps) {
                    return Some(end);
                }
            }
        }
        None
    }

    #[inline]
    fn matches_single_unit(&self, node: &Node, ch: u32) -> bool {
        match node {
            Node::Char(expected) => self.chars_equal(ch, *expected),
            Node::Any => self.flags.dot_all || !is_line_terminator(ch),
            Node::Class { negated, items, ascii_mask } => {
                let hit = if ch < 128 {
                    ((*ascii_mask >> ch) & 1) != 0
                } else {
                    items.iter().any(|it| self.class_atom_matches(it, ch))
                };
                hit != *negated
            }
            _ => unreachable!(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn match_repeat(
        &mut self,
        body: &Node,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        cap_start: usize,
        cap_end: usize,
        count: usize,
        pos: usize,
        caps: &mut [Option<(usize, usize)>],
        backward: bool,
        cont: Cont<'_, 'a>,
    ) -> Option<usize> {
        if !self.tick() {
            return None;
        }
        if count < min {
            let saved = (cap_start < cap_end).then(|| caps[cap_start..cap_end].to_vec());
            for slot in &mut caps[cap_start..cap_end] {
                *slot = None;
            }
            let res = self.match_cont(body, pos, caps, backward, &|m, next_pos, caps| {
                m.match_repeat(body, min, max, greedy, cap_start, cap_end, count + 1, next_pos, caps, backward, cont)
            });
            if res.is_none()
                && let Some(ref sv) = saved
            {
                caps[cap_start..cap_end].copy_from_slice(sv);
            }
            return res;
        }

        let can_more = max.is_none_or(|m| count < m);
        if !can_more {
            return cont(self, pos, caps);
        }

        if greedy {
            let saved = (cap_start < cap_end).then(|| caps[cap_start..cap_end].to_vec());
            for slot in &mut caps[cap_start..cap_end] {
                *slot = None;
            }
            let more = self.match_cont(body, pos, caps, backward, &|m, next_pos, caps| {
                // ECMAScript §22.2.2.5.1: prevent infinite loop on zero-width repetition once min is met.
                if next_pos == pos {
                    return None;
                }
                m.match_repeat(body, min, max, greedy, cap_start, cap_end, count + 1, next_pos, caps, backward, cont)
            });
            if more.is_some() {
                return more;
            }
            if let Some(ref sv) = saved {
                caps[cap_start..cap_end].copy_from_slice(sv);
            }
            cont(self, pos, caps)
        } else {
            let saved_all = (caps.len() > 1).then(|| caps.to_vec());
            if let Some(done) = cont(self, pos, caps) {
                return Some(done);
            }
            if let Some(ref sv) = saved_all {
                caps.copy_from_slice(sv);
            }
            for slot in &mut caps[cap_start..cap_end] {
                *slot = None;
            }
            let res = self.match_cont(body, pos, caps, backward, &|m, next_pos, caps| {
                if next_pos == pos {
                    return None;
                }
                m.match_repeat(body, min, max, greedy, cap_start, cap_end, count + 1, next_pos, caps, backward, cont)
            });
            if res.is_none()
                && let Some(ref sv) = saved_all
            {
                caps.copy_from_slice(sv);
            }
            res
        }
    }

    fn step_char(&self, pos: usize, backward: bool) -> Option<(usize, u32)> {
        if backward {
            if pos == 0 {
                return None;
            }
            Some((pos - 1, self.units[pos - 1]))
        } else {
            if pos >= self.units.len() {
                return None;
            }
            Some((pos + 1, self.units[pos]))
        }
    }

    fn chars_equal(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        if !self.flags.ignore_case {
            return false;
        }
        fold_case(a) == fold_case(b)
    }

    fn class_atom_matches(&self, atom: &ClassAtom, ch: u32) -> bool {
        class_atom_matches_raw(atom, ch, self.flags.ignore_case)
    }
}

fn class_atom_matches_raw(atom: &ClassAtom, ch: u32, ignore_case: bool) -> bool {
    match atom {
        ClassAtom::Single(c) => {
            ch == *c || (ignore_case && fold_case(ch) == fold_case(*c))
        }
        ClassAtom::Range(lo, hi) => {
            if ch >= *lo && ch <= *hi {
                return true;
            }
            if ignore_case {
                let fc = fold_case(ch);
                if fc >= fold_case(*lo) && fc <= fold_case(*hi) {
                    return true;
                }
                if let Some(c) = char::from_u32(ch) {
                    for alt in c.to_lowercase().chain(c.to_uppercase()) {
                        let u = alt as u32;
                        if u >= *lo && u <= *hi {
                            return true;
                        }
                    }
                }
            }
            false
        }
        ClassAtom::Digit(neg) => is_digit(ch) != *neg,
        ClassAtom::Word(neg) => is_word_char(ch) != *neg,
        ClassAtom::Space(neg) => is_space(ch) != *neg,
        ClassAtom::UnicodeProp { name, negated } => match_unicode_prop(name, ch) != *negated,
    }
}

fn compile_class_ascii_mask(items: &[ClassAtom], ignore_case: bool) -> u128 {
    let mut mask = 0u128;
    for ch in 0u32..128 {
        if items.iter().any(|it| class_atom_matches_raw(it, ch, ignore_case)) {
            mask |= 1u128 << ch;
        }
    }
    mask
}

enum FirstAscii {
    Mask(u128),
    Empty,
    Any,
}

fn compute_first_ascii_mask(root: &Node, ignore_case: bool) -> Option<u128> {
    fn walk(node: &Node, ignore_case: bool) -> FirstAscii {
        match node {
            Node::Char(c) => {
                if *c >= 128 {
                    return FirstAscii::Any;
                }
                let mut m = 1u128 << *c;
                if ignore_case {
                    let b = *c as u8;
                    if b.is_ascii_alphabetic() {
                        m |= 1u128 << b.to_ascii_lowercase();
                        m |= 1u128 << b.to_ascii_uppercase();
                    }
                }
                FirstAscii::Mask(m)
            }
            Node::Class { negated, ascii_mask, .. } => {
                FirstAscii::Mask(if *negated { !*ascii_mask } else { *ascii_mask })
            }
            Node::Any | Node::Backref(_) => FirstAscii::Any,
            Node::Empty | Node::StartAnchor | Node::EndAnchor | Node::WordBoundary { .. } | Node::Lookahead { .. } | Node::Lookbehind { .. } => {
                FirstAscii::Empty
            }
            Node::Group { body, .. } | Node::NonCap(body) => walk(body, ignore_case),
            Node::Repeat { body, min, max, .. } => {
                if *max == Some(0) {
                    return FirstAscii::Empty;
                }
                if *min == 0 {
                    FirstAscii::Empty
                } else {
                    walk(body, ignore_case)
                }
            }
            Node::Seq(items) => {
                let mut acc = 0u128;
                let mut saw_optional = false;
                for it in items {
                    if let Node::Repeat { body, min: 0, max, .. } = it {
                        if *max == Some(0) {
                            continue;
                        }
                        match walk(body, ignore_case) {
                            FirstAscii::Mask(m) => {
                                acc |= m;
                                saw_optional = true;
                            }
                            FirstAscii::Empty => {}
                            FirstAscii::Any => return FirstAscii::Any,
                        }
                        continue;
                    }
                    match walk(it, ignore_case) {
                        FirstAscii::Mask(m) => return FirstAscii::Mask(acc | m),
                        FirstAscii::Empty => {
                            if matches!(it, Node::EndAnchor) {
                                return FirstAscii::Any;
                            }
                        }
                        FirstAscii::Any => return FirstAscii::Any,
                    }
                }
                if saw_optional { FirstAscii::Any } else { FirstAscii::Empty }
            }
            Node::Alt(branches) => {
                let mut acc = 0u128;
                for b in branches {
                    match walk(b, ignore_case) {
                        FirstAscii::Mask(m) => acc |= m,
                        FirstAscii::Empty | FirstAscii::Any => return FirstAscii::Any,
                    }
                }
                if acc == 0 { FirstAscii::Any } else { FirstAscii::Mask(acc) }
            }
        }
    }
    match walk(root, ignore_case) {
        FirstAscii::Mask(m) => Some(m),
        FirstAscii::Empty | FirstAscii::Any => None,
    }
}

fn find_literal(haystack: &[u32], needle: &[u32], ignore_case: bool) -> Option<usize> {
    let n = needle.len();
    if n == 0 {
        return Some(0);
    }
    if haystack.len() < n {
        return None;
    }
    let first = needle[0];
    if !ignore_case {
        if n == 1 {
            return haystack.iter().position(|&c| c == first);
        }
        return haystack.windows(n).position(|w| w == needle);
    }
    for i in 0..=haystack.len() - n {
        if fold_case(haystack[i]) != first {
            continue;
        }
        if (1..n).all(|j| fold_case(haystack[i + j]) == needle[j]) {
            return Some(i);
        }
    }
    None
}

fn is_single_unit(node: &Node) -> bool {
    matches!(node, Node::Char(_) | Node::Any | Node::Class { .. })
}

fn has_nested_quantifier(node: &Node) -> bool {
    fn walk(n: &Node, in_quant: bool) -> bool {
        match n {
            Node::Repeat { body, max, .. } => {
                let multi = max.is_none_or(|m| m > 1);
                if in_quant && multi {
                    return true;
                }
                walk(body, in_quant || multi)
            }
            Node::Seq(list) | Node::Alt(list) => list.iter().any(|x| walk(x, in_quant)),
            Node::Group { body, .. }
            | Node::NonCap(body)
            | Node::Lookahead { body, .. }
            | Node::Lookbehind { body, .. } => walk(body, in_quant),
            _ => false,
        }
    }
    walk(node, false)
}

fn node_len_bounds(node: &Node) -> (usize, Option<usize>) {
    match node {
        Node::Empty | Node::StartAnchor | Node::EndAnchor | Node::WordBoundary { .. } | Node::Lookahead { .. } | Node::Lookbehind { .. } => {
            (0, Some(0))
        }
        Node::Char(_) | Node::Any | Node::Class { .. } => (1, Some(1)),
        Node::Group { body, .. } | Node::NonCap(body) => node_len_bounds(body),
        Node::Seq(items) => {
            let mut min = 0usize;
            let mut max = Some(0usize);
            for it in items {
                let (im, ix) = node_len_bounds(it);
                min = min.saturating_add(im);
                max = max.and_then(|a| ix.and_then(|b| a.checked_add(b)));
            }
            (min, max)
        }
        Node::Alt(branches) => {
            let mut min = usize::MAX;
            let mut max = Some(0usize);
            for b in branches {
                let (bm, bx) = node_len_bounds(b);
                min = min.min(bm);
                max = max.and_then(|a| bx.map(|b| a.max(b)));
            }
            (if min == usize::MAX { 0 } else { min }, max)
        }
        Node::Repeat { body, min, max, .. } => {
            let (bm, bx) = node_len_bounds(body);
            let r_min = min.saturating_mul(bm);
            let r_max = max.and_then(|m| bx.and_then(|x| m.checked_mul(x)));
            (r_min, r_max)
        }
        Node::Backref(_) => (0, None),
    }
}

fn extract_prefilter(root: &Node, ignore_case: bool) -> Option<LiteralPrefilter> {
    fn better(cand: &LiteralPrefilter, cur: &Option<LiteralPrefilter>) -> bool {
        let Some(prev) = cur else { return true };
        if cand.lit.len() != prev.lit.len() {
            return cand.lit.len() > prev.lit.len();
        }
        match (cand.max_prefix, prev.max_prefix) {
            (Some(a), Some(b)) => a < b,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn scan(
        node: &Node,
        cur_min: &mut usize,
        cur_max: &mut Option<usize>,
        run: &mut Vec<u32>,
        run_min: &mut usize,
        run_max: &mut Option<usize>,
        best: &mut Option<LiteralPrefilter>,
        ignore_case: bool,
    ) {
        let flush = |run: &mut Vec<u32>, run_min: usize, run_max: Option<usize>, best: &mut Option<LiteralPrefilter>| {
            if !run.is_empty() {
                let lit: Vec<u32> = if ignore_case { run.iter().map(|&c| fold_case(c)).collect() } else { run.clone() };
                let cand = LiteralPrefilter { lit, min_prefix: run_min, max_prefix: run_max };
                if better(&cand, best) {
                    *best = Some(cand);
                }
                run.clear();
            }
        };
        match node {
            Node::Char(c) => {
                if run.is_empty() {
                    *run_min = *cur_min;
                    *run_max = *cur_max;
                }
                run.push(*c);
                *cur_min = cur_min.saturating_add(1);
                *cur_max = cur_max.and_then(|x| x.checked_add(1));
            }
            Node::Seq(items) => {
                for it in items {
                    scan(it, cur_min, cur_max, run, run_min, run_max, best, ignore_case);
                }
            }
            Node::Group { body, .. } | Node::NonCap(body) => {
                scan(body, cur_min, cur_max, run, run_min, run_max, best, ignore_case);
            }
            other => {
                flush(run, *run_min, *run_max, best);
                let (m, x) = node_len_bounds(other);
                *cur_min = cur_min.saturating_add(m);
                *cur_max = cur_max.and_then(|a| x.and_then(|b| a.checked_add(b)));
            }
        }
    }

    let mut cur_min = 0usize;
    let mut cur_max = Some(0usize);
    let mut run = Vec::new();
    let mut run_min = 0usize;
    let mut run_max = Some(0usize);
    let mut best = None;
    scan(root, &mut cur_min, &mut cur_max, &mut run, &mut run_min, &mut run_max, &mut best, ignore_case);
    if !run.is_empty() {
        let lit: Vec<u32> = if ignore_case { run.iter().map(|&c| fold_case(c)).collect() } else { run };
        let cand = LiteralPrefilter { lit, min_prefix: run_min, max_prefix: run_max };
        if better(&cand, &best) {
            best = Some(cand);
        }
    }
    best
}

fn fold_case(c: u32) -> u32 {
    if c < 128 {
        return (c as u8).to_ascii_lowercase() as u32;
    }
    char::from_u32(c)
        .and_then(|ch| ch.to_lowercase().next())
        .map(|ch| ch as u32)
        .unwrap_or(c)
}

fn is_line_terminator(c: u32) -> bool {
    matches!(c, 0x0A | 0x0D | 0x2028 | 0x2029)
}

fn is_digit(c: u32) -> bool {
    (0x30..=0x39).contains(&c)
}

fn is_word_char(c: u32) -> bool {
    matches!(c, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F)
}

fn is_space(c: u32) -> bool {
    matches!(
        c,
        0x09..=0x0D
            | 0x20
            | 0xA0
            | 0x1680
            | 0x2000..=0x200A
            | 0x2028
            | 0x2029
            | 0x202F
            | 0x205F
            | 0x3000
            | 0xFEFF
    )
}

fn is_valid_unicode_prop(name: &str, unicode_sets: bool) -> bool {
    if name.is_empty() || name.bytes().any(|b| !b.is_ascii_alphanumeric() && b != b'_' && b != b'=') {
        return false;
    }
    if unicode_sets && matches!(
        name,
        "Basic_Emoji" | "Emoji_Keycap_Sequence" | "RGI_Emoji_Modifier_Sequence" | "RGI_Emoji_Flag_Sequence" | "RGI_Emoji_Tag_Sequence" | "RGI_Emoji_ZWJ_Sequence" | "RGI_Emoji"
    ) {
        return true;
    }
    if let Some((prop, val)) = name.split_once('=') {
        if val.is_empty() || val.contains('=') {
            return false;
        }
        return match prop {
            "General_Category" | "gc" => matches!(
                val,
                "C" | "Other" | "Cc" | "Control" | "Cf" | "Format" | "Cn" | "Unassigned" | "Co" | "Private_Use" | "Cs" | "Surrogate"
                    | "L" | "Letter" | "LC" | "Cased_Letter" | "Ll" | "Lowercase_Letter" | "Lm" | "Modifier_Letter"
                    | "Lo" | "Other_Letter" | "Lt" | "Titlecase_Letter" | "Lu" | "Uppercase_Letter"
                    | "M" | "Mark" | "Mc" | "Spacing_Mark" | "Me" | "Enclosing_Mark" | "Mn" | "Nonspacing_Mark"
                    | "N" | "Number" | "Nd" | "Decimal_Number" | "Nl" | "Letter_Number" | "No" | "Other_Number"
                    | "P" | "Punctuation" | "Pc" | "Connector_Punctuation" | "Pd" | "Dash_Punctuation"
                    | "Pe" | "Close_Punctuation" | "Pf" | "Final_Punctuation" | "Pi" | "Initial_Punctuation"
                    | "Po" | "Other_Punctuation" | "Ps" | "Open_Punctuation"
                    | "S" | "Symbol" | "Sc" | "Currency_Symbol" | "Sk" | "Modifier_Symbol" | "Sm" | "Math_Symbol" | "So" | "Other_Symbol"
                    | "Z" | "Separator" | "Zl" | "Line_Separator" | "Zp" | "Paragraph_Separator" | "Zs" | "Space_Separator"
            ),
            "Script" | "sc" | "Script_Extensions" | "scx" => is_valid_unicode_script(val),
            _ => false,
        };
    }
    matches!(
        name,
        "ASCII" | "ASCII_Hex_Digit" | "AHex" | "Alphabetic" | "Alpha" | "Any" | "Assigned"
            | "Bidi_Control" | "Bidi_C" | "Bidi_Mirrored" | "Bidi_M" | "Case_Ignorable" | "CI"
            | "Cased" | "Changes_When_Casefolded" | "CWCF" | "Changes_When_Casemapped" | "CWCM"
            | "Changes_When_Lowercased" | "CWL" | "Changes_When_NFKC_Casefolded" | "CWKCF"
            | "Changes_When_Titlecased" | "CWT" | "Changes_When_Uppercased" | "CWU"
            | "Dash" | "Default_Ignorable_Code_Point" | "DI" | "Deprecated" | "Dep"
            | "Diacritic" | "Dia" | "Emoji" | "Emoji_Component" | "EComp"
            | "Emoji_Modifier" | "EMod" | "Emoji_Modifier_Base" | "EBase" | "Emoji_Presentation" | "EPres"
            | "Extended_Pictographic" | "ExtPict" | "Extender" | "Ext"
            | "Grapheme_Base" | "Gr_Base" | "Grapheme_Extend" | "Gr_Ext"
            | "Hex_Digit" | "Hex" | "IDS_Binary_Operator" | "IDSB" | "IDS_Trinary_Operator" | "IDST"
            | "ID_Continue" | "IDC" | "ID_Start" | "IDS" | "Ideographic" | "Ideo"
            | "Join_Control" | "Join_C" | "Logical_Order_Exception" | "LOE"
            | "Lowercase" | "Lower" | "Math" | "Noncharacter_Code_Point" | "NChar"
            | "Pattern_Syntax" | "Pat_Syn" | "Pattern_White_Space" | "Pat_WS"
            | "Quotation_Mark" | "QMark" | "Radical" | "Regional_Indicator" | "RI"
            | "Sentence_Terminal" | "STerm" | "Soft_Dotted" | "SD"
            | "Terminal_Punctuation" | "Term" | "Unified_Ideograph" | "UIdeo"
            | "Uppercase" | "Upper" | "Variation_Selector" | "VS"
            | "White_Space" | "space" | "WSpace" | "XID_Continue" | "XIDC" | "XID_Start" | "XIDS"
            | "C" | "Other" | "Cc" | "Control" | "Cf" | "Format" | "Cn" | "Unassigned" | "Co" | "Private_Use" | "Cs" | "Surrogate"
            | "L" | "Letter" | "LC" | "Cased_Letter" | "Ll" | "Lowercase_Letter" | "Lm" | "Modifier_Letter"
            | "Lo" | "Other_Letter" | "Lt" | "Titlecase_Letter" | "Lu" | "Uppercase_Letter"
            | "M" | "Mark" | "Mc" | "Spacing_Mark" | "Me" | "Enclosing_Mark" | "Mn" | "Nonspacing_Mark"
            | "N" | "Number" | "Nd" | "Decimal_Number" | "Nl" | "Letter_Number" | "No" | "Other_Number"
            | "P" | "Punctuation" | "Pc" | "Connector_Punctuation" | "Pd" | "Dash_Punctuation"
            | "Pe" | "Close_Punctuation" | "Pf" | "Final_Punctuation" | "Pi" | "Initial_Punctuation"
            | "Po" | "Other_Punctuation" | "Ps" | "Open_Punctuation"
            | "S" | "Symbol" | "Sc" | "Currency_Symbol" | "Sk" | "Modifier_Symbol" | "Sm" | "Math_Symbol" | "So" | "Other_Symbol"
            | "Z" | "Separator" | "Zl" | "Line_Separator" | "Zp" | "Paragraph_Separator" | "Zs" | "Space_Separator"
    )
}

fn is_valid_unicode_script(s: &str) -> bool {
    matches!(
        s,
        "Adlam" | "Adlm" | "Ahom" | "Anatolian_Hieroglyphs" | "Hluw" | "Arabic" | "Arab" | "Armenian" | "Armn"
            | "Avestan" | "Avst" | "Balinese" | "Bali" | "Bamum" | "Bamu" | "Bassa_Vah" | "Bass" | "Batak" | "Batk"
            | "Bengali" | "Beng" | "Bhaiksuki" | "Bhks" | "Bopomofo" | "Bopo" | "Brahmi" | "Brah" | "Braille" | "Brai"
            | "Buginese" | "Bugi" | "Buhid" | "Buhd" | "Canadian_Aboriginal" | "Cans" | "Carian" | "Cari"
            | "Caucasian_Albanian" | "Aghb" | "Chakma" | "Cakm" | "Cham" | "Cherokee" | "Cher" | "Chorasmian" | "Chrs"
            | "Common" | "Zyyy" | "Coptic" | "Copt" | "Qaac" | "Cuneiform" | "Xsux" | "Cypriot" | "Cprt"
            | "Cypro_Minoan" | "Cpmn" | "Cyrillic" | "Cyrl" | "Deseret" | "Dsrt" | "Devanagari" | "Deva"
            | "Dives_Akuru" | "Diak" | "Dogra" | "Dogr" | "Duployan" | "Dupl" | "Egyptian_Hieroglyphs" | "Egyp"
            | "Elbasan" | "Elba" | "Elymaic" | "Elym" | "Ethiopic" | "Ethi" | "Georgian" | "Geor" | "Glagolitic" | "Glag"
            | "Gothic" | "Goth" | "Grantha" | "Gran" | "Greek" | "Grek" | "Gujarati" | "Gujr" | "Gunjala_Gondi" | "Gong"
            | "Gurmukhi" | "Guru" | "Han" | "Hani" | "Hangul" | "Hang" | "Hanifi_Rohingya" | "Rohg"
            | "Hanunoo" | "Hano" | "Hatran" | "Hatr" | "Hebrew" | "Hebr" | "Hiragana" | "Hira"
            | "Imperial_Aramaic" | "Armi" | "Inherited" | "Zinh" | "Qaai" | "Inscriptional_Pahlavi" | "Phli"
            | "Inscriptional_Parthian" | "Prti" | "Javanese" | "Java" | "Kaithi" | "Kthi" | "Kannada" | "Knda"
            | "Katakana" | "Kana" | "Kawi" | "Kayah_Li" | "Kali" | "Kharoshthi" | "Khar" | "Khitan_Small_Script" | "Kits"
            | "Khmer" | "Khmr" | "Khojki" | "Khoj" | "Khudawadi" | "Sind" | "Lao" | "Laoo" | "Latin" | "Latn"
            | "Lepcha" | "Lepc" | "Limbu" | "Limb" | "Linear_A" | "Lina" | "Linear_B" | "Linb" | "Lisu"
            | "Lycian" | "Lyci" | "Lydian" | "Lydi" | "Mahajani" | "Mahj" | "Makasar" | "Maka" | "Malayalam" | "Mlym"
            | "Mandaic" | "Mand" | "Manichaean" | "Mani" | "Marchen" | "Marc" | "Masaram_Gondi" | "Gonm"
            | "Medefaidrin" | "Medf" | "Meetei_Mayek" | "Mtei" | "Mende_Kikakui" | "Mend" | "Meroitic_Cursive" | "Merc"
            | "Meroitic_Hieroglyphs" | "Mero" | "Miao" | "Plrd" | "Modi" | "Mongolian" | "Mong" | "Mro" | "Mroo"
            | "Multani" | "Mult" | "Myanmar" | "Mymr" | "Nabataean" | "Nbat" | "Nag_Mundari" | "Nagm"
            | "Nandinagari" | "Nand" | "New_Tai_Lue" | "Talu" | "Newa" | "Nko" | "Nkoo" | "Nushu" | "Nshu"
            | "Nyiakeng_Puachue_Hmong" | "Hmnp" | "Ogham" | "Ogam" | "Ol_Chiki" | "Olck" | "Old_Hungarian" | "Hung"
            | "Old_Italic" | "Ital" | "Old_North_Arabian" | "Narb" | "Old_Permic" | "Perm" | "Old_Persian" | "Xpeo"
            | "Old_Sogdian" | "Sogo" | "Old_South_Arabian" | "Sarb" | "Old_Turkic" | "Orkh" | "Old_Uyghur" | "Ougr"
            | "Oriya" | "Orya" | "Osage" | "Osge" | "Osmanya" | "Osma" | "Pahawh_Hmong" | "Hmng"
            | "Palmyrene" | "Palm" | "Pau_Cin_Hau" | "Pauc" | "Phags_Pa" | "Phag" | "Phoenician" | "Phnx"
            | "Psalter_Pahlavi" | "Phlp" | "Rejang" | "Rjng" | "Runic" | "Runr" | "Samaritan" | "Samr"
            | "Saurashtra" | "Saur" | "Sharada" | "Shrd" | "Shavian" | "Shaw" | "Siddham" | "Sidd"
            | "SignWriting" | "Sgnw" | "Sinhala" | "Sinh" | "Sogdian" | "Sogd" | "Sora_Sompeng" | "Sora"
            | "Soyombo" | "Soyo" | "Sundanese" | "Sund" | "Syloti_Nagri" | "Sylo" | "Syriac" | "Syrc"
            | "Tagalog" | "Tglg" | "Tagbanwa" | "Tagb" | "Tai_Le" | "Tale" | "Tai_Tham" | "Lana" | "Tai_Viet" | "Tavt"
            | "Takri" | "Takr" | "Tamil" | "Taml" | "Tangsa" | "Tnsa" | "Tangut" | "Tang" | "Telugu" | "Telu"
            | "Thaana" | "Thaa" | "Thai" | "Tibetan" | "Tibt" | "Tifinagh" | "Tfng" | "Tirhuta" | "Tirh"
            | "Toto" | "Ugaritic" | "Ugar" | "Vai" | "Vaii" | "Vithkuqi" | "Vith" | "Wancho" | "Wcho"
            | "Warang_Citi" | "Wara" | "Yezidi" | "Yezi" | "Yi" | "Yiii" | "Zanabazar_Square" | "Zanb"
    )
}

fn match_unicode_prop(name: &str, ch: u32) -> bool {
    let Some(c) = char::from_u32(ch) else {
        return name == "C" || name == "Other" || name == "Cs" || name == "Surrogate" || name == "General_Category=Cs" || name == "gc=Cs" || name == "General_Category=Surrogate";
    };
    let key = name.split('=').next_back().unwrap_or(name);
    match key {
        "Any" => true,
        "Assigned" => c != '\u{FFFE}' && c != '\u{FFFF}',
        "L" | "Letter" | "Alphabetic" | "Alpha" | "LC" | "Cased_Letter" => c.is_alphabetic(),
        "Lu" | "Uppercase_Letter" | "Uppercase" | "Upper" => c.is_uppercase(),
        "Ll" | "Lowercase_Letter" | "Lowercase" | "Lower" => c.is_lowercase(),
        "Lt" | "Titlecase_Letter" => c.is_uppercase(),
        "Lm" | "Modifier_Letter" | "Lo" | "Other_Letter" => c.is_alphabetic() && !c.is_uppercase() && !c.is_lowercase(),
        "N" | "Nd" | "Number" | "Decimal_Number" => c.is_numeric(),
        "White_Space" | "WSpace" | "space" | "Z" | "Separator" => c.is_whitespace() || is_space(ch),
        "ASCII" => c.is_ascii(),
        "ASCII_Hex_Digit" | "AHex" | "Hex_Digit" | "Hex" => c.is_ascii_hexdigit(),
        "ID_Start" | "IDS" | "XID_Start" | "XIDS" => c.is_alphabetic(),
        "ID_Continue" | "IDC" | "XID_Continue" | "XIDC" => c.is_alphanumeric() || c == '_',
        "P" | "Punctuation" => c.is_ascii_punctuation(),
        "Cc" | "Control" => c.is_control(),
        _ => false,
    }
}
