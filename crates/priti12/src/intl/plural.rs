//! CLDR plural rules (UTS #35, Part 3, "Language Plural Rules"): a parser and an exact
//! evaluator for the rules in `locale_data::{PLURAL_RULES, ORDINAL_RULES}`, plus the plural
//! range table used by `Intl.PluralRules.prototype.selectRange` and `formatRange`.
//!
//! Rules are evaluated on the *formatted* digits of a number, not on an `f64`: `1` and `1.0`
//! differ in English (`one` versus `other`), and the operands `v`, `w`, `f` and `t` only exist
//! for the visible fraction digits. The integer part is kept as a digit string, so modulo
//! tests stay exact for values beyond 2^53.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::locale_data as data;

/// The six CLDR plural categories, in the order ECMA-402 lists them.
pub const CATEGORIES: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];

/// The plural operands of a formatted number (UTS #35 Part 3, §5.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Operands {
    /// Integer digits, without leading zeros ("0" for zero).
    int_digits: String,
    /// Visible fraction digits, trailing zeros included.
    frac_digits: String,
    /// Compact decimal exponent (`c`, also `e`).
    exponent: u32,
}

impl Operands {
    /// Operands of an unsigned decimal string such as `"1234"`, `"1.50"` or `"0.0"`. Any sign,
    /// group separators or other characters must already be removed. Returns `None` for a
    /// string that is not of the form `digits[.digits]`.
    pub fn parse(s: &str) -> Option<Self> {
        let (int_part, frac_part) = match s.split_once('.') {
            Some((a, b)) => (a, b),
            None => (s, ""),
        };
        if int_part.is_empty() && frac_part.is_empty() {
            return None;
        }
        if !int_part.bytes().all(|b| b.is_ascii_digit()) || !frac_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self::from_parts(int_part, frac_part, 0))
    }

    /// Operands from separate integer and fraction digit strings and a compact exponent:
    /// `("1", "2", 6)` is `1.2c6`, which CLDR treats as the integer 1 200 000.
    pub fn from_parts(int_part: &str, frac_part: &str, exponent: u32) -> Self {
        let mut int_digits = int_part.trim_start_matches('0').to_string();
        let mut frac_digits = frac_part.to_string();
        // Apply the exponent: move up to `exponent` fraction digits into the integer part.
        for _ in 0..exponent {
            if frac_digits.is_empty() {
                int_digits.push('0');
            } else {
                int_digits.push(frac_digits.remove(0));
            }
        }
        let int_digits = {
            let t = int_digits.trim_start_matches('0');
            if t.is_empty() { "0".to_string() } else { t.to_string() }
        };
        Self { int_digits, frac_digits, exponent }
    }

    /// Operands of an `f64`, using its shortest round-trip digits.
    pub fn from_f64(x: f64) -> Self {
        let x = x.abs();
        if !x.is_finite() {
            return Self::from_parts("0", "", 0);
        }
        let d = super::decimal::Decimal::from_f64(x);
        let (i, f) = d.to_strings(0);
        Self::from_parts(&i, &f, 0)
    }

    fn int_mod(&self, m: u64) -> u64 {
        let mut r: u64 = 0;
        for b in self.int_digits.bytes() {
            r = (r * 10 + u64::from(b - b'0')) % m;
        }
        r
    }

    fn int_value(&self) -> f64 {
        self.int_digits.parse::<f64>().unwrap_or(f64::INFINITY)
    }

    fn has_fraction(&self) -> bool {
        self.frac_digits.bytes().any(|b| b != b'0')
    }

    fn trimmed_frac(&self) -> &str {
        self.frac_digits.trim_end_matches('0')
    }

    fn digits_value(s: &str) -> f64 {
        let t = s.trim_start_matches('0');
        if t.is_empty() { 0.0 } else { t.parse::<f64>().unwrap_or(f64::INFINITY) }
    }

    /// The value of `operand` (optionally modulo `m`) as an exact-enough number, and whether it
    /// is an integer (only `n` can be fractional).
    fn value(&self, operand: u8, m: Option<u64>) -> (f64, bool) {
        match operand {
            b'n' => {
                let int = match m {
                    Some(m) => self.int_mod(m) as f64,
                    None => self.int_value(),
                };
                if self.has_fraction() {
                    let frac: f64 = format!("0.{}", self.trimmed_frac()).parse().unwrap_or(0.0);
                    (int + frac, false)
                } else {
                    (int, true)
                }
            }
            b'i' => (
                match m {
                    Some(m) => self.int_mod(m) as f64,
                    None => self.int_value(),
                },
                true,
            ),
            b'v' => (self.frac_digits.len() as f64, true),
            b'w' => (self.trimmed_frac().len() as f64, true),
            b'f' | b't' => {
                let s = if operand == b'f' { self.frac_digits.as_str() } else { self.trimmed_frac() };
                let v = match m {
                    Some(m) => {
                        let mut r = 0u64;
                        for b in s.bytes() {
                            r = (r * 10 + u64::from(b - b'0')) % m;
                        }
                        r as f64
                    }
                    None => Self::digits_value(s),
                };
                (v, true)
            }
            b'c' | b'e' => {
                let e = u64::from(self.exponent);
                (m.map_or(e, |m| e % m) as f64, true)
            }
            _ => (0.0, true),
        }
    }
}

