//! CLDR number formatting data per locale (`locale_data::NUMBER_DATA`) and the CLDR number
//! pattern syntax (UTS #35 Part 3, "Number Format Patterns").
//!
//! `NUMBER_DATA` is one text table with a section per locale (`@de`, `@zh-hant`, ...). A
//! section is parsed into a [`NumberLocale`] the first time a formatter asks for it. Lookups
//! go through the locale's own numbering systems: its default system, its native one when that
//! differs, and `latn`. A numbering system the locale has no data for (`en-u-nu-deva`) uses the
//! default system's symbols and patterns, with the digits transliterated by the formatter.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::locale_data as data;
use super::locale_id;

/// The locale-specific symbols of one numbering system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbols {
    pub decimal: &'static str,
    pub group: &'static str,
    pub percent: &'static str,
    pub plus: &'static str,
    pub minus: &'static str,
    pub exponential: &'static str,
    pub per_mille: &'static str,
    pub infinity: &'static str,
    pub nan: &'static str,
    pub approximately: &'static str,
    /// The separator of digital time (`:` in most locales, `.` in Danish and Finnish).
    pub time_separator: &'static str,
}

const ENGLISH_SYMBOLS: Symbols = Symbols {
    decimal: ".",
    group: ",",
    percent: "%",
    plus: "+",
    minus: "-",
    exponential: "E",
    per_mille: "‰",
    infinity: "∞",
    nan: "NaN",
    approximately: "~",
    time_separator: ":",
};

/// The root locale's symbols of the Arabic-Indic numbering systems, which a locale that
/// does not list the system inherits (`en-u-nu-arab` writes 1٫5, not 1.5).
const ARAB_SYMBOLS: Symbols = Symbols {
    decimal: "\u{66B}",
    group: "\u{66C}",
    percent: "\u{66A}\u{61C}",
    plus: "\u{61C}+",
    minus: "\u{61C}-",
    exponential: "\u{627}\u{633}",
    per_mille: "\u{609}",
    infinity: "∞",
    nan: "NaN",
    approximately: "~",
    time_separator: ":",
};
const ARABEXT_SYMBOLS: Symbols = Symbols {
    decimal: "\u{66B}",
    group: "\u{66C}",
    percent: "\u{66A}",
    plus: "\u{200E}+\u{200E}",
    minus: "\u{200E}-\u{200E}",
    exponential: "\u{D7}\u{6F1}\u{6F0}^",
    per_mille: "\u{609}",
    infinity: "∞",
    nan: "NaN",
    approximately: "~",
    time_separator: ":",
};

/// Plural-dependent text: `one=...|other=...|per=...` in the data.
#[derive(Clone, Copy, Debug)]
pub struct Forms(&'static str);

impl Forms {
    /// The form for `category`, falling back to `other`, then to the first form.
    pub fn get(&self, category: &str) -> Option<&'static str> {
        let mut other = None;
        let mut first = None;
        for item in self.0.split('|') {
            if let Some((k, v)) = item.split_once('=') {
                if k == category {
                    return Some(v);
                }
                if k == "other" {
                    other = Some(v);
                }
                if first.is_none() && k != "per" {
                    first = Some(v);
                }
            }
        }
        if category == "per" { None } else { other.or(first) }
    }

    /// The unlabelled leading item (a currency's display name).
    pub fn head(&self) -> Option<&'static str> {
        self.0.split('|').next().filter(|s| !s.contains('='))
    }
}

/// Relative-time text of one unit: `f-<category>=` future and `p-<category>=` past patterns,
/// then `<n>=` phrases (`-1=yesterday`).
#[derive(Clone, Copy, Debug)]
pub struct Relative(&'static str);

impl Relative {
    fn lookup(&self, key: &str) -> Option<&'static str> {
        self.0.split('|').find_map(|item| item.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v))
    }

    /// The pattern for `category` in the future (`past == false`) or the past, falling back
    /// to the `other` pattern.
    pub fn pattern(&self, past: bool, category: &str) -> Option<&'static str> {
        let dir = if past { "p" } else { "f" };
        self.lookup(&format!("{dir}-{category}")).or_else(|| self.lookup(&format!("{dir}-other")))
    }

    /// The phrase for an exact offset such as `-1` ("yesterday"), if the locale has one.
    pub fn phrase(&self, offset: &str) -> Option<&'static str> {
        self.lookup(offset)
    }
}

