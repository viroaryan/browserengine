//! The Unicode Collation Algorithm (UTS #10) over the CLDR 48 root collation, with CLDR
//! tailorings (UTS #35 part 5) built at run time from each locale's rule string.
//!
//! - Input is normalized to NFD, so canonically equivalent strings compare equal.
//! - Contractions are matched longest-first, then extended with unblocked non-starters
//!   (discontiguous matching, UCA S2.1.1–S2.1.3). Tailorings add contractions and
//!   prefix ("context before") mappings such as Japanese `ぁ|ー`.
//! - Code points the table lacks get implicit weights (UCA §10.1), Han by its block.
//! - Tailoring rules insert new weights directly after (or `[before n]` before) the reset
//!   position at the relation's level. Positions are kept symbolically while the rules are
//!   applied and turned into numbers once, so later rules can insert between earlier ones.
//! - `[reorder ...]` permutes whole script groups by giving every primary a group rank.
//! - Comparison runs level by level: primary, secondary (optionally backwards), the case
//!   level, tertiary (with caseFirst), and with alternate=shifted ignores variable weights.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::collation_data as data;
use crate::normalize::{Form, ccc, nfd_code_points, normalize};

/// The common secondary and tertiary weights of the root collation.
const COMMON_S: u32 = 0x20;
const COMMON_T: u32 = 0x02;

/// One collation element with final weights. Primaries carry the reorder rank of their
/// script group in the top byte; secondaries and tertiaries are the root weight shifted
/// left by 16 with the tailoring insertion index in the low bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ce {
    pub p: u64,
    pub s: u32,
    pub t: u32,
    pub var: bool,
    /// 0 lowercase, 1 mixed, 2 uppercase.
    pub case: u8,
}

/// The comparison strength (UCA levels).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Strength {
    Primary = 1,
    Secondary = 2,
    Tertiary = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseFirst {
    Off,
    Upper,
    Lower,
}

/// What a comparison asks for, after ECMA-402 options were applied over the tailoring's
/// own settings.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub strength: Strength,
    pub case_level: bool,
    pub case_first: CaseFirst,
    pub shifted: bool,
    pub numeric: bool,
}

// ---------------------------------------------------------------------------------------
// A set of code points with constant-time lookup in the BMP (collation's hot path)

#[derive(Default)]
struct CpSet {
    bmp: Vec<u64>,
    other: Vec<u32>,
}

impl CpSet {
    fn from_iter(it: impl IntoIterator<Item = u32>) -> Self {
        let mut set = CpSet { bmp: vec![0; 1024], other: Vec::new() };
        for c in it {
            if c < 0x10000 {
                set.bmp[(c >> 6) as usize] |= 1 << (c & 63);
            } else {
                set.other.push(c);
            }
        }
        set.other.sort_unstable();
        set.other.dedup();
        set
    }

    #[inline]
    fn contains(&self, c: u32) -> bool {
        if c < 0x10000 {
            self.bmp[(c >> 6) as usize] & (1 << (c & 63)) != 0
        } else {
            self.other.binary_search(&c).is_ok()
        }
    }
}

// ---------------------------------------------------------------------------------------
// Root data access

fn unpack(x: u64) -> (u32, u32, u32, bool) {
    ((x >> 32) as u32, ((x >> 16) & 0xFFFF) as u32, ((x >> 8) & 0xFF) as u32, x & 1 == 1)
}

fn ce_slice(r: u32) -> &'static [u64] {
    let start = (r >> 5) as usize;
    &data::CES[start..start + (r & 31) as usize]
}

/// Code points below this have their root mapping found by direct index.
const FAST_LIMIT: u32 = 0x3400;

thread_local! {
    /// `SINGLES` index + 1 for each code point below `FAST_LIMIT` (0 when unmapped).
    static FAST_SINGLES: Vec<u32> = {
        let mut t = vec![0u32; FAST_LIMIT as usize];
        for (i, &(c, _)) in data::SINGLES.iter().enumerate() {
            if c < FAST_LIMIT {
                t[c as usize] = i as u32 + 1;
            }
        }
        t
    };
}

fn root_single(cp: u32) -> Option<&'static [u64]> {
    if cp < FAST_LIMIT {
        let i = FAST_SINGLES.with(|t| t[cp as usize]);
        return (i != 0).then(|| ce_slice(data::SINGLES[i as usize - 1].1));
    }
    data::SINGLES.binary_search_by_key(&cp, |&(c, _)| c).ok().map(|i| ce_slice(data::SINGLES[i].1))
}

fn root_contraction(s: &str) -> Option<&'static [u64]> {
    data::CONTRACTIONS.binary_search_by(|(k, _)| (*k).cmp(s)).ok().map(|i| ce_slice(data::CONTRACTIONS[i].1))
}

thread_local! {
    /// Every proper prefix of a root contraction, as code points.
    static ROOT_PREFIXES: HashSet<Vec<u32>> = {
        let mut set = HashSet::new();
        for (k, _) in data::CONTRACTIONS {
            let cps: Vec<u32> = k.chars().map(|c| c as u32).collect();
            for n in 1..cps.len() {
                set.insert(cps[..n].to_vec());
            }
        }
        set
    };
    /// The first code point of every root contraction.
    static ROOT_STARTS: HashSet<u32> =
        data::CONTRACTIONS.iter().filter_map(|(k, _)| k.chars().next().map(|c| c as u32)).collect();
    static TAILORINGS: RefCell<HashMap<(String, String), Rc<Tailoring>>> = RefCell::new(HashMap::new());
}

/// Unified ideographs in the CJK Unified Ideographs and CJK Compatibility Ideographs blocks
/// (the "core" Han implicit base FB40); other unified ideographs use FB80.
fn implicit_pkey(cp: u32) -> u32 {
    const SPECIAL: &[(u32, u32, u32, u32)] = &[
        (0x17000, 0x187FF, 0xFB00, 0x17000),
        (0x18800, 0x18AFF, 0xFB01, 0x18800),
        (0x18D00, 0x18D7F, 0xFB00, 0x17000),
        (0x18D80, 0x18DFF, 0xFB01, 0x18800),
        (0x1B170, 0x1B2FF, 0xFB02, 0x1B170),
        (0x18B00, 0x18CFF, 0xFB03, 0x18B00),
        (0x18E00, 0x191DF, 0xFB04, 0x18E00),
        (0x3D000, 0x3FC3F, 0xFB05, 0x3D000),
    ];
    for &(a, b, base, start) in SPECIAL {
        if (a..=b).contains(&cp) {
            return (base << 16) | ((cp - start) | 0x8000);
        }
    }
    let unified = in_ranges(binary_property("Unified_Ideograph"), cp);
    let base = if unified && (matches!(cp, 0x4E00..=0x9FFF) || matches!(cp, 0xF900..=0xFAFF)) {
        0xFB40
    } else if unified {
        0xFB80
    } else {
        0xFBC0
    };
    ((base + (cp >> 15)) << 16) | ((cp & 0x7FFF) | 0x8000)
}

fn binary_property(name: &str) -> &'static [(u32, u32)] {
    let t = crate::unicode_tables::BINARY;
    t.binary_search_by(|e| e.0.cmp(name)).map(|i| t[i].1).unwrap_or(&[])
}

fn in_ranges(r: &[(u32, u32)], c: u32) -> bool {
    r.binary_search_by(|&(a, b)| {
        if c < a {
            Ordering::Greater
        } else if c > b {
            Ordering::Less
        } else {
            Ordering::Equal
        }
    })
    .is_ok()
}