// ---- Rule syntax -------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RangeItem {
    Value(f64),
    Range(f64, f64),
}

#[derive(Clone, Debug)]
struct Relation {
    operand: u8,
    modulus: Option<u64>,
    negated: bool,
    /// `within`: a range test that also accepts non-integers.
    within: bool,
    items: Vec<RangeItem>,
}

/// A parsed rule condition: an `or` of `and`s of relations.
#[derive(Clone, Debug, Default)]
pub struct Condition {
    any: Vec<Vec<Relation>>,
}

struct Tokens<'a> {
    words: Vec<&'a str>,
    pos: usize,
}

impl<'a> Tokens<'a> {
    fn new(src: &'a str) -> Self {
        // Split into words and the punctuation the grammar uses (`=`, `!=`, `%`, `,`, `..`).
        let mut words = Vec::new();
        let bytes = src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_whitespace() {
                i += 1;
            } else if c == b'!' && bytes.get(i + 1) == Some(&b'=') {
                words.push(&src[i..i + 2]);
                i += 2;
            } else if c == b'.' && bytes.get(i + 1) == Some(&b'.') {
                words.push(&src[i..i + 2]);
                i += 2;
            } else if matches!(c, b'=' | b'%' | b',') {
                words.push(&src[i..i + 1]);
                i += 1;
            } else {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'=' | b'%' | b',' | b'!')
                    && !(bytes[i] == b'.' && bytes.get(i + 1) == Some(&b'.'))
                {
                    i += 1;
                }
                words.push(&src[start..i]);
            }
        }
        Tokens { words, pos: 0 }
    }

    fn peek(&self) -> Option<&'a str> {
        self.words.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<&'a str> {
        let w = self.peek();
        self.pos += 1;
        w
    }

    fn eat(&mut self, w: &str) -> bool {
        if self.peek() == Some(w) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
}

fn parse_number(t: &mut Tokens) -> Result<f64, String> {
    let w = t.next().ok_or("expected a number")?;
    w.parse::<f64>().map_err(|_| format!("bad number '{w}'"))
}

fn parse_relation(t: &mut Tokens) -> Result<Relation, String> {
    let op = t.next().ok_or("expected an operand")?;
    let operand = match op {
        "n" | "i" | "v" | "w" | "f" | "t" | "c" | "e" => op.as_bytes()[0],
        _ => return Err(format!("unknown operand '{op}'")),
    };
    let modulus = if t.eat("%") || t.eat("mod") {
        let m = parse_number(t)?;
        if m < 1.0 {
            return Err("modulus must be positive".into());
        }
        Some(m as u64)
    } else {
        None
    };
    let mut negated = false;
    let mut within = false;
    match t.next() {
        Some("=") => {}
        Some("!=") => negated = true,
        Some("is") => negated = t.eat("not"),
        Some("not") => {
            negated = true;
            match t.next() {
                Some("in") => {}
                Some("within") => within = true,
                w => return Err(format!("expected 'in' or 'within' after 'not', got {w:?}")),
            }
        }
        Some("in") => {}
        Some("within") => within = true,
        w => return Err(format!("expected a comparison, got {w:?}")),
    }
    let mut items = Vec::new();
    loop {
        let a = parse_number(t)?;
        if t.eat("..") {
            let b = parse_number(t)?;
            items.push(RangeItem::Range(a, b));
        } else {
            items.push(RangeItem::Value(a));
        }
        if !t.eat(",") {
            break;
        }
    }
    Ok(Relation { operand, modulus, negated, within, items })
}

/// Parses a rule condition, ignoring the `@integer` / `@decimal` sample lists.
pub fn parse_condition(src: &str) -> Result<Condition, String> {
    let body = src.split('@').next().unwrap_or("").trim();
    let mut cond = Condition::default();
    if body.is_empty() {
        return Ok(cond);
    }
    let mut t = Tokens::new(body);
    let mut and = vec![parse_relation(&mut t)?];
    loop {
        match t.next() {
            None => {
                cond.any.push(and);
                return Ok(cond);
            }
            Some("and") => and.push(parse_relation(&mut t)?),
            Some("or") => {
                cond.any.push(std::mem::take(&mut and));
                and.push(parse_relation(&mut t)?);
            }
            Some(w) => return Err(format!("unexpected '{w}' in plural rule")),
        }
    }
}

