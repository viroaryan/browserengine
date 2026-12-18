//! ECMAScript `Pattern` parser (ECMA-262 §22.2.1 plus Annex B.1.2).
//!
//! Handles the three grammar modes: legacy (no `u`/`v`, with the Annex B extensions),
//! Unicode (`u`) and UnicodeSets (`v`, with class set operations and properties of
//! strings), RegExp modifiers `(?ims-ims:...)`, duplicate named groups in different
//! alternatives, and every early error the specification lists.

use super::ast::{AssertKind, ClassSet, Node, ScopedFlags};
use super::charset::{self, CharSet, PropertySet};
use super::RegExpFlags;

pub type PResult<T> = Result<T, String>;

pub struct Parsed {
    pub root: Node,
    pub group_count: usize,
    /// `(name, group index)` for every named group, in pattern order (names may repeat).
    pub named_groups: Vec<(String, usize)>,
}

struct GroupName {
    name: String,
    index: usize,
    /// The (disjunction, alternative) path from the root, used for the
    /// "can both participate" duplicate-name early error.
    path: Vec<(u32, u32)>,
}

pub struct Parser {
    src: Vec<u32>,
    pos: usize,
    /// `u` or `v`.
    unicode: bool,
    /// `v`.
    sets: bool,
    /// The `NamedCaptureGroups` grammar parameter.
    named: bool,
    total_groups: usize,
    flags: ScopedFlags,
    group_count: usize,
    names: Vec<GroupName>,
    path: Vec<(u32, u32)>,
    next_disjunction: u32,
    has_named_refs: bool,
    guard: crate::stack::StackGuard,
}

const fn is_syntax_char(c: u32) -> bool {
    matches!(
        c,
        0x5E /*^*/ | 0x24 /*$*/ | 0x5C /*\*/ | 0x2E /*.*/ | 0x2A /***/ | 0x2B /*+*/ | 0x3F /*?*/ | 0x28 /*(*/ | 0x29 /*)*/
            | 0x5B /*[*/ | 0x5D /*]*/ | 0x7B /*{*/ | 0x7D /*}*/ | 0x7C /*|*/
    )
}

fn ch(c: char) -> u32 {
    c as u32
}


/// A scanned `{n}`, `{n,}` or `{n,m}` quantifier: its end, the digit span of the minimum,
/// the digit span of the maximum (when given) and whether a comma was present.
type BracedQuantifier = (usize, (usize, usize), Option<(usize, usize)>, bool);

impl Parser {
    pub fn new(pattern: &str, flags: RegExpFlags) -> Self {
        let unicode = flags.unicode || flags.unicode_sets;
        let src: Vec<u32> = if unicode {
            pattern.chars().map(|c| c as u32).collect()
        } else {
            pattern.encode_utf16().map(u32::from).collect()
        };
        let mut p = Self {
            src,
            pos: 0,
            unicode,
            sets: flags.unicode_sets,
            named: unicode,
            total_groups: 0,
            flags: ScopedFlags { ignore_case: flags.ignore_case, multiline: flags.multiline, dot_all: flags.dot_all },
            group_count: 0,
            names: Vec::new(),
            path: Vec::new(),
            next_disjunction: 0,
            has_named_refs: false,
            guard: crate::stack::StackGuard::new(),
        };
        let (count, has_names) = p.prescan();
        p.total_groups = count;
        if has_names {
            p.named = true;
        }
        p
    }

    /// Counts capturing groups and detects group names, so that `\N` and `\k` can be
    /// classified before the groups they refer to are parsed.
    fn prescan(&self) -> (usize, bool) {
        let s = &self.src;
        let mut i = 0;
        let mut count = 0;
        let mut has_names = false;
        let mut class_depth = 0usize;
        while i < s.len() {
            let c = s[i];
            if c == ch('\\') {
                i += 2;
                continue;
            }
            if class_depth > 0 {
                if c == ch(']') {
                    class_depth -= 1;
                } else if c == ch('[') && self.sets {
                    class_depth += 1;
                }
                i += 1;
                continue;
            }
            if c == ch('[') {
                class_depth = 1;
            } else if c == ch('(') {
                if s.get(i + 1) == Some(&ch('?')) {
                    if s.get(i + 2) == Some(&ch('<')) && !matches!(s.get(i + 3), Some(&x) if x == ch('=') || x == ch('!')) {
                        count += 1;
                        has_names = true;
                    }
                } else {
                    count += 1;
                }
            }
            i += 1;
        }
        (count, has_names)
    }

    pub fn parse(mut self) -> PResult<Parsed> {
        let mut root = self.disjunction()?;
        if self.pos < self.src.len() {
            return Err(if self.peek() == Some(ch(')')) { "Unmatched ')'".into() } else { "Unexpected character".into() });
        }
        if self.has_named_refs {
            resolve_named(&mut root, &self.names)?;
        }
        Ok(Parsed {
            root,
            group_count: self.group_count,
            named_groups: self.names.into_iter().map(|g| (g.name, g.index)).collect(),
        })
    }