/// Case of a root collation element from its tertiary weight (UCA tertiary table: the
/// capital forms are 08–0C and 1D).
fn root_case(t: u32) -> u8 {
    if matches!(t, 0x08..=0x0C | 0x1D) { 2 } else { 0 }
}

/// Case of a tailored string from its letters.
fn string_case(cps: &[u32]) -> u8 {
    let (mut up, mut low) = (false, false);
    for &c in cps {
        if let Some(ch) = char::from_u32(c) {
            up |= ch.is_uppercase();
            low |= ch.is_lowercase();
        }
    }
    match (up, low) {
        (true, true) => 1,
        (true, false) => 2,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------------------
// Reorder groups

/// Script group names in root order, with the implicit groups (Han and the other
/// ideographic scripts with computed weights) after every explicit script.
fn root_group_order() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = Vec::new();
    for &(_, _, g) in data::GROUPS {
        if g != "Zzzz" && !v.contains(&g) {
            v.push(g);
        }
    }
    for g in ["Hani", "Tang", "Nshu", "Kits", "Jurc", "Seal"] {
        if !v.contains(&g) {
            v.push(g);
        }
    }
    v
}

/// The group of a root primary key (`pkey`), or `None` for the lowest and highest specials.
fn group_of(pkey: u32) -> Option<&'static str> {
    if pkey <= 0x10000 {
        return None;
    }
    if pkey >= 0xFB00_0000 {
        return match pkey >> 16 {
            0xFB00 | 0xFB01 => Some("Tang"),
            0xFB02 => Some("Nshu"),
            0xFB03 => Some("Kits"),
            0xFB04 => Some("Jurc"),
            0xFB05 => Some("Seal"),
            0xFB40..=0xFBBF => Some("Hani"),
            _ => None,
        };
    }
    let i = data::GROUPS.partition_point(|&(a, _, _)| a <= pkey);
    if i == 0 { None } else { Some(data::GROUPS[i - 1].2) }
}

const SPECIAL_GROUPS: [&str; 5] = ["space", "punct", "symbol", "currency", "digit"];

fn canonical_reorder_code(code: &str) -> String {
    let lower = code.to_ascii_lowercase();
    match lower.as_str() {
        "others" | "zzzz" => "others".into(),
        "space" | "punct" | "symbol" | "currency" | "digit" => lower,
        "hira" | "hrkt" | "kana" => "Kana".into(),
        "hans" | "hant" | "hani" | "bopo" => "Hani".into(),
        _ => {
            let mut s = String::new();
            for (i, c) in code.chars().enumerate() {
                s.push(if i == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() });
            }
            s
        }
    }
}

/// Group ranks (1-based; 0 is below every group, 255 above) for a reorder code list.
fn group_ranks(codes: &[String]) -> HashMap<&'static str, u8> {
    let order = root_group_order();
    let listed: Vec<String> = codes.iter().map(|c| canonical_reorder_code(c)).collect();
    let mut seq: Vec<&'static str> = Vec::new();
    if listed.is_empty() {
        seq = order.clone();
    } else {
        for g in SPECIAL_GROUPS {
            if !listed.iter().any(|l| l == g) {
                seq.push(g);
            }
        }
        let rest: Vec<&'static str> =
            order.iter().copied().filter(|g| !SPECIAL_GROUPS.contains(g) && !listed.iter().any(|l| l == g)).collect();
        for l in &listed {
            if l == "others" {
                seq.extend(rest.iter().copied());
            } else if let Some(g) = order.iter().find(|g| **g == l.as_str())
                && !seq.contains(g)
            {
                seq.push(g);
            }
        }
        if !listed.iter().any(|l| l == "others") {
            for g in rest {
                if !seq.contains(&g) {
                    seq.push(g);
                }
            }
        }
    }
    seq.iter().enumerate().map(|(i, g)| (*g, (i + 1).min(254) as u8)).collect()
}

// ---------------------------------------------------------------------------------------
// Symbolic positions while a tailoring is built

/// A weight at one level: a root weight (the primary key or the raw secondary/tertiary),
/// or a tailored node that sits in a gap after some root weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Pos {
    Root(u32),
    Node(u32),
}

#[derive(Clone, Copy, Debug)]
struct SymCe {
    p: Pos,
    s: Pos,
    t: Pos,
    var: bool,
    case: u8,
}

/// A gap: the tailored weights inserted after root weight `root` at `level`, within the
/// context of the higher-level positions (the primary for secondaries, primary and
/// secondary for tertiaries).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GapKey {
    level: u8,
    ctx_p: Pos,
    ctx_s: Pos,
    root: u32,
    /// The primary key whose script group tailored primaries in this gap join.
    group_pkey: u32,
}

fn root_sym(x: u64) -> SymCe {
    let (pkey, s, t, var) = unpack(x);
    SymCe { p: Pos::Root(pkey), s: Pos::Root(s), t: Pos::Root(t), var, case: root_case(t) }
}

/// A tailored string with its context and the symbolic elements it maps to.
#[derive(Clone, Debug)]
struct SymMapping {
    prefix: Vec<u32>,
    ces: Vec<SymCe>,
}

#[derive(Default)]
struct Builder {
    gaps: HashMap<GapKey, Vec<u32>>,
    node_gap: Vec<GapKey>,
    map: HashMap<Vec<u32>, Vec<SymMapping>>,
    suppressed: HashSet<u32>,
    reorder: Vec<String>,
    strength: Option<Strength>,
    case_first: Option<CaseFirst>,
    backwards: bool,
    shifted: Option<bool>,
}

impl Builder {
    fn new_node(&mut self, gap: GapKey, index: Option<usize>) -> u32 {
        let id = self.node_gap.len() as u32;
        self.node_gap.push(gap);
        let list = self.gaps.entry(gap).or_default();
        match index {
            Some(i) => list.insert(i.min(list.len()), id),
            None => list.push(id),
        }
        id
    }

    fn index_in_gap(&self, id: u32) -> usize {
        let gap = self.node_gap[id as usize];
        self.gaps[&gap].iter().rposition(|&n| n == id).unwrap_or(0)
    }

    fn group_pkey_of(&self, p: Pos) -> u32 {
        match p {
            Pos::Root(k) => k,
            Pos::Node(id) => self.node_gap[id as usize].group_pkey,
        }
    }

    fn level_pos(ce: &SymCe, level: u8) -> Pos {
        match level {
            1 => ce.p,
            2 => ce.s,
            _ => ce.t,
        }
    }

    fn context(ce: &SymCe, level: u8) -> (Pos, Pos) {
        match level {
            1 => (Pos::Root(0), Pos::Root(0)),
            2 => (ce.p, Pos::Root(0)),
            _ => (ce.p, ce.s),
        }
    }

