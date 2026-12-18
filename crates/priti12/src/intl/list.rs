//! `Intl.ListFormat` (ECMA-402 CreatePartsFromList) on CLDR list patterns.
//!
//! The patterns come from `NUMBER_DATA` (`l:<type>:<style>` rows generated from
//! cldr-misc-full). Like ICU, Spanish and Hebrew connectors change with the word that follows
//! them ("y" becomes "e" before an /i/ sound, "o" becomes "u" before an /o/ sound, and Hebrew
//! "ו" takes a hyphen before a non-Hebrew word).

use super::number::FormatPart;
use super::number_data::{self, ListPatterns};

/// The three list types of `Intl.ListFormat`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListType {
    Conjunction,
    Disjunction,
    Unit,
}

impl ListType {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "conjunction" => Some(Self::Conjunction),
            "disjunction" => Some(Self::Disjunction),
            "unit" => Some(Self::Unit),
            _ => None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Conjunction => "conjunction",
            Self::Disjunction => "disjunction",
            Self::Unit => "unit",
        }
    }
}

const ENGLISH: ListPatterns =
    ListPatterns { two: "{0}, {1}", start: "{0}, {1}", middle: "{0}, {1}", end: "{0}, {1}" };

/// The patterns for `tag`, `kind` and `style` (`long`, `short`, `narrow`).
pub fn patterns(tag: &str, kind: ListType, style: &str) -> ListPatterns {
    let data = number_data::for_locale(tag);
    data.list(kind.key(), style)
        .or_else(|| data.list(kind.key(), "long"))
        .or_else(|| number_data::for_locale("en").list(kind.key(), style))
        .unwrap_or(ENGLISH)
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Spanish "y" is said "e" before a word that starts with an /i/ sound: `i...`, `hi`, or
/// `hi` + a letter other than `a` or `e` (so "hielo" keeps "y").
fn spanish_e(next: &str) -> bool {
    if starts_with_ci(next, "i") {
        return true;
    }
    if !starts_with_ci(next, "hi") {
        return false;
    }
    match next[2..].chars().next() {
        None => true,
        Some(c) => !matches!(c.to_ascii_lowercase(), 'a' | 'e'),
    }
}

/// Spanish "o" is said "u" before a word that starts with an /o/ sound: `o...`, `ho...`,
/// `8...`, or the number eleven (`11`, `11 000`, `11.000`, ...).
fn spanish_u(next: &str) -> bool {
    if starts_with_ci(next, "o") || starts_with_ci(next, "ho") || next.starts_with('8') {
        return true;
    }
    let Some(rest) = next.strip_prefix("11") else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let mut chars = rest.chars();
    let sep = chars.next();
    let digits: String = chars.take(3).collect();
    matches!(sep, Some(' ' | '.' | '\u{a0}' | '\u{202f}')) && digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_hebrew_letter(c: char) -> bool {
    ('\u{05D0}'..='\u{05EA}').contains(&c)
}

/// The `two` or `end` pattern as said before `next`.
fn contextual(pattern: &'static str, tag: &str, kind: ListType, next: &str) -> String {
    let lang = tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
    match (lang.as_str(), kind) {
        ("es", ListType::Conjunction) if spanish_e(next) => pattern.replacen(" y ", " e ", 1),
        ("es", ListType::Disjunction) if spanish_u(next) => pattern.replacen(" o ", " u ", 1),
        ("he" | "iw", _) if !next.chars().next().is_some_and(is_hebrew_letter) => {
            pattern.replacen("ו{1}", "ו-{1}", 1)
        }
        _ => pattern.to_string(),
    }
}

fn push_literal(out: &mut Vec<FormatPart>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == "literal"
    {
        last.value.push_str(s);
        return;
    }
    out.push(FormatPart { kind: "literal", value: s.to_string() });
}

/// Replaces `{0}` with `first` and `{1}` with `rest` in `pattern` (DeconstructPattern).
fn deconstruct(pattern: &str, first: Vec<FormatPart>, rest: Vec<FormatPart>) -> Vec<FormatPart> {
    let mut out = Vec::new();
    let mut first = Some(first);
    let mut rest = Some(rest);
    let mut s = pattern;
    while let Some(open) = s.find('{') {
        let Some(close) = s[open..].find('}') else { break };
        let name = &s[open + 1..open + close];
        let parts = match name {
            "0" => first.take(),
            "1" => rest.take(),
            _ => None,
        };
        push_literal(&mut out, &s[..open]);
        match parts {
            Some(p) => out.extend(p),
            None => push_literal(&mut out, &s[open..open + close + 1]),
        }
        s = &s[open + close + 1..];
    }
    push_literal(&mut out, s);
    out
}

fn element(s: &str) -> Vec<FormatPart> {
    vec![FormatPart { kind: "element", value: s.to_string() }]
}

/// CreatePartsFromList: `items` joined by the CLDR patterns of `tag`, `kind` and `style`.
pub fn format_list_parts(tag: &str, kind: ListType, style: &str, items: &[String]) -> Vec<FormatPart> {
    let n = items.len();
    match n {
        0 => return Vec::new(),
        1 => return element(&items[0]),
        _ => {}
    }
    let p = patterns(tag, kind, style);
    let last = &items[n - 1];
    if n == 2 {
        return deconstruct(&contextual(p.two, tag, kind, last), element(&items[0]), element(last));
    }
    let mut parts = deconstruct(&contextual(p.end, tag, kind, last), element(&items[n - 2]), element(last));
    for i in (0..n - 2).rev() {
        let pattern = if i == 0 { p.start } else { p.middle };
        parts = deconstruct(pattern, element(&items[i]), parts);
    }
    parts
}

/// The list as one string.
pub fn format_list(tag: &str, kind: ListType, style: &str, items: &[String]) -> String {
    format_list_parts(tag, kind, style, items).into_iter().map(|p| p.value).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(tag: &str, kind: ListType, style: &str, items: &[&str]) -> String {
        let items: Vec<String> = items.iter().map(|s| s.to_string()).collect();
        format_list(tag, kind, style, &items)
    }

    #[test]
    fn english_types_and_styles() {
        use ListType::*;
        assert_eq!(f("en", Conjunction, "long", &["a", "b", "c"]), "a, b, and c");
        assert_eq!(f("en", Conjunction, "short", &["a", "b"]), "a & b");
        assert_eq!(f("en", Conjunction, "narrow", &["a", "b", "c"]), "a, b, c");
        assert_eq!(f("en", Disjunction, "long", &["a", "b", "c"]), "a, b, or c");
        assert_eq!(f("en", Unit, "narrow", &["1h", "2m", "3s"]), "1h 2m 3s");
        assert_eq!(f("en", Unit, "long", &["1 hour", "2 minutes"]), "1 hour, 2 minutes");
        assert_eq!(f("en", Conjunction, "long", &["solo"]), "solo");
        assert_eq!(f("en", Conjunction, "long", &[]), "");
    }

    #[test]
    fn spanish_connectors_follow_the_next_word() {
        use ListType::*;
        assert_eq!(f("es", Conjunction, "long", &["a", "iglesia"]), "a e iglesia");
        assert_eq!(f("es", Conjunction, "long", &["a", "hielo"]), "a y hielo");
        assert_eq!(f("es", Conjunction, "long", &["a", "Hidalgo"]), "a e Hidalgo");
        assert_eq!(f("es", Conjunction, "long", &["a", "b", "iglesia"]), "a, b e iglesia");
        assert_eq!(f("es", Disjunction, "long", &["a", "otro"]), "a u otro");
        assert_eq!(f("es", Disjunction, "long", &["a", "11"]), "a u 11");
        assert_eq!(f("es", Disjunction, "long", &["a", "110"]), "a o 110");
        assert_eq!(f("es", Disjunction, "long", &["a", "hola"]), "a u hola");
    }

    #[test]
    fn hebrew_vav_takes_a_hyphen_before_other_scripts() {
        assert_eq!(f("he", ListType::Conjunction, "long", &["א", "ב"]), "א וב");
        assert_eq!(f("he", ListType::Conjunction, "long", &["א", "b"]), "א ו-b");
        assert_eq!(f("he", ListType::Conjunction, "long", &["א", "b", "ג"]), "א, b וג");
    }

    #[test]
    fn other_locales_and_parts() {
        assert_eq!(f("hi", ListType::Conjunction, "long", &["दिल्ली", "मुंबई", "बेंगलुरु"]), "दिल्ली, मुंबई, और बेंगलुरु");
        assert_eq!(f("de", ListType::Disjunction, "long", &["a", "b", "c"]), "a, b oder c");
        let items: Vec<String> = ["x", "y", "z"].iter().map(|s| s.to_string()).collect();
        let parts = format_list_parts("en", ListType::Conjunction, "long", &items);
        let kinds: Vec<_> = parts.iter().map(|p| (p.kind, p.value.as_str())).collect();
        assert_eq!(
            kinds,
            vec![("element", "x"), ("literal", ", "), ("element", "y"), ("literal", ", and "), ("element", "z")]
        );
    }
}
