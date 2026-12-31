//! `Intl.DisplayNames` data lookups backed by the CLDR tables in `locale_data`.
//!
//! Each embedded locale (English, ten Indian languages, French, German, Spanish, Japanese,
//! Chinese, Arabic and Russian) has a table of language, region, script, currency, calendar
//! and date-time field names. A locale with no table of its own reads the English one.
//!
//! Language names follow UTS #35's "Locale Display Name Algorithm": in `dialect` mode the
//! longest `language-script-region` key that has a name of its own is used (so `en-GB` is
//! "British English"), and the remaining subtags go in parentheses through the locale's
//! display pattern (`{0} ({1})`, separator `{0}, {1}`).

use std::collections::HashMap;
use std::sync::OnceLock;

use super::locale_data as data;
use super::packed::PackedStr;

static TABLES: &[(&str, &PackedStr)] = &[
    ("en", &data::DISPLAY_NAMES_EN),
    ("hi", &data::DISPLAY_NAMES_HI),
    ("bn", &data::DISPLAY_NAMES_BN),
    ("ta", &data::DISPLAY_NAMES_TA),
    ("te", &data::DISPLAY_NAMES_TE),
    ("mr", &data::DISPLAY_NAMES_MR),
    ("gu", &data::DISPLAY_NAMES_GU),
    ("kn", &data::DISPLAY_NAMES_KN),
    ("ml", &data::DISPLAY_NAMES_ML),
    ("pa", &data::DISPLAY_NAMES_PA),
    ("fr", &data::DISPLAY_NAMES_FR),
    ("de", &data::DISPLAY_NAMES_DE),
    ("es", &data::DISPLAY_NAMES_ES),
    ("ja", &data::DISPLAY_NAMES_JA),
    ("zh", &data::DISPLAY_NAMES_ZH),
    ("ar", &data::DISPLAY_NAMES_AR),
    ("ru", &data::DISPLAY_NAMES_RU),
];

type Table = HashMap<&'static str, &'static str>;

fn parse(src: &'static str) -> Table {
    src.lines().filter_map(|l| l.split_once('\t')).collect()
}

fn table_for(language: &str) -> &'static Table {
    static PARSED: OnceLock<Vec<OnceLock<Table>>> = OnceLock::new();
    let cells = PARSED.get_or_init(|| TABLES.iter().map(|_| OnceLock::new()).collect());
    let i = TABLES.iter().position(|(l, _)| *l == language).unwrap_or(0);
    cells[i].get_or_init(|| parse(TABLES[i].1.get()))
}

/// Whether `language` has display names of its own (otherwise English is used).
pub fn has_own_names(language: &str) -> bool {
    TABLES.iter().any(|(l, _)| *l == language)
}

/// Looks `key` up in the table for `language`, then in English.
fn lookup(language: &str, key: &str) -> Option<&'static str> {
    table_for(language).get(key).copied().or_else(|| table_for("en").get(key).copied())
}

/// Looks up `prefix:code`, preferring the `~short` form for the short and narrow styles.
fn lookup_styled(language: &str, prefix: &str, code: &str, style: &str) -> Option<&'static str> {
    if style != "long"
        && let Some(n) = lookup(language, &format!("{prefix}:{code}~short"))
    {
        return Some(n);
    }
    lookup(language, &format!("{prefix}:{code}"))
}

fn pattern(language: &str, name: &str, qualifiers: &[String]) -> String {
    if qualifiers.is_empty() {
        return name.to_string();
    }
    let sep = lookup(language, "p:separator").unwrap_or("{0}, {1}");
    let mut joined = qualifiers[0].clone();
    for q in &qualifiers[1..] {
        joined = sep.replacen("{0}", &joined, 1).replacen("{1}", q, 1);
    }
    let pat = lookup(language, "p:pattern").unwrap_or("{0} ({1})");
    // A name that already carries the pattern's parentheses ("Hindi (Latin)") gets the new
    // qualifiers merged inside them: "Hindi (Latin, India)", as ICU does.
    if let (Some(i0), Some(i1)) = (pat.find("{0}"), pat.find("{1}")) {
        let open = &pat[i0 + 3..i1];
        let close = &pat[i1 + 3..];
        if !open.is_empty()
            && !close.is_empty()
            && let Some(stripped) = name.strip_suffix(close)
            && let Some(at) = stripped.rfind(open)
        {
            let inner = &stripped[at + open.len()..];
            let merged = sep.replacen("{0}", inner, 1).replacen("{1}", &joined, 1);
            return format!("{}{open}{merged}{close}", &stripped[..at]);
        }
    }
    pat.replacen("{0}", name, 1).replacen("{1}", &joined, 1)
}