    /// A new weight immediately after (or before) `anchor` at `level`.
    fn insert(&mut self, anchor: &SymCe, level: u8, before: bool, case: u8) -> SymCe {
        let (ctx_p, ctx_s) = Self::context(anchor, level);
        let at = Self::level_pos(anchor, level);
        let group_pkey = self.group_pkey_of(anchor.p);
        let id = match (at, before) {
            (Pos::Root(w), false) => {
                let group_pkey = if level == 1 && w == unpack(data::LAST_REGULAR).0 { HANI_MARK } else { group_pkey };
                self.new_node(GapKey { level, ctx_p, ctx_s, root: w, group_pkey }, Some(0))
            }
            (Pos::Root(w), true) => {
                self.new_node(GapKey { level, ctx_p, ctx_s, root: w.saturating_sub(1), group_pkey }, None)
            }
            (Pos::Node(n), _) => {
                let gap = self.node_gap[n as usize];
                let i = self.index_in_gap(n);
                self.new_node(gap, Some(if before { i } else { i + 1 }))
            }
        };
        let node = Pos::Node(id);
        match level {
            1 => SymCe { p: node, s: Pos::Root(COMMON_S), t: Pos::Root(COMMON_T), var: anchor.var, case },
            2 => SymCe { p: anchor.p, s: node, t: Pos::Root(COMMON_T), var: anchor.var, case },
            _ => SymCe { p: anchor.p, s: anchor.s, t: node, var: anchor.var, case },
        }
    }

    /// The current mapping of a string (tailored or root), as symbolic elements.
    fn sym_ces(&self, cps: &[u32]) -> Vec<SymCe> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < cps.len() {
            let mut best = 1;
            for len in (2..=cps.len() - i).rev() {
                let key = &cps[i..i + len];
                if self.map.get(key).is_some_and(|m| m.iter().any(|x| x.prefix.is_empty())) || root_key(key).is_some() {
                    best = len;
                    break;
                }
            }
            let key = &cps[i..i + best];
            if let Some(m) = self.map.get(key).and_then(|m| m.iter().find(|x| x.prefix.is_empty())) {
                out.extend(m.ces.iter().copied());
            } else if let Some(r) = root_key(key) {
                out.extend(r.iter().map(|&x| root_sym(x)));
            } else {
                let pk = implicit_pkey(key[0]);
                out.push(SymCe { p: Pos::Root(pk), s: Pos::Root(COMMON_S), t: Pos::Root(COMMON_T), var: false, case: 0 });
            }
            i += best;
        }
        out
    }
}

/// Marker group key for primaries tailored after `[last regular]` (they join the Han group,
/// as in ICU, so `[reorder Hani]` moves them).
const HANI_MARK: u32 = 0xFB40_0000;

fn root_key(cps: &[u32]) -> Option<&'static [u64]> {
    if cps.len() == 1 {
        root_single(cps[0])
    } else {
        let s: String = cps.iter().filter_map(|&c| char::from_u32(c)).collect();
        root_contraction(&s)
    }
}

// ---------------------------------------------------------------------------------------
// Rule parsing (UTS #35 part 5 §3)

#[derive(Debug, PartialEq)]
enum Tok {
    Reset,
    Rel(u8, bool),
    Text(Vec<u32>),
    Bracket(String),
    Bar,
    Slash,
}

fn tokenize(rules: &str) -> Vec<Tok> {
    let cs: Vec<char> = rules.chars().collect();
    let mut out = Vec::new();
    let mut text: Vec<u32> = Vec::new();
    let flush = |text: &mut Vec<u32>, out: &mut Vec<Tok>| {
        if !text.is_empty() {
            out.push(Tok::Text(std::mem::take(text)));
        }
    };
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            '&' => {
                flush(&mut text, &mut out);
                out.push(Tok::Reset);
                i += 1;
            }
            '<' | '=' => {
                flush(&mut text, &mut out);
                let mut n = 0u8;
                if c == '=' {
                    i += 1;
                } else {
                    while i < cs.len() && cs[i] == '<' {
                        n += 1;
                        i += 1;
                    }
                }
                let star = i < cs.len() && cs[i] == '*';
                if star {
                    i += 1;
                }
                out.push(Tok::Rel(n, star));
            }
            '|' => {
                flush(&mut text, &mut out);
                out.push(Tok::Bar);
                i += 1;
            }
            '/' => {
                flush(&mut text, &mut out);
                out.push(Tok::Slash);
                i += 1;
            }
            '[' => {
                flush(&mut text, &mut out);
                let mut depth = 0;
                let start = i;
                while i < cs.len() {
                    if cs[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if cs[i] == '[' {
                        depth += 1;
                    } else if cs[i] == ']' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    i += 1;
                }
                let end = i.min(cs.len());
                out.push(Tok::Bracket(cs[start + 1..end].iter().collect()));
                i = end + 1;
            }
            '\'' => {
                i += 1;
                if i < cs.len() && cs[i] == '\'' {
                    text.push('\'' as u32);
                    i += 1;
                    continue;
                }
                while i < cs.len() && cs[i] != '\'' {
                    if cs[i] == '\\' {
                        let (cp, n) = escape(&cs[i..]);
                        text.push(cp);
                        i += n;
                    } else {
                        text.push(cs[i] as u32);
                        i += 1;
                    }
                }
                i += 1;
            }
            '\\' => {
                let (cp, n) = escape(&cs[i..]);
                text.push(cp);
                i += n;
            }
            c if c.is_whitespace() => {
                flush(&mut text, &mut out);
                i += 1;
            }
            _ => {
                text.push(c as u32);
                i += 1;
            }
        }
    }
    flush(&mut text, &mut out);
    out
}

/// Decodes a backslash escape at the start of `cs`: `\uXXXX`, `\UXXXXXXXX`, `\x{...}` or a
/// quoted character. Returns the code point and the characters consumed.
fn escape(cs: &[char]) -> (u32, usize) {
    let hex = |s: &[char]| u32::from_str_radix(&s.iter().collect::<String>(), 16).ok();
    match cs.get(1) {
        Some('u') if cs.len() >= 6 && cs[2] != '{' => match hex(&cs[2..6]) {
            Some(v) => (v, 6),
            None => ('u' as u32, 2),
        },
        Some('u') if cs.get(2) == Some(&'{') => {
            let end = cs.iter().position(|&c| c == '}').unwrap_or(cs.len() - 1);
            (hex(&cs[3..end]).unwrap_or(0xFFFD), end + 1)
        }
        Some('U') if cs.len() >= 10 => match hex(&cs[2..10]) {
            Some(v) => (v, 10),
            None => ('U' as u32, 2),
        },
        Some('x') if cs.get(2) == Some(&'{') => {
            let end = cs.iter().position(|&c| c == '}').unwrap_or(cs.len() - 1);
            (hex(&cs[3..end]).unwrap_or(0xFFFD), end + 1)
        }
        Some(&c) => (c as u32, 2),
        None => ('\\' as u32, 1),
    }
}

/// A small UnicodeSet: `[a-z ä \u0300-\u036F]` and similar lists, for suppressContractions.
fn parse_set(body: &str) -> Vec<(u32, u32)> {
    let inner = body.trim().trim_start_matches('[').trim_end_matches(']');
    let cs: Vec<char> = inner.chars().collect();
    let mut items: Vec<u32> = Vec::new();
    let mut out = Vec::new();
    let mut i = 0;
    let mut range = false;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() || c == '[' || c == ']' {
            i += 1;
            continue;
        }
        if c == '-' && !items.is_empty() {
            range = true;
            i += 1;
            continue;
        }
        let (cp, n) = if c == '\\' { escape(&cs[i..]) } else { (c as u32, 1) };
        i += n;
        if range {
            let a = items.pop().unwrap_or(cp);
            out.push((a, cp));
            range = false;
        } else {
            items.push(cp);
        }
    }
    out.extend(items.into_iter().map(|c| (c, c)));
    out
}

