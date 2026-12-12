//! ECMAScript regular expressions: a spec-conformant pattern parser (ES2025 including
//! the `v` flag, modifiers, duplicate named groups and Annex B), a compiler to a small
//! instruction set and a backtracking interpreter that keeps its state on the heap.
//!
//! Input is matched as UTF-16 code units, or as code points when `u`/`v` is set; match
//! positions are always reported as UTF-16 offsets.

mod ast;
pub mod charset;
mod compile;
mod exec;
mod parser;

use std::rc::Rc;

/// A search gave up: the step budget or backtrack stack was exhausted (catastrophic
/// backtracking), so the caller throws instead of hanging.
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
                _ => return Err(format!("Invalid regular expression flags '{s}'")),
            };
            if *slot {
                return Err(format!("Invalid regular expression flags '{s}'"));
            }
            *slot = true;
        }
        if f.unicode && f.unicode_sets {
            return Err(format!("Invalid regular expression flags '{s}'"));
        }
        Ok(f)
    }

    pub fn to_canonical_string(self) -> String {
        let mut out = String::with_capacity(8);
        for (on, c) in [
            (self.has_indices, 'd'),
            (self.global, 'g'),
            (self.ignore_case, 'i'),
            (self.multiline, 'm'),
            (self.dot_all, 's'),
            (self.unicode, 'u'),
            (self.unicode_sets, 'v'),
            (self.sticky, 'y'),
        ] {
            if on {
                out.push(c);
            }
        }
        out
    }
}

pub struct CompiledRegExp {
    /// `source` as exposed to JS (EscapeRegExpPattern applied).
    pub source: Rc<str>,
    /// The pattern text exactly as given ([[OriginalSource]]).
    original: Rc<str>,
    pub flags: RegExpFlags,
    program: compile::Program,
    pub group_count: usize,
    /// `(name, group index)` per named group in pattern order. A name appears more than
    /// once when duplicate names sit in different alternatives.
    pub named_groups: Vec<(Rc<str>, usize)>,
    /// Search buffers reused from one `exec` to the next.
    scratch: std::cell::RefCell<exec::Scratch>,
}

impl std::fmt::Debug for CompiledRegExp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "/{}/{}", self.source, self.flags.to_canonical_string())
    }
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

impl CompiledRegExp {
    /// Parses and compiles `pattern` with `flags_str`. The error is the SyntaxError
    /// message.
    pub fn compile(pattern: &str, flags_str: &str) -> Result<Self, String> {
        let flags = RegExpFlags::parse(flags_str)?;
        let parsed = parser::Parser::new(pattern, flags)
            .parse()
            .map_err(|e| format!("Invalid regular expression: /{pattern}/{flags_str}: {e}"))?;
        let unicode = flags.unicode || flags.unicode_sets;
        let scoped = ast::ScopedFlags { ignore_case: flags.ignore_case, multiline: flags.multiline, dot_all: flags.dot_all };
        let program = compile::compile(&parsed.root, scoped, unicode)
            .map_err(|e| format!("Invalid regular expression: /{pattern}/{flags_str}: {e}"))?;
        let source_str = if pattern.is_empty() { "(?:)".to_string() } else { escape_source(pattern) };
        Ok(Self {
            source: Rc::from(source_str),
            original: Rc::from(pattern),
            flags,
            program,
            group_count: parsed.group_count,
            named_groups: parsed.named_groups.into_iter().map(|(n, i)| (Rc::from(n), i)).collect(),
            scratch: std::cell::RefCell::new(exec::Scratch::default()),
        })
    }

    /// Searches `input` starting at UTF-16 code-unit offset `start_utf16`.
    pub fn exec(&self, input: &str, start_utf16: usize) -> Result<Option<MatchResult>, BacktrackLimit> {
        let enc = Encoded::new(input, self.is_unicode());
        self.exec_encoded(&enc, start_utf16)
    }

    /// The pattern text exactly as given to the constructor.
    pub fn original_source(&self) -> &str {
        &self.original
    }

    pub fn is_unicode(&self) -> bool {
        self.flags.unicode || self.flags.unicode_sets
    }

    /// Like [`Self::exec`] on an input encoded once with [`Encoded::new`].
    pub fn exec_encoded(&self, enc: &Encoded, start_utf16: usize) -> Result<Option<MatchResult>, BacktrackLimit> {
        self.exec_encoded_mode(enc, start_utf16, self.flags.sticky)
    }