/// Splits a canonical `unicode_language_id` into language, script, region and variants.
fn split_language_id(code: &str) -> (String, Option<String>, Option<String>, Vec<String>) {
    let mut parts = code.split('-');
    let language = parts.next().unwrap_or("").to_string();
    let mut script = None;
    let mut region = None;
    let mut variants = Vec::new();
    for p in parts {
        if script.is_none() && region.is_none() && variants.is_empty() && p.len() == 4 && p.bytes().all(|b| b.is_ascii_alphabetic()) {
            script = Some(p.to_string());
        } else if region.is_none()
            && variants.is_empty()
            && ((p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic())) || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(p.to_string());
        } else {
            variants.push(p.to_string());
        }
    }
    (language, script, region, variants)
}

fn language_name(language: &str, code: &str, style: &str, dialect: bool) -> Option<String> {
    let (lang, script, region, variants) = split_language_id(code);
    // Candidate keys from most to least specific (dialect names only in dialect mode).
    let mut candidates: Vec<(String, bool, bool)> = Vec::new();
    if dialect {
        if let (Some(s), Some(r)) = (&script, &region) {
            candidates.push((format!("{lang}-{s}-{r}"), true, true));
        }
        if let Some(r) = &region {
            candidates.push((format!("{lang}-{r}"), false, true));
        }
        if let Some(s) = &script {
            candidates.push((format!("{lang}-{s}"), true, false));
        }
    }
    candidates.push((lang.clone(), false, false));
    for (key, used_script, used_region) in candidates {
        let Some(name) = lookup_styled(language, "l", &key, style) else { continue };
        let mut qualifiers = Vec::new();
        if let Some(s) = &script
            && !used_script
        {
            qualifiers.push(lookup_styled(language, "s", s, style).map(str::to_string).unwrap_or_else(|| s.clone()));
        }
        if let Some(r) = &region
            && !used_region
        {
            qualifiers.push(lookup_styled(language, "r", r, style).map(str::to_string).unwrap_or_else(|| r.clone()));
        }
        for v in &variants {
            qualifiers.push(v.to_ascii_uppercase());
        }
        return Some(pattern(language, name, &qualifiers));
    }
    None
}

/// The display name of `code` (already canonicalized by the caller) for `Intl.DisplayNames`.
///
/// `kind` is `language`, `region`, `script`, `currency`, `calendar` or `dateTimeField`;
/// `style` is `long`, `short` or `narrow`; `dialect` selects `languageDisplay: "dialect"`.
pub fn display_name(language: &str, kind: &str, code: &str, style: &str, dialect: bool) -> Option<String> {
    match kind {
        "language" => language_name(language, code, style, dialect),
        "region" => lookup_styled(language, "r", code, style).map(str::to_string),
        "script" => lookup_styled(language, "s", code, style).map(str::to_string),
        "currency" => lookup(language, &format!("c:{code}")).map(str::to_string),
        "calendar" => lookup(language, &format!("k:{code}")).map(str::to_string),
        "dateTimeField" => {
            let suffix = match style {
                "short" => "-short",
                "narrow" => "-narrow",
                _ => "",
            };
            lookup(language, &format!("f:{code}{suffix}"))
                .or_else(|| lookup(language, &format!("f:{code}")))
                .map(str::to_string)
        }
        _ => None,
    }
}

/// ISO 4217 codes that have a display name (the currencies `Intl` reports as supported).
pub fn named_currencies() -> Vec<&'static str> {
    let mut out: Vec<&'static str> =
        table_for("en").keys().filter_map(|k| k.strip_prefix("c:")).filter(|c| c.len() == 3).collect();
    out.sort_unstable();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_use_dialect_names_and_patterns() {
        assert_eq!(display_name("en", "language", "en-GB", "long", true).as_deref(), Some("British English"));
        assert_eq!(display_name("en", "language", "en-GB", "long", false).as_deref(), Some("English (United Kingdom)"));
        assert_eq!(display_name("en", "language", "en-GB", "short", true).as_deref(), Some("UK English"));
        assert_eq!(display_name("en", "language", "hi-Latn-IN", "long", true).as_deref(), Some("Hindi (Latin, India)"));
        assert_eq!(display_name("en", "language", "zz", "long", true), None);
        assert_eq!(display_name("hi", "language", "en", "long", true).as_deref(), Some("अंग्रेज़ी"));
    }

    #[test]
    fn other_kinds() {
        assert_eq!(display_name("en", "region", "IN", "long", true).as_deref(), Some("India"));
        assert_eq!(display_name("en", "region", "US", "short", true).as_deref(), Some("US"));
        assert_eq!(display_name("en", "script", "Deva", "long", true).as_deref(), Some("Devanagari"));
        assert_eq!(display_name("en", "currency", "INR", "long", true).as_deref(), Some("Indian Rupee"));
        assert_eq!(display_name("en", "calendar", "gregory", "long", true).as_deref(), Some("Gregorian Calendar"));
        assert_eq!(display_name("en", "dateTimeField", "weekOfYear", "short", true).as_deref(), Some("wk."));
        // A locale with no table of its own reads English.
        assert_eq!(display_name("xx", "region", "FR", "long", true).as_deref(), Some("France"));
        assert!(named_currencies().contains(&"ADP"));
    }
}