fn special_reset(name: &str) -> Option<SymCe> {
    let x = match name {
        "first tertiary ignorable" | "last tertiary ignorable" | "first secondary ignorable" => 0,
        "last secondary ignorable" => data::LAST_SECONDARY_IGNORABLE,
        "first primary ignorable" => data::FIRST_PRIMARY_IGNORABLE,
        "last primary ignorable" => data::LAST_PRIMARY_IGNORABLE,
        "first variable" => data::FIRST_VARIABLE,
        "last variable" => data::LAST_VARIABLE,
        "first regular" => data::FIRST_REGULAR,
        "last regular" => data::LAST_REGULAR,
        "first implicit" => (0xFB40_8000u64 << 32) | (0x20 << 16) | (0x02 << 8),
        "last implicit" | "first trailing" => (0xFFFD_0000u64 << 32) | (0x20 << 16) | (0x02 << 8),
        "last trailing" => (0xFFFE_0000u64 << 32) | (0x20 << 16) | (0x02 << 8),
        _ => return None,
    };
    Some(root_sym(x))
}

fn nfd_cps(cps: &[u32]) -> Vec<u32> {
    let s: String = cps.iter().filter_map(|&c| char::from_u32(c)).collect();
    normalize(&s, Form::Nfd).chars().map(|c| c as u32).collect()
}

impl Builder {
    fn apply_rules(&mut self, rules: &str, depth: u32) {
        let toks = tokenize(rules);
        let mut cur: Option<SymCe> = None;
        let mut cur_prefix_ces: Vec<SymCe> = Vec::new();
        let mut before: Option<u8> = None;
        let mut i = 0;
        while i < toks.len() {
            match &toks[i] {
                Tok::Bracket(b) => {
                    self.option(b, depth);
                    i += 1;
                }
                Tok::Reset => {
                    i += 1;
                    before = None;
                    if let Some(Tok::Bracket(b)) = toks.get(i)
                        && let Some(rest) = b.strip_prefix("before ")
                    {
                        before = rest.trim().parse().ok();
                        i += 1;
                    }
                    let ces = match toks.get(i) {
                        Some(Tok::Bracket(b)) => special_reset(b.trim()).map(|c| vec![c]).unwrap_or_default(),
                        Some(Tok::Text(t)) => self.sym_ces(&nfd_cps(t)),
                        _ => Vec::new(),
                    };
                    i += 1;
                    let (last, init) = match ces.split_last() {
                        Some((l, init)) => (*l, init.to_vec()),
                        None => (root_sym(0), Vec::new()),
                    };
                    cur = Some(last);
                    cur_prefix_ces = init;
                }
                Tok::Rel(n, star) => {
                    let (n, star) = (*n, *star);
                    i += 1;
                    let Some(Tok::Text(text)) = toks.get(i) else {
                        i += 1;
                        continue;
                    };
                    i += 1;
                    let mut items: Vec<Vec<u32>> = Vec::new();
                    if star {
                        let mut k = 0;
                        while k < text.len() {
                            if text[k] == '-' as u32 && k > 0 && k + 1 < text.len() {
                                let (a, b) = (text[k - 1], text[k + 1]);
                                for c in a + 1..=b {
                                    items.push(vec![c]);
                                }
                                k += 2;
                                continue;
                            }
                            items.push(vec![text[k]]);
                            k += 1;
                        }
                    } else {
                        items.push(text.clone());
                    }
                    let mut prefix: Vec<u32> = Vec::new();
                    let mut extension: Vec<u32> = Vec::new();
                    if !star {
                        if let Some(Tok::Bar) = toks.get(i)
                            && let Some(Tok::Text(t)) = toks.get(i + 1)
                        {
                            prefix = std::mem::take(&mut items[0]);
                            items[0] = t.clone();
                            i += 2;
                        }
                        if let Some(Tok::Slash) = toks.get(i)
                            && let Some(Tok::Text(t)) = toks.get(i + 1)
                        {
                            extension = t.clone();
                            i += 2;
                        }
                    }
                    let Some(anchor) = cur else { continue };
                    let mut anchor = anchor;
                    for item in items {
                        let item = nfd_cps(&item);
                        let case = string_case(&item);
                        let new_ce = if n == 0 || n >= 4 {
                            SymCe { case: anchor.case, ..anchor }
                        } else {
                            let b = before.take().is_some();
                            self.insert(&anchor, n, b, case)
                        };
                        let mut ces = cur_prefix_ces.clone();
                        ces.push(new_ce);
                        if !extension.is_empty() {
                            ces.extend(self.sym_ces(&nfd_cps(&extension)));
                        }
                        let nfd_prefix = nfd_cps(&prefix);
                        let entry = self.map.entry(item).or_default();
                        entry.retain(|m| m.prefix != nfd_prefix);
                        entry.push(SymMapping { prefix: nfd_prefix, ces });
                        anchor = new_ce;
                    }
                    cur = Some(anchor);
                }
                _ => i += 1,
            }
        }
    }