/// The CLDR patterns of one list type and style; each joins `{0}` and `{1}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListPatterns {
    pub two: &'static str,
    pub start: &'static str,
    pub middle: &'static str,
    pub end: &'static str,
}

/// The number formatting data of one CLDR locale.
#[derive(Debug)]
pub struct NumberLocale {
    /// The CLDR locale id, lowercase (`de`, `zh-hant`).
    pub id: &'static str,
    /// Numbering systems with data, the default first.
    pub systems: Vec<&'static str>,
    pub minimum_grouping_digits: u32,
    entries: HashMap<&'static str, &'static str>,
}

impl NumberLocale {
    fn parse(id: &'static str, body: &'static str) -> Self {
        let mut entries = HashMap::new();
        for line in body.lines() {
            if let Some((k, v)) = line.split_once('\t') {
                entries.insert(k, v);
            }
        }
        let systems: Vec<&'static str> = entries.get("nu").map(|s| s.split(' ').collect()).unwrap_or_else(|| vec!["latn"]);
        let minimum_grouping_digits = entries.get("mgd").and_then(|s| s.parse().ok()).unwrap_or(1);
        NumberLocale { id, systems, minimum_grouping_digits, entries }
    }

    /// The default numbering system of this data.
    pub fn default_system(&self) -> &'static str {
        self.systems[0]
    }

    /// The system whose data serves `nu`: itself when present, else the default system.
    fn data_system(&self, nu: &str) -> &'static str {
        self.systems.iter().copied().find(|s| *s == nu).unwrap_or(self.systems[0])
    }

    fn get(&self, key: &str) -> Option<&'static str> {
        self.entries.get(key).copied()
    }

    /// The symbols used with numbering system `nu`.
    pub fn symbols(&self, nu: &str) -> Symbols {
        if !self.systems.contains(&nu) {
            match nu {
                "arab" => return ARAB_SYMBOLS,
                "arabext" => return ARABEXT_SYMBOLS,
                _ => {}
            }
        }
        let sys = self.data_system(nu);
        let Some(line) = self.get(&format!("s:{sys}")) else { return ENGLISH_SYMBOLS };
        let f: Vec<&'static str> = line.split('\t').collect();
        if f.len() < 11 {
            return ENGLISH_SYMBOLS;
        }
        Symbols {
            decimal: f[0],
            group: f[1],
            percent: f[2],
            plus: f[3],
            minus: f[4],
            exponential: f[5],
            per_mille: f[7],
            infinity: f[8],
            nan: f[9],
            approximately: f[10],
            time_separator: f.get(11).copied().unwrap_or(":"),
        }
    }

    /// A number pattern: `decimal`, `percent`, `scientific`, `currency`, `currencyAlpha`,
    /// `accounting` or `accountingAlpha`.
    pub fn pattern(&self, nu: &str, kind: &str) -> &'static str {
        let sys = self.data_system(nu);
        self.get(&format!("p:{sys}:{kind}")).unwrap_or(match kind {
            "percent" => "#,##0%",
            "scientific" => "#E0",
            "currency" | "accounting" => "¤#,##0.00",
            "currencyAlpha" | "accountingAlpha" => "¤ #,##0.00",
            _ => "#,##0.###",
        })
    }

    /// The text inserted between a currency symbol and the digits (CLDR currencySpacing).
    pub fn currency_space(&self, nu: &str) -> &'static str {
        let sys = self.data_system(nu);
        self.get(&format!("p:{sys}:currencySpace")).unwrap_or("\u{a0}")
    }

    /// The `{0} {1}` patterns for `currencyDisplay: "name"`.
    pub fn currency_unit_pattern(&self, nu: &str) -> Forms {
        let sys = self.data_system(nu);
        Forms(self.get(&format!("p:{sys}:currencyUnit")).unwrap_or("other={0} {1}"))
    }

    /// `range` (`{0}–{1}`) or `approx` (`~{0}`).
    pub fn misc(&self, nu: &str, kind: &str) -> &'static str {
        let sys = self.data_system(nu);
        self.get(&format!("m:{sys}:{kind}")).unwrap_or(if kind == "range" { "{0}–{1}" } else { "~{0}" })
    }

    /// Compact patterns (`ds` short decimal, `dl` long decimal, `cs` short currency) for the
    /// magnitudes the locale defines, ascending.
    pub fn compact(&self, nu: &str, kind: &str) -> Vec<(u32, Forms)> {
        let sys = self.data_system(nu);
        let prefix = format!("{kind}:{sys}:");
        let mut out: Vec<(u32, Forms)> = self
            .entries
            .iter()
            .filter_map(|(k, v)| {
                let mag = k.strip_prefix(prefix.as_str())?;
                Some(((mag.len() as u32).saturating_sub(1), Forms(v)))
            })
            .collect();
        out.sort_by_key(|(e, _)| *e);
        out
    }

    /// `(symbol, narrow symbol)` of an ISO 4217 code (the code itself when CLDR has none).
    pub fn currency_symbols(&self, code: &str) -> Option<(&'static str, &'static str)> {
        let line = self.get(&format!("c:{}", code.to_ascii_uppercase()))?;
        line.split_once('\t')
    }

    /// The plural display names of a currency.
    pub fn currency_names(&self, code: &str) -> Option<Forms> {
        self.get(&format!("cn:{}", code.to_ascii_uppercase())).map(Forms)
    }

    /// The patterns of a sanctioned unit (or a CLDR compound unit such as
    /// `kilometer-per-hour`) at `width` (`long`, `short`, `narrow`).
    pub fn unit(&self, width: &str, unit: &str) -> Option<Forms> {
        self.get(&format!("u:{width}:{unit}")).map(Forms)
    }

    /// The relative-time patterns of `unit` (`day`, `hour`, ...) at `width`.
    pub fn relative(&self, width: &str, unit: &str) -> Option<Relative> {
        self.get(&format!("r:{width}:{unit}")).map(Relative)
    }

    /// The list patterns of `kind` (`conjunction`, `disjunction`, `unit`) at `style`.
    pub fn list(&self, kind: &str, style: &str) -> Option<ListPatterns> {
        let line = self.get(&format!("l:{kind}:{style}"))?;
        let field = |k: &str| {
            line.split('|').find_map(|item| item.split_once('=').filter(|(key, _)| *key == k).map(|(_, v)| v))
        };
        Some(ListPatterns { two: field("2")?, start: field("start")?, middle: field("middle")?, end: field("end")? })
    }

    /// The CLDR `h:mm` duration pattern.
    pub fn duration_hm(&self) -> &'static str {
        self.get("dur:hm").unwrap_or("h:mm")
    }

    /// The compound `{0}/{1}` pattern at `width`.
    pub fn per_pattern(&self, width: &str) -> &'static str {
        self.get(&format!("u:{width}:per")).unwrap_or("{0}/{1}")
    }
}