impl Relation {
    fn matches(&self, ops: &Operands) -> bool {
        let (v, is_int) = ops.value(self.operand, self.modulus);
        let hit = self.items.iter().any(|item| match *item {
            RangeItem::Value(x) => v == x,
            RangeItem::Range(a, b) => (is_int || self.within) && v >= a && v <= b,
        });
        hit != self.negated
    }
}

impl Condition {
    /// True for the empty condition (the `other` rule).
    pub fn matches(&self, ops: &Operands) -> bool {
        self.any.is_empty() || self.any.iter().any(|and| and.iter().all(|r| r.matches(ops)))
    }
}

// ---- Per-locale rule sets ----------------------------------------------------------------

/// The rules of one locale for one plural type, in CLDR order (`other` last).
#[derive(Debug, Default)]
pub struct RuleSet {
    pub rules: Vec<(&'static str, Condition)>,
}

impl RuleSet {
    fn parse(spec: &'static str) -> Self {
        let mut rules = Vec::new();
        for part in spec.split(';') {
            let Some((cat, cond)) = part.split_once(':') else { continue };
            let Some(cat) = CATEGORIES.iter().find(|c| **c == cat) else { continue };
            if let Ok(c) = parse_condition(cond) {
                rules.push((*cat, c));
            }
        }
        if !rules.iter().any(|(c, _)| *c == "other") {
            rules.push(("other", Condition::default()));
        }
        RuleSet { rules }
    }

    /// The first category whose condition holds (`other` when none does).
    pub fn select(&self, ops: &Operands) -> &'static str {
        for (cat, cond) in &self.rules {
            if *cat != "other" && cond.matches(ops) {
                return cat;
            }
        }
        "other"
    }

    /// The categories this rule set can produce, in ECMA-402 order.
    pub fn categories(&self) -> Vec<&'static str> {
        CATEGORIES.iter().copied().filter(|c| *c == "other" || self.rules.iter().any(|(r, _)| r == c)).collect()
    }
}

struct Tables {
    cardinal: HashMap<&'static str, &'static str>,
    ordinal: HashMap<&'static str, &'static str>,
    ranges: HashMap<&'static str, &'static str>,
    parsed: std::sync::Mutex<HashMap<(bool, &'static str), &'static RuleSet>>,
}

fn unpack_lines(s: &'static str) -> HashMap<&'static str, &'static str> {
    s.lines().filter_map(|l| l.split_once('\t')).collect()
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| Tables {
        cardinal: unpack_lines(data::PLURAL_RULES),
        ordinal: unpack_lines(data::ORDINAL_RULES),
        ranges: unpack_lines(data::PLURAL_RANGES),
        parsed: std::sync::Mutex::new(HashMap::new()),
    })
}

/// Finds the entry for `tag` in a table keyed by CLDR locale ids, falling back to the
/// language, then to `root`.
fn lookup_key(map: &HashMap<&'static str, &'static str>, tag: &str) -> Option<&'static str> {
    let lower = tag.to_ascii_lowercase();
    let base = lower.split("-u-").next().unwrap_or(&lower);
    let mut t = base.to_string();
    loop {
        if let Some((k, _)) = map.get_key_value(t.as_str()) {
            return Some(k);
        }
        match t.rfind('-') {
            Some(i) => t.truncate(i),
            None => break,
        }
    }
    map.get_key_value("root").map(|(k, _)| *k)
}

/// The rule set for `tag` (`ordinal` for `type: "ordinal"`). Parsed once per locale.
pub fn rules_for(tag: &str, ordinal: bool) -> &'static RuleSet {
    static EMPTY: OnceLock<RuleSet> = OnceLock::new();
    let t = tables();
    let map = if ordinal { &t.ordinal } else { &t.cardinal };
    let Some(key) = lookup_key(map, tag) else {
        return EMPTY.get_or_init(|| RuleSet { rules: vec![("other", Condition::default())] });
    };
    let mut cache = t.parsed.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = cache.get(&(ordinal, key)) {
        return r;
    }
    let spec = map.get(key).copied().unwrap_or("");
    let leaked: &'static RuleSet = Box::leak(Box::new(RuleSet::parse(spec)));
    cache.insert((ordinal, key), leaked);
    leaked
}

/// The languages (and regional variants) CLDR has cardinal plural rules for, as BCP 47
/// tags (`pt-PT`), without `root`.
pub fn locales() -> Vec<String> {
    let mut out: Vec<String> = tables()
        .cardinal
        .keys()
        .filter(|k| **k != "root")
        .map(|k| {
            k.split('-')
                .enumerate()
                .map(|(i, p)| match (i, p.len()) {
                    (0, _) => p.to_string(),
                    (_, 4) => p[..1].to_ascii_uppercase() + &p[1..],
                    _ => p.to_ascii_uppercase(),
                })
                .collect::<Vec<_>>()
                .join("-")
        })
        .collect();
    out.sort();
    out
}