    fn option(&mut self, b: &str, depth: u32) {
        let b = b.trim();
        let (key, val) = b.split_once(' ').map(|(k, v)| (k, v.trim())).unwrap_or((b, ""));
        match key {
            "import" if depth < 8 => {
                let (lang, ty) = match val.split_once("-u-co-") {
                    Some((l, t)) => (l.to_string(), bcp47_to_type(t).to_string()),
                    None => (val.to_string(), "standard".to_string()),
                };
                let lang = if lang == "root" { "und".to_string() } else { lang };
                if let Some(rules) = find_rules(&lang, &ty) {
                    self.apply_rules(rules, depth + 1);
                }
            }
            "reorder" => self.reorder = val.split_whitespace().map(str::to_string).collect(),
            "strength" => {
                self.strength = match val {
                    "1" | "primary" => Some(Strength::Primary),
                    "2" | "secondary" => Some(Strength::Secondary),
                    _ => Some(Strength::Tertiary),
                }
            }
            "caseFirst" => {
                self.case_first = Some(match val {
                    "upper" => CaseFirst::Upper,
                    "lower" => CaseFirst::Lower,
                    _ => CaseFirst::Off,
                })
            }
            "backwards" => self.backwards = val == "2",
            "alternate" => self.shifted = Some(val == "shifted"),
            "suppressContractions" => {
                for (a, b) in parse_set(val) {
                    for c in a..=b.min(a + 0x10000) {
                        self.suppressed.insert(c);
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------------------
// Tailorings

/// Tailored mappings: a string's elements, each under the prefix context it needs (an empty
/// prefix for none).
type ContextMap = HashMap<Vec<u32>, Vec<(Vec<u32>, Vec<Ce>)>>;

/// A built collation: tailored mappings with final weights, the group ranks and the
/// tailoring's own settings.
pub struct Tailoring {
    map: ContextMap,
    prefixes: HashSet<Vec<u32>>,
    /// Code points that start a contraction (root or tailored).
    starts: CpSet,
    /// Code points that have a tailored mapping of their own.
    singles: CpSet,
    /// Reorder rank by the top 16 bits of a root primary key (below the implicit range).
    rank_table: Vec<u8>,
    /// Whether some tailored mapping needs preceding context (`x|y`).
    has_context: bool,
    suppressed: HashSet<u32>,
    ranks: HashMap<&'static str, u8>,
    pub strength: Strength,
    pub case_first: CaseFirst,
    pub backwards: bool,
    pub shifted: bool,
    digit_pkeys: [u32; 10],
}

fn bcp47_to_type(t: &str) -> &str {
    match t {
        "phonebk" => "phonebook",
        "trad" => "traditional",
        "dict" => "dictionary",
        "gb2312" => "gb2312han",
        "big5han" => "big5han",
        _ => t,
    }
}

fn type_to_bcp47(t: &str) -> &str {
    match t {
        "phonebook" => "phonebk",
        "traditional" => "trad",
        "dictionary" => "dict",
        "gb2312han" => "gb2312",
        _ => t,
    }
}

fn find_rules(lang: &str, ty: &str) -> Option<&'static str> {
    data::TAILORINGS.iter().find(|(l, t, _)| *l == lang && *t == ty).map(|(_, _, r)| *r)
}

/// The data locales to look a collation up in, most specific first (`zh-TW` →
/// `zh-Hant-TW`, `zh-Hant`, `zh`), ending with the root locale `und`.
fn locale_chain(locale: &str) -> Vec<String> {
    let base: String = locale.split("-u-").next().unwrap_or(locale).split("-x-").next().unwrap_or(locale).to_string();
    let mut out: Vec<String> = Vec::new();
    let push_chain = |tag: &str, out: &mut Vec<String>| {
        let mut parts: Vec<&str> = tag.split('-').collect();
        while !parts.is_empty() {
            let t = parts.join("-");
            if !out.contains(&t) {
                out.push(t);
            }
            parts.pop();
        }
    };
    push_chain(&base, &mut out);
    // CLDR parent locales for collation (Norwegian Bokmål and Nynorsk share `no`).
    let lang = base.split('-').next().unwrap_or("");
    if matches!(lang, "nb" | "nn") {
        let pos = out.len();
        out.insert(pos, "no".into());
    }
    let max = super::locale_id::add_likely_subtags(&base);
    let mut mparts: Vec<&str> = max.split('-').collect();
    // The default script of a language has no separate data (sr-Cyrl is sr).
    if mparts.len() >= 2 {
        let lang_script = format!("{}-{}", mparts[0], mparts[1]);
        if find_any(&lang_script) {
            let pos = out.iter().position(|t| !t.contains('-')).unwrap_or(out.len());
            out.insert(pos, lang_script);
        }
        mparts.truncate(1);
    }
    out.push("und".into());
    out.retain(|t| t == "und" || find_any(t));
    out
}

fn find_any(lang: &str) -> bool {
    data::TAILORINGS.iter().any(|(l, _, _)| *l == lang) || data::DEFAULT_TYPES.iter().any(|(l, _)| *l == lang)
}

/// The collation types (BCP 47 `co` values) a locale supports, besides the default.
pub fn collation_types(locale: &str) -> Vec<String> {
    let mut out = Vec::new();
    for l in locale_chain(locale) {
        for (tl, t, _) in data::TAILORINGS {
            if *tl == l && BCP47_TYPES.contains(&type_to_bcp47(t)) {
                let b = type_to_bcp47(t).to_string();
                if !out.contains(&b) {
                    out.push(b);
                }
            }
        }
    }
    out
}

/// The `co` values that have a BCP 47 name (CLDR `bcp47/collation.xml`); other CLDR
/// types such as Czech `digits-after` can't be requested through a locale or option.
const BCP47_TYPES: &[&str] =
    &["big5han", "compat", "dict", "direct", "ducet", "emoji", "eor", "gb2312", "phonebk", "phonetic", "pinyin", "reformed", "searchjl", "stroke", "trad", "unihan", "zhuyin"];

/// The locales that have collation data of their own, as BCP 47 tags.
pub fn data_locales() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (l, _, _) in data::TAILORINGS {
        if *l != "und" && !out.iter().any(|o| o == l) {
            out.push((*l).to_string());
        }
    }
    // Regions whose likely script has its own collation (CLDR's zh-Hant-HK and zh-Hant-MO).
    for extra in ["zh-HK", "zh-MO", "zh-TW", "zh-CN", "zh-SG"] {
        if !out.iter().any(|o| o == extra) {
            out.push(extra.to_string());
        }
    }
    out
}

/// Every collation type of every locale (for `Intl.supportedValuesOf`).
pub fn all_collation_types() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, t, _) in data::TAILORINGS {
        if BCP47_TYPES.contains(&type_to_bcp47(t)) {
            let b = type_to_bcp47(t).to_string();
            if !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out.sort();
    out
}

/// The rules for a locale and requested type: `co` (a BCP 47 type) if the locale has it,
/// else the locale's default; `search` usage prefers the search tailoring.
fn resolve_rules(locale: &str, co: Option<&str>, search: bool) -> (String, &'static str) {
    let chain = locale_chain(locale);
    let find = |ty: &str| chain.iter().find_map(|l| find_rules(l, ty).map(|r| (format!("{l}/{ty}"), r)));
    if search && let Some(found) = find("search") {
        return found;
    }
    if let Some(w) = co.map(bcp47_to_type)
        && let Some(found) = find(w)
    {
        return found;
    }
    // The default type comes from the most specific locale that names one (zh-Hant: stroke).
    let default =
        chain.iter().find_map(|l| data::DEFAULT_TYPES.iter().find(|(dl, _)| dl == l).map(|(_, t)| *t)).unwrap_or("standard");
    find(default).or_else(|| find("standard")).unwrap_or_else(|| ("und/standard".into(), ""))
}

/// Prepared collators by id, and their ids by configuration key.
type Prepared = (Vec<(Rc<Tailoring>, Params)>, HashMap<String, usize>);

thread_local! {
    /// Collators prepared by `prepare`, deduplicated by their configuration.
    static PREPARED: RefCell<Prepared> = RefCell::new((Vec::new(), HashMap::new()));
}

/// Registers a collator configuration and returns its handle for `compare_prepared`. Equal
/// configurations share a handle, so the registry grows only with distinct configurations.
pub fn prepare(locale: &str, co: Option<&str>, search: bool, params: Params) -> usize {
    let key = format!("{locale}\u{0}{co:?}\u{0}{search}\u{0}{params:?}");
    if let Some(id) = PREPARED.with(|p| p.borrow().1.get(&key).copied()) {
        return id;
    }
    let t = tailoring(locale, co, search);
    PREPARED.with(|p| {
        let mut p = p.borrow_mut();
        let id = p.0.len();
        p.0.push((t, params));
        p.1.insert(key, id);
        id
    })
}

/// The tailoring and parameters registered under a handle.
pub fn prepared(id: usize) -> Option<(Rc<Tailoring>, Params)> {
    PREPARED.with(|p| p.borrow().0.get(id).map(|(t, params)| (t.clone(), *params)))
}

/// Compares under a configuration registered with `prepare`.
pub fn compare_prepared(id: usize, a: &str, b: &str) -> Option<Ordering> {
    let (t, params) = PREPARED.with(|p| p.borrow().0.get(id).map(|(t, params)| (t.clone(), *params)))?;
    Some(compare(&t, &params, a, b))
}

/// The tailoring for a locale and options, built once per thread and cached.
pub fn tailoring(locale: &str, co: Option<&str>, search: bool) -> Rc<Tailoring> {
    let (key, rules) = resolve_rules(locale, co, search);
    let cache_key = (key, String::new());
    if let Some(t) = TAILORINGS.with(|c| c.borrow().get(&cache_key).cloned()) {
        return t;
    }
    let t = Rc::new(build(rules));
    TAILORINGS.with(|c| c.borrow_mut().insert(cache_key, t.clone()));
    t
}

/// The locale's own collation defaults: (caseFirst, ignorePunctuation). Read from the rule
/// settings alone, so asking costs no tailoring build (every Intl.Collator construction asks).
pub fn locale_defaults(locale: &str, co: Option<&str>) -> (CaseFirst, bool) {
    thread_local! {
        static DEFAULTS: RefCell<HashMap<String, (CaseFirst, bool)>> = RefCell::new(HashMap::new());
    }
    let (key, rules) = resolve_rules(locale, co, false);
    if let Some(d) = DEFAULTS.with(|c| c.borrow().get(&key).copied()) {
        return d;
    }
    let mut case_first = None;
    let mut shifted = None;
    rule_settings(rules, 0, &mut case_first, &mut shifted);
    let d = (case_first.unwrap_or(CaseFirst::Off), shifted.unwrap_or(false));
    DEFAULTS.with(|c| c.borrow_mut().insert(key, d));
    d
}

/// The `[caseFirst]` and `[alternate]` settings of `rules` and the rules they import, in
/// the order the builder applies them (a later setting wins).
fn rule_settings(rules: &str, depth: u32, case_first: &mut Option<CaseFirst>, shifted: &mut Option<bool>) {
    if !rules.contains('[') {
        return;
    }
    for tok in tokenize(rules) {
        let Tok::Bracket(b) = tok else { continue };
        let b = b.trim();
        let (key, val) = b.split_once(' ').map(|(k, v)| (k, v.trim())).unwrap_or((b, ""));
        match key {
            "import" if depth < 8 => {
                let (lang, ty) = match val.split_once("-u-co-") {
                    Some((l, t)) => (l, bcp47_to_type(t)),
                    None => (val, "standard"),
                };
                let lang = if lang == "root" { "und" } else { lang };
                if let Some(r) = find_rules(lang, ty) {
                    rule_settings(r, depth + 1, case_first, shifted);
                }
            }
            "caseFirst" => {
                *case_first = Some(match val {
                    "upper" => CaseFirst::Upper,
                    "lower" => CaseFirst::Lower,
                    _ => CaseFirst::Off,
                })
            }
            "alternate" => *shifted = Some(val == "shifted"),
            _ => {}
        }
    }
}

fn build(rules: &str) -> Tailoring {
    let mut b = Builder::default();
    b.apply_rules(rules, 0);
    let ranks = group_ranks(&b.reorder);
    let rank_of = |pkey: u32| -> u8 {
        if pkey == 0 {
            return 0;
        }
        if pkey >= 0xFFFD_0000 {
            return 255;
        }
        match group_of(pkey) {
            Some(g) => ranks.get(g).copied().unwrap_or(253),
            None if pkey <= 0x10000 => 0,
            None => 254,
        }
    };
    // Final indices of every node.
    let mut index = vec![0u32; b.node_gap.len()];
    for list in b.gaps.values() {
        for (i, &id) in list.iter().enumerate() {
            index[id as usize] = (i as u32 + 1).min(0xFFFF);
        }
    }
    let weight = |pos: Pos, level: u8| -> u64 {
        match pos {
            Pos::Root(w) if level == 1 => u64::from(w) << 16,
            Pos::Root(w) => u64::from(w) << 16,
            Pos::Node(id) => {
                let gap = b.node_gap[id as usize];
                (u64::from(gap.root) << 16) | u64::from(index[id as usize])
            }
        }
    };
    let finish = |c: &SymCe| -> Ce {
        let p = weight(c.p, 1);
        let p = if p == 0 {
            0
        } else {
            let gp = match c.p {
                Pos::Root(k) => k,
                Pos::Node(id) => b.node_gap[id as usize].group_pkey,
            };
            (u64::from(rank_of(gp)) << 56) | p
        };
        Ce { p, s: weight(c.s, 2) as u32, t: weight(c.t, 3) as u32, var: c.var, case: c.case }
    };
    let mut map: ContextMap = HashMap::new();
    let mut prefixes = HashSet::new();
    for (k, ms) in &b.map {
        for n in 1..k.len() {
            prefixes.insert(k[..n].to_vec());
        }
        map.insert(k.clone(), ms.iter().map(|m| (m.prefix.clone(), m.ces.iter().map(&finish).collect())).collect());
    }
    let mut start_list: Vec<u32> = ROOT_STARTS.with(|r| r.iter().copied().filter(|c| !b.suppressed.contains(c)).collect());
    let mut single_list: Vec<u32> = Vec::new();
    let mut has_context = false;
    for (k, ms) in &b.map {
        if k.len() > 1 {
            start_list.push(k[0]);
        } else {
            single_list.push(k[0]);
        }
        has_context |= ms.iter().any(|m| !m.prefix.is_empty());
    }
    let starts = CpSet::from_iter(start_list);
    let singles = CpSet::from_iter(single_list);
    let group_rank: Vec<u8> = data::GROUPS.iter().map(|&(_, _, g)| ranks.get(g).copied().unwrap_or(253)).collect();
    let rank_table: Vec<u8> = (0..0xFB00u32)
        .map(|hi| {
            let pkey = hi << 16;
            if pkey <= 0x10000 {
                return 0;
            }
            let i = data::GROUPS.partition_point(|&(a, _, _)| a <= pkey);
            if i == 0 { 0 } else { group_rank[i - 1] }
        })
        .collect();
    let mut digit_pkeys = [0u32; 10];
    for (d, slot) in digit_pkeys.iter_mut().enumerate() {
        *slot = root_single(0x30 + d as u32).map(|r| unpack(r[0]).0).unwrap_or(0);
    }
    Tailoring {
        map,
        prefixes,
        starts,
        singles,
        rank_table,
        has_context,
        suppressed: b.suppressed,
        ranks,
        strength: b.strength.unwrap_or(Strength::Tertiary),
        case_first: b.case_first.unwrap_or(CaseFirst::Off),
        backwards: b.backwards,
        shifted: b.shifted.unwrap_or(false),
        digit_pkeys,
    }
}

// ---------------------------------------------------------------------------------------
// Collation elements of a string

impl Tailoring {
    fn rank(&self, pkey: u32) -> u8 {
        if pkey <= 0x10000 {
            return 0;
        }
        if pkey >= 0xFFFD_0000 {
            return 255;
        }
        if pkey < 0xFB00_0000 {
            return self.rank_table[(pkey >> 16) as usize];
        }
        match group_of(pkey) {
            Some(g) => self.ranks.get(g).copied().unwrap_or(253),
            None => 254,
        }
    }

    fn root_ce(&self, x: u64) -> Ce {
        let (pkey, s, t, var) = unpack(x);
        let p = if pkey == 0 { 0 } else { (u64::from(self.rank(pkey)) << 56) | (u64::from(pkey) << 16) };
        Ce { p, s: s << 16, t: t << 16, var, case: root_case(t) }
    }

    fn is_prefix(&self, key: &[u32]) -> bool {
        if self.prefixes.contains(key) {
            return true;
        }
        if self.suppressed.contains(&key[0]) {
            return false;
        }
        ROOT_PREFIXES.with(|p| p.contains(key))
    }

    fn is_mapping(&self, key: &[u32]) -> bool {
        if self.map.contains_key(key) {
            return true;
        }
        key.len() > 1 && !self.suppressed.contains(&key[0]) && root_key(key).is_some()
    }

    fn push_mapping(&self, key: &[u32], before: &[u32], out: &mut Vec<Ce>) {
        if let Some(ms) = self.map.get(key) {
            let mut best: Option<&(Vec<u32>, Vec<Ce>)> = None;
            for m in ms {
                if (m.0.is_empty() || before.ends_with(&m.0)) && best.is_none_or(|b| m.0.len() > b.0.len()) {
                    best = Some(m);
                }
            }
            if let Some(m) = best {
                out.extend(m.1.iter().copied());
                return;
            }
        }
        if let Some(r) = root_key(key) {
            out.extend(r.iter().map(|&x| self.root_ce(x)));
            return;
        }
        // Not in any table: implicit weight for each code point.
        for &cp in key {
            let pk = implicit_pkey(cp);
            out.push(Ce {
                p: (u64::from(self.rank(pk)) << 56) | (u64::from(pk) << 16),
                s: COMMON_S << 16,
                t: COMMON_T << 16,
                var: false,
                case: 0,
            });
        }
    }

    fn digit_value(&self, cp: u32) -> Option<u8> {
        if self.singles.contains(cp) {
            return None;
        }
        let r = root_single(cp)?;
        if r.len() != 1 {
            return None;
        }
        let pk = unpack(r[0]).0;
        self.digit_pkeys.iter().position(|&d| d == pk).map(|d| d as u8)
    }

    /// The collation elements of `s`.
    pub fn elements(&self, s: &str, numeric: bool) -> Vec<Ce> {
        let mut cps = Vec::with_capacity(s.len());
        nfd_code_points(s, &mut cps);
        let mut out = Vec::with_capacity(cps.len());
        self.elements_of(&mut cps, 0, numeric, &mut out);
        out
    }

    /// Appends the collation elements of `cps[from..]` to `out`; `cps[..from]` is context
    /// for prefix mappings. Discontiguous matches remove the code points they consume.
    fn elements_of(&self, cps: &mut Vec<u32>, from: usize, numeric: bool, out: &mut Vec<Ce>) {
        let mut i = from;
        while i < cps.len() {
            i = self.next_unit(cps, i, numeric, out);
        }
    }

    /// Appends the elements of the collation unit at `cps[i]` (a code point, contraction or
    /// digit run) and returns where the next unit starts.
    fn next_unit(&self, cps: &mut Vec<u32>, i: usize, numeric: bool, out: &mut Vec<Ce>) -> usize {
        {
            let c = cps[i];
            if numeric && let Some(first) = self.digit_value(c) {
                return self.push_number(cps, i, first, out);
            }
            if !self.starts.contains(c) {
                // No contraction starts here: one code point, one mapping.
                if self.singles.contains(c) {
                    self.push_mapping(&cps[i..=i], &cps[..i], out);
                } else if let Some(r) = root_single(c) {
                    out.extend(r.iter().map(|&x| self.root_ce(x)));
                } else {
                    self.push_mapping(&cps[i..=i], &[], out);
                }
                return i + 1;
            }
            // Longest contiguous match.
            let mut len = 1;
            let mut k = i + 1;
            while k < cps.len() && self.is_prefix(&cps[i..k]) {
                k += 1;
                if self.is_mapping(&cps[i..k]) {
                    len = k - i;
                }
            }
            let mut key: Vec<u32> = cps[i..i + len].to_vec();
            // Discontiguous matching: unblocked non-starters that extend the match.
            let mut j = i + len;
            let mut last_ccc = 0u8;
            while j < cps.len() {
                let cc = ccc(cps[j]);
                if cc == 0 {
                    break;
                }
                if last_ccc < cc {
                    key.push(cps[j]);
                    if self.is_mapping(&key) {
                        cps.remove(j);
                        continue;
                    }
                    key.pop();
                }
                last_ccc = cc;
                j += 1;
            }
            self.push_mapping(&key, &cps[..i], out);
            i + len
        }
    }

    /// A run of digits under numeric ordering: a length element (so longer numbers sort
    /// after shorter ones) and the digits without leading zeros.
    fn push_number(&self, cps: &[u32], i: usize, first: u8, out: &mut Vec<Ce>) -> usize {
        let mut digits = vec![(first, cps[i])];
        let mut j = i + 1;
        while j < cps.len()
            && let Some(d) = self.digit_value(cps[j])
        {
            digits.push((d, cps[j]));
            j += 1;
        }
        let lead = digits.iter().position(|&(d, _)| d != 0).unwrap_or(digits.len() - 1);
        let sig = &digits[lead..];
        let zero = self.digit_pkeys[0];
        out.push(Ce {
            p: (u64::from(self.rank(zero)) << 56) | (u64::from(zero) << 16) | (sig.len().min(0xFFFE) as u64 + 1),
            s: COMMON_S << 16,
            t: COMMON_T << 16,
            var: false,
            case: 0,
        });
        for &(_, cp) in sig {
            if let Some(r) = root_single(cp) {
                out.extend(r.iter().map(|&x| self.root_ce(x)));
            }
        }
        j
    }

    /// Whether `cps[at]` begins a unit that collates the same whatever precedes it: a
    /// starter that continues no contraction, takes no prefix context and is no digit.
    fn safe_boundary(&self, cps: &[u32], at: usize, numeric: bool) -> bool {
        if at == 0 {
            return true;
        }
        let prev = cps[at - 1];
        if self.starts.contains(prev) || self.has_context || (numeric && self.digit_value(prev).is_some()) {
            return false;
        }
        match cps.get(at) {
            Some(&c) => ccc(c) == 0 && !(numeric && self.digit_value(c).is_some()),
            None => true,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Comparison

/// Scratch space for `compare`: both strings' code points and collation elements.
type Buffers = (Vec<u32>, Vec<u32>, Vec<Ce>, Vec<Ce>);

thread_local! {
    static BUFFERS: RefCell<Buffers> = const { RefCell::new((Vec::new(), Vec::new(), Vec::new(), Vec::new())) };
}

/// Compares two strings under a tailoring and parameters (UCA §7 sort-key comparison,
/// done level by level without building keys). An identical prefix is skipped first, up to
/// a boundary where both strings' elements start fresh, as ICU does.
pub fn compare(t: &Tailoring, params: &Params, a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    BUFFERS.with(|cell| {
        let mut bufs = cell.borrow_mut();
        let (ca, cb, ea, eb) = &mut *bufs;
        ca.clear();
        cb.clear();
        ea.clear();
        eb.clear();
        nfd_code_points(a, ca);
        nfd_code_points(b, cb);
        let mut start = 0;
        // With backwards secondaries a shared prefix becomes a shared suffix, which does not
        // cancel out; with shifted alternates an ignorable's fate depends on what precedes it.
        if !t.backwards && !params.shifted {
            start = ca.iter().zip(cb.iter()).take_while(|(x, y)| x == y).count();
            while start > 0
                && !(t.safe_boundary(ca, start, params.numeric) && t.safe_boundary(cb, start, params.numeric))
            {
                start -= 1;
            }
        }
        if start == ca.len() && start == cb.len() {
            return Ordering::Equal;
        }
        if !params.shifted
            && let Some(o) = primary_difference(t, params.numeric, ca, cb, start, ea, eb)
        {
            return o;
        }
        if params.shifted {
            t.elements_of(ca, start, params.numeric, ea);
            t.elements_of(cb, start, params.numeric, eb);
            shift(ea);
            shift(eb);
        }
        compare_elements(t, params, ea, eb)
    })
}

/// Generates both strings' elements unit by unit and stops at the first primary that
/// differs, which settles most comparisons after a few code points. When the primaries are
/// equal it returns `None` with both element lists complete.
fn primary_difference(
    t: &Tailoring,
    numeric: bool,
    ca: &mut Vec<u32>,
    cb: &mut Vec<u32>,
    start: usize,
    ea: &mut Vec<Ce>,
    eb: &mut Vec<Ce>,
) -> Option<Ordering> {
    let (mut ia, mut ib) = (start, start);
    let (mut pa, mut pb) = (0usize, 0usize);
    loop {
        // The next primary of each side, generating units as needed.
        let next = |cps: &mut Vec<u32>, i: &mut usize, e: &mut Vec<Ce>, p: &mut usize| -> Option<u64> {
            loop {
                while *p < e.len() {
                    let c = e[*p];
                    *p += 1;
                    if c.p != 0 {
                        return Some(c.p);
                    }
                }
                if *i >= cps.len() {
                    return None;
                }
                *i = t.next_unit(cps, *i, numeric, e);
            }
        };
        let x = next(ca, &mut ia, ea, &mut pa);
        let y = next(cb, &mut ib, eb, &mut pb);
        match (x, y) {
            (None, None) => return None,
            (x, y) if x != y => return Some(x.cmp(&y)),
            _ => {}
        }
    }
}

/// Alternate=shifted (UCA §4): variable elements and the ignorables that follow them carry
/// no weight at levels 1–3.
fn shift(ces: &mut [Ce]) {
    let mut after_variable = false;
    for c in ces.iter_mut() {
        if c.var && c.p != 0 {
            after_variable = true;
            *c = Ce { p: 0, s: 0, t: 0, var: false, case: 0 };
        } else if c.p == 0 {
            if after_variable {
                *c = Ce { p: 0, s: 0, t: 0, var: false, case: 0 };
            }
        } else {
            after_variable = false;
        }
    }
}

fn tertiary_key(c: &Ce, case_first: CaseFirst) -> u64 {
    let rank = match case_first {
        CaseFirst::Off => 0,
        CaseFirst::Upper => 2 - u64::from(c.case),
        CaseFirst::Lower => u64::from(c.case),
    };
    (rank << 32) | u64::from(c.t)
}

fn primaries(v: &[Ce]) -> impl Iterator<Item = u64> + '_ {
    v.iter().filter(|c| c.p != 0).map(|c| c.p)
}

fn secondaries(v: &[Ce]) -> impl DoubleEndedIterator<Item = u32> + '_ {
    v.iter().filter(|c| c.s != 0).map(|c| c.s)
}

fn cases(v: &[Ce], upper_first: bool) -> impl Iterator<Item = u8> + '_ {
    v.iter().filter(|c| c.p != 0).map(move |c| if upper_first { 2 - c.case } else { c.case })
}

fn tertiaries(v: &[Ce], cf: CaseFirst) -> impl Iterator<Item = u64> + '_ {
    v.iter().filter(|c| c.t != 0).map(move |c| tertiary_key(c, cf))
}

/// Compares the weights of two element lists level by level.
pub fn compare_elements(t: &Tailoring, params: &Params, a: &[Ce], b: &[Ce]) -> Ordering {
    let o = primaries(a).cmp(primaries(b));
    if o != Ordering::Equal {
        return o;
    }
    if params.strength >= Strength::Secondary {
        let o = if t.backwards {
            secondaries(a).rev().cmp(secondaries(b).rev())
        } else {
            secondaries(a).cmp(secondaries(b))
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    if params.case_level {
        let upper_first = params.case_first == CaseFirst::Upper;
        let o = cases(a, upper_first).cmp(cases(b, upper_first));
        if o != Ordering::Equal {
            return o;
        }
    }
    if params.strength >= Strength::Tertiary {
        let cf = params.case_first;
        let o = tertiaries(a, cf).cmp(tertiaries(b, cf));
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmp(locale: &str, a: &str, b: &str) -> Ordering {
        let t = tailoring(locale, None, false);
        let p = Params { strength: t.strength, case_level: false, case_first: t.case_first, shifted: t.shifted, numeric: false };
        compare(&t, &p, a, b)
    }

    fn sorted(locale: &str, words: &[&str]) -> String {
        let mut v: Vec<&str> = words.to_vec();
        v.sort_by(|a, b| cmp(locale, a, b));
        v.join(" ")
    }

    #[test]
    fn root_order_matches_icu() {
        let words = ["b", "A", "a", "B", "á", "Á", "ä", "ab", "aB", "Ab", "1", "10", "2", "!", "-", " ", "€", "$", "α", "я", "中", "あ", "ア", "z"];
        assert_eq!(sorted("en", &words), "  - ! $ € 1 10 2 a A á Á ä ab aB Ab b B z α я あ ア 中");
    }

    #[test]
    fn canonically_equivalent_strings_are_equal() {
        assert_eq!(cmp("en", "o\u{308}", "\u{f6}"), Ordering::Equal);
        assert_eq!(cmp("en", "\u{1e69}", "s\u{323}\u{307}"), Ordering::Equal);
    }

    #[test]
    fn tailorings_reorder_letters() {
        assert_eq!(sorted("sv", &["z", "ä", "å", "ö", "a", "o"]), "a o z å ä ö");
        assert_eq!(sorted("es", &["n", "ñ", "o", "ch", "cz"]), "ch cz n ñ o");
        assert_eq!(sorted("da", &["a", "A", "b", "B", "å", "æ", "aa"]), "A a B b æ å aa");
        assert_eq!(sorted("ru", &["b", "я", "a", "а", "1"]), "1 а я a b");
        assert_eq!(sorted("zh", &["中", "国", "人", "阿", "a", "b"]), "阿 国 人 中 a b");
    }

    #[test]
    fn french_canadian_sorts_accents_backwards() {
        assert_eq!(sorted("fr-CA", &["cote", "côte", "coté", "côté"]), "cote côte coté côté");
        assert_eq!(sorted("fr", &["cote", "côte", "coté", "côté"]), "cote coté côte côté");
    }

    #[test]
    fn numeric_ignores_leading_zeros() {
        let t = tailoring("en", None, false);
        let p = Params { strength: Strength::Tertiary, case_level: false, case_first: CaseFirst::Off, shifted: false, numeric: true };
        let mut v = ["a10", "a2", "a1", "a01", "a002"];
        v.sort_by(|a, b| compare(&t, &p, a, b));
        assert_eq!(v.join(" "), "a1 a01 a2 a002 a10");
        assert_eq!(compare(&t, &p, "01", "1"), Ordering::Equal);
    }

    #[test]
    fn locale_defaults_match_built_tailorings() {
        for loc in data_locales() {
            for co in collation_types(&loc).into_iter().map(Some).chain([None]) {
                let t = tailoring(&loc, co.as_deref(), false);
                assert_eq!(locale_defaults(&loc, co.as_deref()), (t.case_first, t.shifted), "{loc} {co:?}");
            }
        }
    }

    #[test]
    fn rule_tokens() {
        let t = tokenize("&a<<b <*xyz-z '\\u0041'|c/d");
        assert_eq!(t[0], Tok::Reset);
        assert_eq!(t[2], Tok::Rel(2, false));
        assert_eq!(t[4], Tok::Rel(1, true));
        assert_eq!(t[6], Tok::Text(vec![0x41]));
        assert_eq!(t[7], Tok::Bar);
    }
}