struct Index {
    sections: HashMap<&'static str, &'static str>,
    parsed: Mutex<HashMap<&'static str, &'static NumberLocale>>,
    /// `find_section` answers by tag: every `toLocaleString()` looks its locale up.
    found: Mutex<HashMap<String, Option<&'static str>>>,
}

fn index() -> &'static Index {
    static I: OnceLock<Index> = OnceLock::new();
    I.get_or_init(|| {
        let mut sections = HashMap::new();
        let src = data::NUMBER_DATA;
        let mut rest = src;
        while let Some(at) = rest.find('@') {
            let after = &rest[at + 1..];
            let id_end = after.find(['\t', '\n']).unwrap_or(after.len());
            let id = &after[..id_end];
            let body_start = after.find('\n').map_or(after.len(), |i| i + 1);
            let body = &after[body_start..];
            let body_end = body.find("\n@").map_or(body.len(), |i| i + 1);
            sections.insert(id, &body[..body_end]);
            rest = &body[body_end..];
        }
        Index { sections, parsed: Mutex::new(HashMap::new()), found: Mutex::new(HashMap::new()) }
    })
}

/// The CLDR locales that have number data, as BCP 47 tags (`zh-Hant`, `pt-PT`).
pub fn locales() -> Vec<String> {
    let mut v: Vec<String> = index()
        .sections
        .keys()
        .map(|id| {
            let parts: Vec<&str> = id.split('-').collect();
            let mut out = parts[0].to_string();
            for p in &parts[1..] {
                out.push('-');
                match p.len() {
                    4 => {
                        out.push_str(&p[..1].to_ascii_uppercase());
                        out.push_str(&p[1..]);
                    }
                    _ => out.push_str(&p.to_ascii_uppercase()),
                }
            }
            out
        })
        .collect();
    v.sort();
    v
}