    // ------------------------------------------------------------ cursor helpers

    fn peek(&self) -> Option<u32> {
        self.src.get(self.pos).copied()
    }

    fn peek_at(&self, k: usize) -> Option<u32> {
        self.src.get(self.pos + k).copied()
    }

    fn next(&mut self) -> Option<u32> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(ch(c)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn is(&self, c: char) -> bool {
        self.peek() == Some(ch(c))
    }

    fn max_char(&self) -> u32 {
        if self.unicode { charset::MAX_CP } else { 0xFFFF }
    }

    // ------------------------------------------------------------ disjunctions

    fn disjunction(&mut self) -> PResult<Node> {
        if self.guard.exceeded() {
            return Err("regular expression too large: nesting too deep".into());
        }
        let id = self.next_disjunction;
        self.next_disjunction += 1;
        let mut alts = Vec::new();
        let mut idx = 0u32;
        loop {
            self.path.push((id, idx));
            let alt = self.alternative();
            self.path.pop();
            alts.push(alt?);
            if !self.eat('|') {
                break;
            }
            idx += 1;
        }
        Ok(if alts.len() == 1 { alts.pop().expect("one alternative") } else { Node::Alt(alts) })
    }

    fn alternative(&mut self) -> PResult<Node> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ch('|') || c == ch(')') {
                break;
            }
            self.term(&mut items)?;
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().expect("one item"),
            _ => Node::Seq(items),
        })
    }

    /// Parses one Term, pushing its node(s). A non-Unicode astral literal pushes two
    /// code units, and a quantifier then applies to the second one only.
    fn term(&mut self, out: &mut Vec<Node>) -> PResult<()> {
        let c = self.peek().expect("term at end");
        // Assertions.
        let assertion = match c {
            0x5E => Some(AssertKind::Start),
            0x24 => Some(AssertKind::End),
            0x5C if self.peek_at(1) == Some(ch('b')) => Some(AssertKind::WordBoundary),
            0x5C if self.peek_at(1) == Some(ch('B')) => Some(AssertKind::NotWordBoundary),
            _ => None,
        };
        if let Some(kind) = assertion {
            self.pos += if c == 0x5C { 2 } else { 1 };
            if self.at_quantifier() {
                return Err("Nothing to repeat".into());
            }
            out.push(Node::Assert(kind));
            return Ok(());
        }
        if c == ch('(') && self.peek_at(1) == Some(ch('?')) {
            let la = self.peek_at(2);
            let lb = self.peek_at(3);
            let look = match (la, lb) {
                (Some(0x3D), _) => Some((true, false, 3)),
                (Some(0x21), _) => Some((true, true, 3)),
                (Some(0x3C), Some(0x3D)) => Some((false, false, 4)),
                (Some(0x3C), Some(0x21)) => Some((false, true, 4)),
                _ => None,
            };
            if let Some((ahead, negative, skip)) = look {
                self.pos += skip;
                let body = self.disjunction()?;
                if !self.eat(')') {
                    return Err("Unterminated group".into());
                }
                let node = Node::Look { ahead, negative, body: Box::new(body) };
                if self.at_quantifier() {
                    // Annex B: lookaheads are quantifiable without `u`/`v`.
                    if !ahead || self.unicode {
                        return Err("Invalid quantifier".into());
                    }
                    let cap0 = self.group_count;
                    return self.quantify(node, cap0, cap0, out);
                }
                out.push(node);
                return Ok(());
            }
        }
        let cap_start = self.group_count;
        let before = out.len();
        self.atom(out)?;
        let cap_end = self.group_count;
        if self.at_quantifier() && out.len() > before {
            let atom = out.pop().expect("atom");
            self.quantify(atom, cap_start, cap_end, out)?;
        }
        Ok(())
    }

    /// True when the cursor is at `*`, `+`, `?` or a well-formed `{n}`, `{n,}`, `{n,m}`.
    fn at_quantifier(&self) -> bool {
        match self.peek() {
            Some(0x2A | 0x2B | 0x3F) => true,
            Some(0x7B) => self.scan_braced(self.pos).is_some(),
            _ => false,
        }
    }

    /// Scans a braced quantifier starting at `at` (`{`). Returns its end and digit strings.
    fn scan_braced(&self, at: usize) -> Option<BracedQuantifier> {
        let s = &self.src;
        let mut i = at + 1;
        let d0 = i;
        while i < s.len() && (0x30..=0x39).contains(&s[i]) {
            i += 1;
        }
        if i == d0 {
            return None;
        }
        let min = (d0, i);
        let mut max = None;
        let mut open = false;
        if s.get(i) == Some(&ch(',')) {
            i += 1;
            let d1 = i;
            while i < s.len() && (0x30..=0x39).contains(&s[i]) {
                i += 1;
            }
            if i == d1 {
                open = true;
            } else {
                max = Some((d1, i));
            }
        } else {
            max = Some(min);
        }
        if s.get(i) != Some(&ch('}')) {
            return None;
        }
        Some((i + 1, min, max, open))
    }

    fn digits_value(&self, (a, b): (usize, usize)) -> u64 {
        let mut v: u64 = 0;
        for &d in &self.src[a..b] {
            v = v.saturating_mul(10).saturating_add(u64::from(d - 0x30));
        }
        v
    }

    /// Compares two decimal digit strings by value without overflow.
    fn digits_cmp(&self, x: (usize, usize), y: (usize, usize)) -> std::cmp::Ordering {
        let strip = |(a, b): (usize, usize)| {
            let mut a = a;
            while a + 1 < b && self.src[a] == 0x30 {
                a += 1;
            }
            &self.src[a..b]
        };
        let (sx, sy) = (strip(x), strip(y));
        sx.len().cmp(&sy.len()).then_with(|| sx.cmp(sy))
    }

    fn quantify(&mut self, atom: Node, first_cap: usize, end_cap: usize, out: &mut Vec<Node>) -> PResult<()> {
        let (min, max) = match self.next().expect("quantifier") {
            0x2A => (0, None),
            0x2B => (1, None),
            0x3F => (0, Some(1)),
            _ => {
                let (end, dmin, dmax, open) = self.scan_braced(self.pos - 1).expect("braced quantifier");
                self.pos = end;
                if let Some(dm) = dmax
                    && self.digits_cmp(dmin, dm) == std::cmp::Ordering::Greater
                {
                    return Err("numbers out of order in {} quantifier".into());
                }
                let min = self.digits_value(dmin);
                let max = if open { None } else { dmax.map(|d| self.digits_value(d)) };
                (min, max)
            }
        };
        let greedy = !self.eat('?');
        out.push(Node::Repeat { body: Box::new(atom), min, max, greedy, first_cap, end_cap });
        Ok(())
    }

    // ------------------------------------------------------------ atoms

    fn atom(&mut self, out: &mut Vec<Node>) -> PResult<()> {
        let c = self.next().expect("atom");
        match c {
            0x2E => out.push(Node::Dot),
            0x28 => out.push(self.group()?),
            0x5B => {
                let set = if self.sets { self.class_v()? } else { self.class_legacy()? };
                out.push(Node::Class(set));
            }
            0x5C => self.atom_escape(out)?,
            0x2A | 0x2B | 0x3F => return Err("Nothing to repeat".into()),
            0x7B => {
                if self.unicode {
                    return Err("Lone quantifier brackets".into());
                }
                if self.scan_braced(self.pos - 1).is_some() {
                    return Err("Nothing to repeat".into());
                }
                out.push(self.literal(c));
            }
            0x7D | 0x5D if self.unicode => return Err("Lone quantifier brackets".into()),
            _ => out.push(self.literal(c)),
        }
        Ok(())
    }

    /// A literal character node, folded into a class when `i` is in effect.
    fn literal(&self, c: u32) -> Node {
        if self.flags.ignore_case {
            let mut set = CharSet::single(c);
            set.close_over_case(self.unicode);
            if set.as_single().is_none() {
                return Node::Class(ClassSet::from_chars(set));
            }
        }
        Node::Char(c)
    }

    fn group(&mut self) -> PResult<Node> {
        if !self.eat('?') {
            let index = self.group_count;
            self.group_count += 1;
            let body = self.disjunction()?;
            if !self.eat(')') {
                return Err("Unterminated group".into());
            }
            return Ok(Node::Group { index, body: Box::new(body) });
        }
        if self.eat('<') {
            let name = self.group_name()?;
            let index = self.group_count;
            self.group_count += 1;
            self.add_group_name(name, index)?;
            let body = self.disjunction()?;
            if !self.eat(')') {
                return Err("Unterminated group".into());
            }
            return Ok(Node::Group { index, body: Box::new(body) });
        }
        if self.eat(':') {
            let body = self.disjunction()?;
            if !self.eat(')') {
                return Err("Unterminated group".into());
            }
            return Ok(Node::NonCap { mods: None, body: Box::new(body) });
        }
        // Modifiers: (?ims-ims:...)
        let mut add = ScopedFlags::default();
        let mut remove = ScopedFlags::default();
        let mut seen_dash = false;
        let mut any = false;
        loop {
            let Some(c) = self.next() else {
                return Err("Invalid group".into());
            };
            let target = if seen_dash { &mut remove } else { &mut add };
            let slot = match c {
                0x69 => &mut target.ignore_case,
                0x6D => &mut target.multiline,
                0x73 => &mut target.dot_all,
                0x2D if !seen_dash => {
                    seen_dash = true;
                    continue;
                }
                0x3A => break,
                _ => return Err("Invalid group".into()),
            };
            if *slot {
                return Err("Repeated flag in modifiers".into());
            }
            *slot = true;
            any = true;
        }
        if !any {
            return Err("Invalid group: empty modifiers".into());
        }
        if (add.ignore_case && remove.ignore_case) || (add.multiline && remove.multiline) || (add.dot_all && remove.dot_all) {
            return Err("Repeated flag in modifiers".into());
        }
        let saved = self.flags;
        let mut f = self.flags;
        if add.ignore_case {
            f.ignore_case = true;
        }
        if add.multiline {
            f.multiline = true;
        }
        if add.dot_all {
            f.dot_all = true;
        }
        if remove.ignore_case {
            f.ignore_case = false;
        }
        if remove.multiline {
            f.multiline = false;
        }
        if remove.dot_all {
            f.dot_all = false;
        }
        self.flags = f;
        let body = self.disjunction();
        self.flags = saved;
        let body = body?;
        if !self.eat(')') {
            return Err("Unterminated group".into());
        }
        Ok(Node::NonCap { mods: Some((add, remove)), body: Box::new(body) })
    }

    fn add_group_name(&mut self, name: String, index: usize) -> PResult<()> {
        for g in &self.names {
            if g.name != name {
                continue;
            }
            // The two groups may share a name only if some disjunction puts them in
            // different alternatives.
            let mut separated = false;
            for (a, b) in g.path.iter().zip(&self.path) {
                if a.0 != b.0 {
                    break;
                }
                if a.1 != b.1 {
                    separated = true;
                    break;
                }
            }
            if !separated {
                return Err("Duplicate capture group name".into());
            }
        }
        self.names.push(GroupName { name, index, path: self.path.clone() });
        Ok(())
    }

    /// RegExpIdentifierName followed by `>`.
    fn group_name(&mut self) -> PResult<String> {
        let mut name = String::new();
        let mut first = true;
        loop {
            let Some(mut c) = self.next() else {
                return Err("Invalid capture group name".into());
            };
            if c == ch('>') {
                if first {
                    return Err("Invalid capture group name".into());
                }
                return Ok(name);
            }
            if c == ch('\\') {
                if !self.eat('u') {
                    return Err("Invalid capture group name".into());
                }
                c = self.unicode_escape_value(true)?.ok_or_else(|| "Invalid Unicode escape".to_string())?;
            } else if (0xD800..=0xDBFF).contains(&c)
                && let Some(lo) = self.peek().filter(|l| (0xDC00..=0xDFFF).contains(l))
            {
                self.pos += 1;
                c = 0x10000 + ((c - 0xD800) << 10) + (lo - 0xDC00);
            }
            let ok = if first {
                c == ch('$') || c == ch('_') || charset::is_id_start(c)
            } else {
                c == ch('$') || c == 0x200C || c == 0x200D || charset::is_id_continue(c)
            };
            if !ok {
                return Err("Invalid capture group name".into());
            }
            name.push(char::from_u32(c).ok_or_else(|| "Invalid capture group name".to_string())?);
            first = false;
        }
    }

    // ------------------------------------------------------------ escapes

    fn atom_escape(&mut self, out: &mut Vec<Node>) -> PResult<()> {
        let Some(e) = self.peek() else {
            return Err("\\ at end of pattern".into());
        };
        // Character class escapes.
        if let Some(set) = self.class_escape_set()? {
            out.push(Node::Class(set));
            return Ok(());
        }
        // Backreferences.
        if (0x31..=0x39).contains(&e) {
            let save = self.pos;
            let mut n: u64 = 0;
            while let Some(d) = self.peek().filter(|d| (0x30..=0x39).contains(d)) {
                self.pos += 1;
                n = n.saturating_mul(10).saturating_add(u64::from(d - 0x30));
            }
            if n as usize <= self.total_groups && n <= self.total_groups as u64 {
                out.push(Node::Backref(vec![n as usize - 1]));
                return Ok(());
            }
            if self.unicode {
                return Err("Invalid escape".into());
            }
            self.pos = save;
        }
        if e == ch('k') && self.named {
            self.pos += 1;
            if !self.eat('<') {
                return Err("Invalid named reference".into());
            }
            let name = self.group_name()?;
            self.has_named_refs = true;
            out.push(Node::NamedBackref(name));
            return Ok(());
        }
        match self.character_escape(false)? {
            Escaped::Char(c) => {
                if !self.unicode && c > 0xFFFF {
                    unreachable!("non-unicode escapes are code units");
                }
                out.push(self.literal(c));
            }
            Escaped::Backslash => out.push(self.literal(ch('\\'))),
        }
        Ok(())
    }

    /// `\d \D \s \S \w \W \p{..} \P{..}` at the cursor (after the backslash): returns the
    /// set (case closure and complements applied for the current mode) and advances.
    fn class_escape_set(&mut self) -> PResult<Option<ClassSet>> {
        let Some(e) = self.peek() else { return Ok(None) };
        let (base, negate) = match e {
            0x64 => (charset::digit_set(), false),
            0x44 => (charset::digit_set(), true),
            0x73 => (charset::space_set(), false),
            0x53 => (charset::space_set(), true),
            0x77 => (self.word_set(), false),
            0x57 => (self.word_set(), true),
            0x70 | 0x50 if self.unicode => {
                self.pos += 1;
                let negate = e == 0x50;
                let set = self.property(negate)?;
                return Ok(Some(set));
            }
            _ => return Ok(None),
        };
        self.pos += 1;
        Ok(Some(ClassSet::from_chars(self.finish_escape(base, negate))))
    }

    fn word_set(&self) -> CharSet {
        let mut w = charset::word_set();
        if self.unicode && self.flags.ignore_case {
            w.add(0x17F);
            w.add(0x212A);
        }
        w
    }

    /// Applies case closure and complement to a class escape's base set. In `v` mode
    /// the closure comes first (MaybeSimpleCaseFolding, then CharacterComplement); in
    /// the other modes the complement is taken first and closure happens on matching.
    fn finish_escape(&self, mut base: CharSet, negate: bool) -> CharSet {
        let max = self.max_char();
        if self.flags.ignore_case {
            if self.sets || !negate {
                base.close_over_case(self.unicode);
                return if negate { base.complement(max) } else { base };
            }
            let mut c = base.complement(max);
            c.close_over_case(self.unicode);
            return c;
        }
        if negate { base.complement(max) } else { base }
    }

    /// `{Name}` or `{Name=Value}` after `\p` / `\P`.
    fn property(&mut self, negate: bool) -> PResult<ClassSet> {
        if !self.eat('{') {
            return Err("Invalid property name".into());
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == ch('}') {
                break;
            }
            self.pos += 1;
        }
        if !self.eat('}') {
            return Err("Invalid property name".into());
        }
        let body: String = self.src[start..self.pos - 1].iter().filter_map(|&c| char::from_u32(c)).collect();
        if body.is_empty() || body.chars().any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '=')) {
            return Err("Invalid property name".into());
        }
        match charset::resolve_property(&body, self.sets) {
            Some(PropertySet::Chars(set)) => Ok(ClassSet::from_chars(self.finish_escape(set, negate))),
            Some(PropertySet::Strings(list)) => {
                if negate {
                    return Err("Invalid property name".into());
                }
                let mut cs = ClassSet::default();
                for s in list {
                    let v: Vec<u32> = s.chars().map(|c| c as u32).collect();
                    cs.add_string(self.fold_string(v));
                }
                if self.flags.ignore_case {
                    cs.chars.close_over_case(true);
                }
                Ok(cs)
            }
            None => Err("Invalid property name".into()),
        }
    }

    /// Canonicalizes a class string for comparison when `i` is in effect.
    fn fold_string(&self, s: Vec<u32>) -> Vec<u32> {
        if self.flags.ignore_case && s.len() != 1 {
            s.into_iter().map(|c| charset::canonical(c, self.unicode)).collect()
        } else {
            s
        }
    }

    /// Parses a CharacterEscape (the backslash and escape letter are at/after the cursor:
    /// the cursor is on the letter). `in_class` selects the ClassEscape rules.
    fn character_escape(&mut self, in_class: bool) -> PResult<Escaped> {
        let e = self.next().ok_or_else(|| "\\ at end of pattern".to_string())?;
        let v = match e {
            0x74 => 0x09,
            0x6E => 0x0A,
            0x76 => 0x0B,
            0x66 => 0x0C,
            0x72 => 0x0D,
            0x63 => {
                // \c ControlLetter
                if let Some(l) = self.peek().filter(|c| (0x41..=0x5A).contains(c) || (0x61..=0x7A).contains(c)) {
                    self.pos += 1;
                    l % 32
                } else if !self.unicode
                    && in_class
                    && let Some(l) = self.peek().filter(|c| (0x30..=0x39).contains(c) || *c == ch('_'))
                {
                    // Annex B ClassControlLetter.
                    self.pos += 1;
                    l % 32
                } else if self.unicode {
                    return Err("Invalid unicode escape".into());
                } else {
                    // Annex B: `\c` not followed by a control letter is a literal backslash.
                    self.pos -= 1;
                    return Ok(Escaped::Backslash);
                }
            }
            0x30 => {
                if self.peek().is_some_and(|d| (0x30..=0x39).contains(&d)) {
                    if self.unicode {
                        return Err("Invalid decimal escape".into());
                    }
                    self.pos -= 1;
                    self.legacy_octal()
                } else {
                    0
                }
            }
            0x31..=0x37 if !self.unicode => {
                self.pos -= 1;
                self.legacy_octal()
            }
            0x38 | 0x39 if !self.unicode => e,
            0x78 => {
                if let Some(v) = self.hex(2) {
                    v
                } else if self.unicode {
                    return Err("Invalid escape".into());
                } else {
                    e
                }
            }
            0x75 => match self.unicode_escape_value(self.unicode)? {
                Some(v) => v,
                None if self.unicode => return Err("Invalid Unicode escape".into()),
                None => e,
            },
            0x2D if self.unicode && in_class => e,
            0x62 if in_class => 0x08,
            _ => {
                if self.unicode {
                    if is_syntax_char(e) || e == ch('/') {
                        e
                    } else {
                        return Err("Invalid escape".into());
                    }
                } else if e == ch('k') && self.named {
                    return Err("Invalid named reference".into());
                } else {
                    e
                }
            }
        };
        Ok(Escaped::Char(v))
    }

    /// Annex B LegacyOctalEscapeSequence at the cursor (first digit not yet consumed).
    fn legacy_octal(&mut self) -> u32 {
        let d0 = self.next().expect("digit") - 0x30;
        let is_oct = |c: Option<u32>| c.is_some_and(|c| (0x30..=0x37).contains(&c));
        if !is_oct(self.peek()) {
            return d0;
        }
        let d1 = self.next().expect("digit") - 0x30;
        if d0 <= 3 && is_oct(self.peek()) {
            let d2 = self.next().expect("digit") - 0x30;
            return d0 * 64 + d1 * 8 + d2;
        }
        d0 * 8 + d1
    }

    fn hex(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for k in 0..n {
            let d = char::from_u32(self.peek_at(k)?)?.to_digit(16)?;
            v = v * 16 + d;
        }
        self.pos += n;
        Some(v)
    }

    /// After `\u`: `XXXX` (joining a following `\uXXXX` low surrogate in Unicode mode)
    /// or, in Unicode mode, `{X...}`. Returns `None` (cursor unchanged) when malformed.
    fn unicode_escape_value(&mut self, unicode: bool) -> PResult<Option<u32>> {
        if unicode && self.is('{') {
            let save = self.pos;
            self.pos += 1;
            let mut v: u32 = 0;
            let mut digits = 0;
            while let Some(d) = self.peek().and_then(char::from_u32).and_then(|c| c.to_digit(16)) {
                self.pos += 1;
                v = v.saturating_mul(16).saturating_add(d);
                if v > charset::MAX_CP {
                    return Err("Invalid Unicode escape".into());
                }
                digits += 1;
            }
            if digits == 0 || !self.eat('}') {
                self.pos = save;
                return Ok(None);
            }
            return Ok(Some(v));
        }
        let Some(v) = self.hex(4) else { return Ok(None) };
        if unicode && (0xD800..=0xDBFF).contains(&v) && self.is('\\') && self.peek_at(1) == Some(ch('u')) {
            let save = self.pos;
            self.pos += 2;
            if let Some(lo) = self.hex(4)
                && (0xDC00..=0xDFFF).contains(&lo)
            {
                return Ok(Some(0x10000 + ((v - 0xD800) << 10) + (lo - 0xDC00)));
            }
            self.pos = save;
        }
        Ok(Some(v))
    }

    // ------------------------------------------------------------ legacy and `u` classes

    fn class_legacy(&mut self) -> PResult<ClassSet> {
        let negated = self.eat('^');
        let mut set = CharSet::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("Unterminated character class".into());
            };
            if c == ch(']') {
                self.pos += 1;
                break;
            }
            let a = self.class_atom()?;
            if self.is('-') && self.peek_at(1).is_some_and(|n| n != ch(']')) {
                self.pos += 1;
                let b = self.class_atom()?;
                match (&a, &b) {
                    (ClassAtom::Char(lo), ClassAtom::Char(hi)) => {
                        if lo > hi {
                            return Err("Range out of order in character class".into());
                        }
                        set.add_range(*lo, *hi);
                    }
                    _ => {
                        if self.unicode {
                            return Err("Invalid character class".into());
                        }
                        for x in [a, ClassAtom::Char(ch('-')), b] {
                            match x {
                                ClassAtom::Char(c) => set.add(c),
                                ClassAtom::Set(s) => set.add_set(&s),
                            }
                        }
                    }
                }
                continue;
            }
            match a {
                ClassAtom::Char(c) => set.add(c),
                ClassAtom::Set(s) => set.add_set(&s),
            }
        }
        if self.flags.ignore_case {
            set.close_over_case(self.unicode);
        }
        if negated {
            set = set.complement(self.max_char());
        }
        Ok(ClassSet::from_chars(set))
    }

    fn class_atom(&mut self) -> PResult<ClassAtom> {
        let c = self.next().ok_or_else(|| "Unterminated character class".to_string())?;
        if c != ch('\\') {
            return Ok(ClassAtom::Char(c));
        }
        let Some(e) = self.peek() else {
            return Err("\\ at end of pattern".into());
        };
        if matches!(e, 0x64 | 0x44 | 0x73 | 0x53 | 0x77 | 0x57) || (self.unicode && matches!(e, 0x70 | 0x50)) {
            // Raw (unclosed) sets: the class is closed as a whole afterwards.
            self.pos += 1;
            let raw = match e {
                0x64 => charset::digit_set(),
                0x44 => charset::digit_set().complement(self.max_char()),
                0x73 => charset::space_set(),
                0x53 => charset::space_set().complement(self.max_char()),
                0x77 => self.word_set(),
                0x57 => self.word_set().complement(self.max_char()),
                _ => {
                    if !self.eat('{') {
                        return Err("Invalid property name".into());
                    }
                    self.pos -= 1;
                    let saved = self.flags.ignore_case;
                    self.flags.ignore_case = false;
                    let r = self.property(e == 0x50);
                    self.flags.ignore_case = saved;
                    r?.chars
                }
            };
            return Ok(ClassAtom::Set(raw));
        }
        if e == ch('B') && self.unicode {
            return Err("Invalid class escape".into());
        }
        match self.character_escape(true)? {
            Escaped::Char(v) => Ok(ClassAtom::Char(v)),
            Escaped::Backslash => Ok(ClassAtom::Char(ch('\\'))),
        }
    }

    // ------------------------------------------------------------ `v` classes

    /// ClassSetExpression after `[`. Returns the final (closed, complemented) set.
    fn class_v(&mut self) -> PResult<ClassSet> {
        if self.guard.exceeded() {
            return Err("regular expression too large: nesting too deep".into());
        }
        let negated = self.eat('^');
        let mut result: ClassSet;
        if self.eat(']') {
            result = ClassSet::default();
        } else {
            let first = self.class_set_operand_or_range()?;
            if self.at_double('&') {
                result = first.into_operand()?;
                while self.at_double('&') {
                    self.pos += 2;
                    if self.is('&') {
                        return Err("Invalid set operation in character class".into());
                    }
                    let rhs = self.class_set_operand_or_range()?.into_operand()?;
                    result = self.intersect(result, rhs);
                }
            } else if self.at_double('-') {
                result = first.into_operand()?;
                while self.at_double('-') {
                    self.pos += 2;
                    let rhs = self.class_set_operand_or_range()?.into_operand()?;
                    result = self.subtract(result, rhs);
                }
            } else {
                result = first.into_union_member();
                while !self.is(']') {
                    if self.peek().is_none() {
                        return Err("Unterminated character class".into());
                    }
                    if self.at_double('&') || self.at_double('-') {
                        return Err("Invalid set operation in character class".into());
                    }
                    let item = self.class_set_operand_or_range()?.into_union_member();
                    result.union(item);
                }
            }
            if !self.eat(']') {
                return Err(if self.peek().is_none() {
                    "Unterminated character class".into()
                } else {
                    "Invalid set operation in character class".into()
                });
            }
        }
        if negated {
            if result.may_contain_strings() {
                return Err("Negated character class may contain strings".into());
            }
            result.chars = result.chars.complement(charset::MAX_CP);
        }
        Ok(result)
    }

    fn at_double(&self, c: char) -> bool {
        self.peek() == Some(ch(c)) && self.peek_at(1) == Some(ch(c))
    }

    fn intersect(&self, a: ClassSet, b: ClassSet) -> ClassSet {
        let chars = a.chars.intersect(&b.chars);
        let strings = a.strings.into_iter().filter(|s| b.strings.contains(s)).collect();
        ClassSet { chars, strings }
    }

    fn subtract(&self, a: ClassSet, b: ClassSet) -> ClassSet {
        let chars = a.chars.subtract(&b.chars);
        let strings = a.strings.into_iter().filter(|s| !b.strings.contains(s)).collect();
        ClassSet { chars, strings }
    }

    /// A closed single character set (case closure when `i` is in effect).
    fn leaf_char(&self, c: u32) -> CharSet {
        let mut s = CharSet::single(c);
        if self.flags.ignore_case {
            s.close_over_case(true);
        }
        s
    }

    fn class_set_operand_or_range(&mut self) -> PResult<VItem> {
        if self.eat('[') {
            return Ok(VItem::Operand(self.class_v()?));
        }
        if self.is('\\') {
            let e = self.peek_at(1);
            if e == Some(ch('q')) {
                self.pos += 2;
                if !self.eat('{') {
                    return Err("Invalid escape".into());
                }
                return Ok(VItem::Operand(self.class_string_disjunction()?));
            }
            if matches!(e, Some(0x64 | 0x44 | 0x73 | 0x53 | 0x77 | 0x57 | 0x70 | 0x50)) {
                self.pos += 1;
                let set = self.class_escape_set()?.expect("class escape");
                return Ok(VItem::Operand(set));
            }
        }
        let a = self.class_set_character()?;
        if self.is('-') && self.peek_at(1) != Some(ch('-')) {
            self.pos += 1;
            let b = self.class_set_character()?;
            if a > b {
                return Err("Range out of order in character class".into());
            }
            let mut s = CharSet::range(a, b);
            if self.flags.ignore_case {
                s.close_over_case(true);
            }
            return Ok(VItem::Range(s));
        }
        Ok(VItem::Char(self.leaf_char(a)))
    }

    /// ClassSetCharacter.
    fn class_set_character(&mut self) -> PResult<u32> {
        let Some(c) = self.peek() else {
            return Err("Unterminated character class".into());
        };
        const DOUBLE: &str = "&!#$%*+,.:;<=>?@^`~";
        if let Some(n) = self.peek_at(1)
            && n == c
            && char::from_u32(c).is_some_and(|x| DOUBLE.contains(x))
        {
            return Err("Invalid set operation in character class".into());
        }
        if c == ch('\\') {
            self.pos += 1;
            let Some(e) = self.peek() else {
                return Err("\\ at end of pattern".into());
            };
            if char::from_u32(e).is_some_and(|x| "&-!#%,:;<=>@`~".contains(x)) {
                self.pos += 1;
                return Ok(e);
            }
            if e == ch('b') {
                self.pos += 1;
                return Ok(0x08);
            }
            return match self.character_escape(false)? {
                Escaped::Char(v) => Ok(v),
                Escaped::Backslash => Err("Invalid escape".into()),
            };
        }
        if char::from_u32(c).is_some_and(|x| "()[]{}/-|".contains(x)) {
            return Err("Invalid character in character class".into());
        }
        self.pos += 1;
        Ok(c)
    }

    /// `\q{...}` after the opening brace.
    fn class_string_disjunction(&mut self) -> PResult<ClassSet> {
        let mut set = ClassSet::default();
        let mut cur: Vec<u32> = Vec::new();
        loop {
            if self.eat('}') {
                set.add_string(self.fold_string(std::mem::take(&mut cur)));
                break;
            }
            if self.eat('|') {
                set.add_string(self.fold_string(std::mem::take(&mut cur)));
                continue;
            }
            if self.peek().is_none() {
                return Err("Unterminated class string disjunction".into());
            }
            cur.push(self.class_set_character()?);
        }
        if self.flags.ignore_case {
            set.chars.close_over_case(true);
        }
        Ok(set)
    }
}