    /// Like [`Self::exec_encoded`], choosing sticky (match only at `start_utf16`) or
    /// searching forward regardless of the `y` flag.
    pub fn exec_encoded_mode(&self, enc: &Encoded, start_utf16: usize, sticky: bool) -> Result<Option<MatchResult>, BacktrackLimit> {
        if start_utf16 > enc.len_utf16 {
            return Ok(None);
        }
        let mapped = enc.unicode && !enc.ascii;
        let start_idx = if mapped { enc.utf16_to_idx[start_utf16] } else { start_utf16 };
        // A nested search of the same regex (none happens today) would find the buffers
        // taken and simply start with empty ones.
        let sc = self.scratch.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
        match &enc.units {
            Units::Ascii(s) => self.run_exec(exec::Exec::with_scratch(&self.program, s.as_bytes(), self.group_count, sc), enc, start_idx, sticky, mapped),
            Units::Wide(v) => self.run_exec(exec::Exec::with_scratch(&self.program, &v[..], self.group_count, sc), enc, start_idx, sticky, mapped),
        }
    }

    #[inline]
    fn run_exec<U: exec::Unit>(&self, mut ex: exec::Exec<'_, U>, enc: &Encoded, start_idx: usize, sticky: bool, mapped: bool) -> Result<Option<MatchResult>, BacktrackLimit> {
        let found = ex.search(start_idx, sticky);
        let res = match found {
            Err(_) => Err(BacktrackLimit),
            Ok(None) => Ok(None),
            Ok(Some((s, e))) => {
                let map = |i: usize| if mapped { enc.idx_to_utf16[i] } else { i };
                let caps = (0..self.group_count)
                    .map(|g| {
                        let (a, b) = (ex.caps[2 * g + 2], ex.caps[2 * g + 3]);
                        if a == usize::MAX || b == usize::MAX { None } else { Some((map(a), map(b))) }
                    })
                    .collect();
                Ok(Some(MatchResult { start: map(s), end: map(e), captures: caps }))
            }
        };
        if let Ok(mut slot) = self.scratch.try_borrow_mut() {
            *slot = ex.into_scratch();
        }
        res
    }

    /// Returns the next UTF-16 position after an empty match (steps over a surrogate
    /// pair when `u`/`v` is set).
    pub fn advance_index(&self, input: &str, utf16_index: usize) -> usize {
        if !self.is_unicode() {
            return utf16_index + 1;
        }
        let mut off = 0usize;
        for c in input.chars() {
            let l = c.len_utf16();
            if off == utf16_index {
                return off + l;
            }
            if off > utf16_index {
                break;
            }
            off += l;
        }
        utf16_index + 1
    }
}

/// EscapeRegExpPattern: `source` must re-parse to the same pattern inside `/.../`.
fn escape_source(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                out.push('\\');
                if let Some(n) = chars.next() {
                    match n {
                        '\n' => out.push('n'),
                        '\r' => out.push('r'),
                        '\u{2028}' => out.push_str("u2028"),
                        '\u{2029}' => out.push_str("u2029"),
                        _ => out.push(n),
                    }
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
            '/' if !in_class => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    out
}

/// A regex input converted to the matcher's units, with UTF-16 offset maps. An ASCII
/// string is matched on its own bytes, with no copy: a tokenizer that matches each token
/// against the rest of a large source would otherwise convert the whole rest every time.
#[derive(Debug)]
pub struct Encoded {
    units: Units,
    idx_to_utf16: Vec<usize>,
    utf16_to_idx: Vec<usize>,
    pub unicode: bool,
    pub ascii: bool,
    pub len_utf16: usize,
}

#[derive(Debug)]
enum Units {
    Ascii(std::rc::Rc<str>),
    Wide(Vec<u32>),
}

impl Encoded {
    pub fn new(input: &str, unicode: bool) -> Self {
        Self::from_rc(&std::rc::Rc::from(input), unicode)
    }

    /// The encoding of an input already known to be ASCII, skipping the scan that checks it.
    pub fn from_ascii_rc(input: &std::rc::Rc<str>, unicode: bool) -> Self {
        debug_assert!(input.is_ascii());
        let len = input.len();
        Self { units: Units::Ascii(std::rc::Rc::clone(input)), idx_to_utf16: Vec::new(), utf16_to_idx: Vec::new(), unicode, ascii: true, len_utf16: len }
    }

    pub fn from_rc(input: &std::rc::Rc<str>, unicode: bool) -> Self {
        let ascii = input.is_ascii();
        if ascii {
            let len = input.len();
            return Self { units: Units::Ascii(std::rc::Rc::clone(input)), idx_to_utf16: Vec::new(), utf16_to_idx: Vec::new(), unicode, ascii, len_utf16: len };
        }
        if !unicode {
            let units: Vec<u32> = input.encode_utf16().map(u32::from).collect();
            let len = units.len();
            // Non-Unicode mode: match units are UTF-16 offsets.
            return Self { units: Units::Wide(units), idx_to_utf16: Vec::new(), utf16_to_idx: Vec::new(), unicode, ascii, len_utf16: len };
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
        Self { units: Units::Wide(units), idx_to_utf16, utf16_to_idx, unicode, ascii, len_utf16: u16_off }
    }
}

#[cfg(test)]
mod tests;