pub(crate) fn find_section(tag: &str) -> Option<&'static str> {
    let idx = index();
    if let Some(&hit) = idx.found.lock().unwrap_or_else(|e| e.into_inner()).get(tag) {
        return hit;
    }
    let r = find_section_uncached(tag);
    let mut found = idx.found.lock().unwrap_or_else(|e| e.into_inner());
    // Tags come from scripts: keep the memo bounded.
    if found.len() > 4096 {
        found.clear();
    }
    found.insert(tag.to_string(), r);
    r
}

fn find_section_uncached(tag: &str) -> Option<&'static str> {
    let sections = &index().sections;
    let mut base = tag.to_ascii_lowercase();
    if let Some(i) = base.find("-u-").or_else(|| base.find("-x-")).or_else(|| base.find("-t-")) {
        base.truncate(i);
    }
    let key_of = |s: &str| sections.get_key_value(s).map(|(k, _)| *k);
    if let Some(k) = key_of(&base) {
        return Some(k);
    }
    // Maximize, then try language-script-region, language-script, language-region, language,
    // so `zh-TW` finds `zh-hant` and `pt-BR` finds `pt` (not `pt-pt`).
    let max = locale_id::add_likely_subtags(&base).to_ascii_lowercase();
    let parts: Vec<&str> = max.split('-').collect();
    let lang = parts[0];
    let script = parts.iter().find(|p| p.len() == 4).copied();
    let region = parts.iter().skip(1).find(|p| p.len() == 2 || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))).copied();
    let mut candidates = Vec::new();
    if let (Some(s), Some(r)) = (script, region) {
        candidates.push(format!("{lang}-{s}-{r}"));
    }
    if let Some(s) = script {
        candidates.push(format!("{lang}-{s}"));
    }
    if let Some(r) = region {
        candidates.push(format!("{lang}-{r}"));
    }
    candidates.push(lang.to_string());
    for c in candidates {
        if let Some(k) = key_of(&c) {
            // A language whose likely script differs from the default data's script (`zh-TW`
            // is Hant, `zh` data is Hans) must not fall back to the plain language.
            if c == lang && script.is_some() && sections.keys().any(|k| k.starts_with(&format!("{lang}-")) && k.len() == lang.len() + 5) {
                let default_script = locale_id::add_likely_subtags(lang).to_ascii_lowercase();
                if !default_script.contains(script.unwrap_or("")) {
                    continue;
                }
            }
            return Some(k);
        }
    }
    None
}

/// The number data for `tag`, falling back to English for locales without data.
pub fn for_locale(tag: &str) -> &'static NumberLocale {
    let id = find_section(tag).or_else(|| find_section("en")).unwrap_or("en");
    let idx = index();
    let mut cache = idx.parsed.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(l) = cache.get(id) {
        return l;
    }
    let body = idx.sections.get(id).copied().unwrap_or("");
    let loc: &'static NumberLocale = Box::leak(Box::new(NumberLocale::parse(id, body)));
    cache.insert(id, loc);
    loc
}

/// Whether CLDR number data exists for `tag` (ignoring the English fallback).
pub fn has_locale(tag: &str) -> bool {
    find_section(tag).is_some()
}

// ---- Pattern syntax ----------------------------------------------------------------------

/// One element of a pattern prefix or suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AffixToken {
    Literal(String),
    Currency,
    Minus,
    Plus,
    Percent,
    PerMille,
}