enum Escaped {
    Char(u32),
    /// Annex B: a `\` that does not start an escape (`\c` without a control letter).
    Backslash,
}

enum ClassAtom {
    Char(u32),
    Set(CharSet),
}

enum VItem {
    Char(CharSet),
    Range(CharSet),
    Operand(ClassSet),
}

impl VItem {
    fn into_operand(self) -> PResult<ClassSet> {
        match self {
            VItem::Char(s) => Ok(ClassSet::from_chars(s)),
            VItem::Operand(s) => Ok(s),
            VItem::Range(_) => Err("Invalid set operation in character class".into()),
        }
    }

    fn into_union_member(self) -> ClassSet {
        match self {
            VItem::Char(s) | VItem::Range(s) => ClassSet::from_chars(s),
            VItem::Operand(s) => s,
        }
    }
}

fn resolve_named(root: &mut Node, names: &[GroupName]) -> PResult<()> {
    let mut stack: Vec<&mut Node> = vec![root];
    while let Some(n) = stack.pop() {
        match n {
            Node::NamedBackref(name) => {
                let idx: Vec<usize> = names.iter().filter(|g| &g.name == name).map(|g| g.index).collect();
                if idx.is_empty() {
                    return Err("Invalid named capture referenced".into());
                }
                *n = Node::Backref(idx);
            }
            Node::Seq(v) | Node::Alt(v) => stack.extend(v.iter_mut()),
            Node::Group { body, .. } | Node::NonCap { body, .. } | Node::Repeat { body, .. } | Node::Look { body, .. } => {
                stack.push(body)
            }
            _ => {}
        }
    }
    Ok(())
}