/// The plural category of `ops` in `tag`.
pub fn select(tag: &str, ordinal: bool, ops: &Operands) -> &'static str {
    rules_for(tag, ordinal).select(ops)
}

/// The plural categories of `tag`, in ECMA-402 order.
pub fn categories(tag: &str, ordinal: bool) -> Vec<&'static str> {
    rules_for(tag, ordinal).categories()
}

/// The category of a range `start..end` (CLDR pluralRanges), falling back to `end`.
pub fn select_range(tag: &str, start: &'static str, end: &'static str) -> &'static str {
    let t = tables();
    let Some(key) = lookup_key(&t.ranges, tag) else { return end };
    let Some(spec) = t.ranges.get(key) else { return end };
    for entry in spec.split(';') {
        let mut it = entry.split(':');
        if let (Some(a), Some(b), Some(r)) = (it.next(), it.next(), it.next())
            && a == start
            && b == end
            && let Some(c) = CATEGORIES.iter().find(|c| **c == r)
        {
            return c;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops(s: &str) -> Operands {
        Operands::parse(s).unwrap()
    }

    #[test]
    fn operands_follow_uts35() {
        let o = ops("1.50");
        assert_eq!(o.value(b'n', None), (1.5, false));
        assert_eq!(o.value(b'i', None).0, 1.0);
        assert_eq!(o.value(b'v', None).0, 2.0);
        assert_eq!(o.value(b'w', None).0, 1.0);
        assert_eq!(o.value(b'f', None).0, 50.0);
        assert_eq!(o.value(b't', None).0, 5.0);
        let big = ops("123456789012345678901234567");
        assert_eq!(big.value(b'i', Some(100)).0, 67.0);
        let c = Operands::from_parts("1", "2", 6);
        assert_eq!(c.value(b'i', None).0, 1_200_000.0);
        assert_eq!(c.value(b'c', None).0, 6.0);
    }

    #[test]
    fn parses_and_evaluates_rules() {
        let c = parse_condition("n % 10 = 3..4,9 and n % 100 != 10..19,70..79,90..99 @integer 3").unwrap();
        assert!(c.matches(&ops("3")));
        assert!(c.matches(&ops("104")));
        assert!(!c.matches(&ops("13")));
        assert!(!c.matches(&ops("3.5")));
        let within = parse_condition("n within 0..2").unwrap();
        assert!(within.matches(&ops("1.5")));
        let not_in = parse_condition("n not in 2..4").unwrap();
        assert!(not_in.matches(&ops("5")));
        assert!(parse_condition("q = 1").is_err());
    }

    #[test]
    fn locale_rules_from_cldr() {
        assert_eq!(select("en", false, &ops("1")), "one");
        assert_eq!(select("en", false, &ops("1.0")), "other");
        assert_eq!(select("en-US", false, &ops("0")), "other");
        assert_eq!(select("en", true, &ops("22")), "two");
        assert_eq!(select("en", true, &ops("13")), "other");
        assert_eq!(select("en", true, &ops("103")), "few");
        assert_eq!(select("hi", false, &ops("0")), "one");
        assert_eq!(select("fr", false, &ops("1.5")), "one");
        assert_eq!(select("fr", false, &Operands::from_parts("1", "", 6)), "many");
        assert_eq!(select("ar", false, &ops("0")), "zero");
        assert_eq!(select("ar", false, &ops("105")), "few");
        assert_eq!(select("ar", false, &ops("111")), "many");
        assert_eq!(select("ru", false, &ops("21")), "one");
        assert_eq!(select("ru", false, &ops("22")), "few");
        assert_eq!(select("ru", false, &ops("25")), "many");
        assert_eq!(select("ja", false, &ops("1")), "other");
        assert_eq!(categories("ar", false), vec!["zero", "one", "two", "few", "many", "other"]);
        assert_eq!(categories("ja", false), vec!["other"]);
        assert_eq!(categories("en", true), vec!["one", "two", "few", "other"]);
        assert_eq!(select("xx-unknown", false, &ops("1")), "other");
    }

    #[test]
    fn plural_ranges() {
        assert_eq!(select_range("fr", "one", "other"), "other");
        assert_eq!(select_range("fr", "one", "one"), "one");
        assert_eq!(select_range("en", "one", "other"), "other");
        // CLDR lists no few..one range for Arabic; ICU then uses the end form.
        assert_eq!(select_range("ar", "few", "one"), "one");
        assert_eq!(select_range("ar", "zero", "one"), "zero");
    }
}