/// A parsed CLDR number pattern (only what the formatter needs from it: the affixes of both
/// subpatterns and the grouping sizes; digit counts come from the ECMA-402 options).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pub pos_prefix: Vec<AffixToken>,
    pub pos_suffix: Vec<AffixToken>,
    /// The explicit negative subpattern's affixes, if the pattern has one.
    pub negative: Option<(Vec<AffixToken>, Vec<AffixToken>)>,
    /// Digits in the group nearest the decimal separator (0: no grouping).
    pub primary_group: usize,
    /// Digits in the other groups (`#,##,##0` has 2).
    pub secondary_group: usize,
}

fn parse_affix(s: &str) -> Vec<AffixToken> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut chars = s.chars().peekable();
    let flush = |lit: &mut String, out: &mut Vec<AffixToken>| {
        if !lit.is_empty() {
            out.push(AffixToken::Literal(std::mem::take(lit)));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    lit.push('\'');
                    continue;
                }
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    lit.push(q);
                }
            }
            '¤' => {
                while chars.peek() == Some(&'¤') {
                    chars.next();
                }
                flush(&mut lit, &mut out);
                out.push(AffixToken::Currency);
            }
            '-' => {
                flush(&mut lit, &mut out);
                out.push(AffixToken::Minus);
            }
            '+' => {
                flush(&mut lit, &mut out);
                out.push(AffixToken::Plus);
            }
            '%' => {
                flush(&mut lit, &mut out);
                out.push(AffixToken::Percent);
            }
            '‰' => {
                flush(&mut lit, &mut out);
                out.push(AffixToken::PerMille);
            }
            _ => lit.push(c),
        }
    }
    flush(&mut lit, &mut out);
    out
}

/// Splits one subpattern into (prefix, body, suffix), honouring quotes in the affixes.
fn split_subpattern(s: &str) -> (&str, &str, &str) {
    let is_body = |c: char| matches!(c, '#' | '0'..='9' | ',' | '.' | '@' | 'E');
    let mut in_quote = false;
    let mut start = None;
    let mut end = s.len();
    for (i, c) in s.char_indices() {
        if c == '\'' {
            in_quote = !in_quote;
            if start.is_some() {
                end = i;
                break;
            }
            continue;
        }
        if in_quote {
            continue;
        }
        match start {
            None if matches!(c, '#' | '0'..='9' | '@' | '.') => start = Some(i),
            Some(_) if !is_body(c) => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let Some(st) = start else { return (s, "", "") };
    (&s[..st], &s[st..end], &s[end..])
}

/// Parses a CLDR number pattern such as `¤#,##0.00;(¤#,##0.00)` or `#,##,##0.###`.
pub fn parse_pattern(src: &str) -> Pattern {
    // `;` separates the subpatterns unless quoted.
    let mut split_at = None;
    let mut in_quote = false;
    for (i, c) in src.char_indices() {
        if c == '\'' {
            in_quote = !in_quote;
        } else if c == ';' && !in_quote {
            split_at = Some(i);
            break;
        }
    }
    let (pos, neg) = match split_at {
        Some(i) => (&src[..i], Some(&src[i + 1..])),
        None => (src, None),
    };
    let (pp, body, ps) = split_subpattern(pos);
    let int_part = body.split(['.', 'E']).next().unwrap_or("");
    let groups: Vec<&str> = int_part.split(',').collect();
    let (primary_group, secondary_group) = if groups.len() >= 2 {
        let p = groups[groups.len() - 1].len();
        let s = if groups.len() >= 3 { groups[groups.len() - 2].len() } else { p };
        (p, s)
    } else {
        (0, 0)
    };
    let negative = neg.map(|n| {
        let (np, _, ns) = split_subpattern(n);
        (parse_affix(np), parse_affix(ns))
    });
    Pattern { pos_prefix: parse_affix(pp), pos_suffix: parse_affix(ps), negative, primary_group, secondary_group }
}

/// Parses a cached pattern (patterns are `'static` CLDR strings, so each is parsed once).
pub fn pattern_cached(src: &'static str) -> &'static Pattern {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, &'static Pattern>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = cache.get(src) {
        return p;
    }
    let p: &'static Pattern = Box::leak(Box::new(parse_pattern(src)));
    cache.insert(src, p);
    p
}

/// A compact pattern such as `0 Mio'.'` or `¤00K`: how many integer digits it shows, and the
/// prefix and suffix around them. `None` for the pattern `0`, which means "do not compact".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactPattern {
    pub zeros: u32,
    pub prefix: Vec<AffixToken>,
    pub suffix: Vec<AffixToken>,
}

pub fn parse_compact(src: &str) -> Option<CompactPattern> {
    if src == "0" {
        return None;
    }
    let (p, body, s) = split_subpattern(src);
    let zeros = body.chars().filter(|c| *c == '0').count() as u32;
    if zeros == 0 {
        return None;
    }
    Some(CompactPattern { zeros, prefix: parse_affix(p), suffix: parse_affix(s) })
}

/// Unicode general category S (symbols) for the characters CLDR currency spacing meets:
/// currency signs and the common math and modifier symbols.
pub fn is_symbol_char(c: char) -> bool {
    matches!(c,
        '$' | '+' | '<' | '=' | '>' | '^' | '`' | '|' | '~' | '¢'..='¦' | '¨' | '©' | '¬' | '®'..='±' | '´' | '¸'
        | '×' | '÷' | '֏' | '؋' | '߾' | '߿' | '৲' | '৳' | '৻' | '૱' | '௹' | '฿' | '៛' | '₠'..='⃀' | '℀'..='⅏'
        | '←'..='⏿' | '■'..='➿' | '꠸' | '﷼' | '﹩' | '＄' | '￠'..='￦')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_patterns() {
        let p = parse_pattern("¤#,##0.00;(¤#,##0.00)");
        assert_eq!(p.pos_prefix, vec![AffixToken::Currency]);
        assert!(p.pos_suffix.is_empty());
        assert_eq!(p.primary_group, 3);
        let (np, ns) = p.negative.unwrap();
        assert_eq!(np, vec![AffixToken::Literal("(".into()), AffixToken::Currency]);
        assert_eq!(ns, vec![AffixToken::Literal(")".into())]);
        let indian = parse_pattern("#,##,##0.###");
        assert_eq!((indian.primary_group, indian.secondary_group), (3, 2));
        let de = parse_pattern("#,##0.00\u{a0}¤");
        assert_eq!(de.pos_suffix, vec![AffixToken::Literal("\u{a0}".into()), AffixToken::Currency]);
        let none = parse_pattern("0.00");
        assert_eq!(none.primary_group, 0);
        let pct = parse_pattern("%#,##0");
        assert_eq!(pct.pos_prefix, vec![AffixToken::Percent]);
        let c = parse_compact("0 Mio'.'").unwrap();
        assert_eq!(c.zeros, 1);
        assert_eq!(c.suffix, vec![AffixToken::Literal(" Mio.".into())]);
        assert_eq!(parse_compact("¤00K").unwrap().prefix, vec![AffixToken::Currency]);
        assert_eq!(parse_compact("0"), None);
    }

    #[test]
    fn finds_locale_data() {
        assert_eq!(for_locale("de-DE").id, "de");
        assert_eq!(for_locale("zh-TW").id, "zh-hant");
        assert_eq!(for_locale("zh-CN").id, "zh");
        assert_eq!(for_locale("pt-BR").id, "pt");
        assert_eq!(for_locale("pt-PT").id, "pt-pt");
        assert_eq!(for_locale("en-IN").id, "en-in");
        assert_eq!(for_locale("xx").id, "en");
        assert!(has_locale("hi-IN"));
        let de = for_locale("de");
        assert_eq!(de.symbols("latn").decimal, ",");
        assert_eq!(de.currency_symbols("USD"), Some(("$", "$")));
        assert_eq!(for_locale("zh-TW").symbols("latn").nan, "非數值");
        let ar = for_locale("ar-SA");
        assert_eq!(ar.systems, vec!["latn", "arab"]);
        assert_eq!(ar.symbols("arab").decimal, "٫");
        assert!(for_locale("en").unit("short", "kilometer-per-hour").unwrap().get("other").unwrap().contains("km/h"));
        assert_eq!(for_locale("en").compact("latn", "ds")[0].0, 3);
        assert_eq!(for_locale("en").currency_names("USD").unwrap().get("one"), Some("US dollar"));
        assert!(locales().iter().any(|l| l == "zh-Hant"));
    }
}
