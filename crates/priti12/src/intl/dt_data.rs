//! Access to the CLDR date and time data of `Intl.DateTimeFormat`
//! (`datetime_data::DATETIME_DATA`, `DAY_PERIOD_RULES` and `META_ZONES`).
//!
//! `DATETIME_DATA` has a section per locale (`@fr-ca`). A section starts with the time
//! zone names of the locale, then holds one block per CLDR calendar (`#gregorian`,
//! `#generic`, `#hebrew`, ...). Lookups fall back in the order CLDR resolves them:
//!
//! - a non-Gregorian calendar block only holds what differs from the `generic` block;
//! - a regional locale (`en-GB`, `zh-Hant`) only holds what differs from its language
//!   (`en`, `zh`); a value of `-` there marks a key the language has and the region lacks.
//!
//! A section is parsed into hash maps the first time a formatter asks for it.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::datetime_data as data;
use super::number_data;
use crate::temporal::calendar::Cal;

/// The parsed data of one locale section.
pub struct DtLocale {
    pub id: &'static str,
    zone: HashMap<&'static str, &'static str>,
    cals: HashMap<&'static str, HashMap<&'static str, &'static str>>,
    base: Option<&'static DtLocale>,
}

/// The CLDR calendar whose names and patterns a Temporal calendar uses.
pub fn cldr_calendar(cal: Cal) -> &'static str {
    match cal {
        Cal::Iso | Cal::Gregory => "gregorian",
        Cal::Buddhist => "buddhist",
        Cal::Roc => "roc",
        Cal::Japanese => "japanese",
        Cal::Coptic => "coptic",
        Cal::Ethiopic | Cal::Ethioaa => "ethiopic",
        Cal::Indian => "indian",
        Cal::Persian => "persian",
        Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura => "islamic",
        Cal::Hebrew => "hebrew",
        Cal::Chinese => "chinese",
        Cal::Dangi => "dangi",
    }
}

impl DtLocale {
    fn parse(id: &'static str, body: &'static str, base: Option<&'static DtLocale>) -> DtLocale {
        let mut zone = HashMap::new();
        let mut cals: HashMap<&'static str, HashMap<&'static str, &'static str>> = HashMap::new();
        let mut current: Option<&'static str> = None;
        for line in body.lines() {
            let Some((k, v)) = line.split_once('\t') else { continue };
            if let Some(cal) = k.strip_prefix('#') {
                current = Some(cal);
                cals.entry(cal).or_default();
                continue;
            }
            match current {
                None => {
                    zone.insert(k, v);
                }
                Some(cal) => {
                    cals.entry(cal).or_default().insert(k, v);
                }
            }
        }
        DtLocale { id, zone, cals, base }
    }

    fn own(&self, cal: &str, key: &str) -> Option<Option<&'static str>> {
        let v = self.cals.get(cal)?.get(key)?;
        Some(if *v == "-" { None } else { Some(*v) })
    }

    /// The value of `key` in one calendar block, with the regional fallback.
    fn block(&self, cal: &str, key: &str) -> Option<&'static str> {
        match self.own(cal, key) {
            Some(v) => v,
            None => self.base.and_then(|b| b.block(cal, key)),
        }
    }

    /// The value of `key` for a CLDR calendar (`generic` backs the non-Gregorian ones).
    pub fn get(&self, cal: &str, key: &str) -> Option<&'static str> {
        if let Some(v) = self.block(cal, key) {
            return Some(v);
        }
        if cal != "gregorian" && cal != "generic" {
            return self.block("generic", key);
        }
        None
    }

    /// A list value (`a|b|c`) as its items.
    pub fn list(&self, cal: &str, key: &str) -> Option<Vec<&'static str>> {
        self.get(cal, key).map(|v| v.split('|').collect())
    }

    /// A `name=value|...` value as a lookup.
    pub fn named(&self, cal: &str, key: &str, name: &str) -> Option<&'static str> {
        let v = self.get(cal, key)?;
        v.split('|').find_map(|item| item.split_once('=').filter(|(k, _)| *k == name).map(|(_, v)| v))
    }

    /// The available formats (`af:` keys) of a calendar: skeleton and pattern.
    pub fn available_formats(&self, cal: &str) -> Vec<(&'static str, &'static str)> {
        self.prefixed(cal, "af:")
    }

    /// The interval format skeletons (`iv:` keys) of a calendar.
    pub fn interval_keys(&self, cal: &str) -> Vec<String> {
        self.prefixed(cal, "iv:").into_iter().map(|(k, _)| k.to_string()).collect()
    }

    fn prefixed(&self, cal: &str, prefix: &str) -> Vec<(&'static str, &'static str)> {
        let mut seen: HashMap<&'static str, &'static str> = HashMap::new();
        let mut chain: Vec<&DtLocale> = vec![self];
        let mut b = self.base;
        while let Some(x) = b {
            chain.push(x);
            b = x.base;
        }
        let mut blocks = vec![cal];
        if cal != "gregorian" && cal != "generic" {
            blocks.push("generic");
        }
        for block in blocks {
            for loc in &chain {
                if let Some(m) = loc.cals.get(block) {
                    for (k, v) in m {
                        if let Some(skel) = k.strip_prefix(prefix) {
                            seen.entry(skel).or_insert(v);
                        }
                    }
                }
            }
        }
        let mut out: Vec<(&'static str, &'static str)> = seen.into_iter().filter(|(_, v)| *v != "-").collect();
        out.sort();
        out
    }

    /// A time zone name entry (`z:gmt`, `mz:America_Pacific`, `ec:Asia/Calcutta`, ...).
    pub fn zone(&self, key: &str) -> Option<&'static str> {
        match self.zone.get(key) {
            Some(v) if *v == "-" => None,
            Some(v) => Some(*v),
            None => self.base.and_then(|b| b.zone(key)),
        }
    }

    /// The language of the section (`en` for `en-gb`).
    pub fn language(&self) -> &'static str {
        self.id.split('-').next().unwrap_or("en")
    }
}

struct Index {
    sections: HashMap<&'static str, &'static str>,
    parsed: Mutex<HashMap<&'static str, &'static DtLocale>>,
}

fn index() -> &'static Index {
    static I: OnceLock<Index> = OnceLock::new();
    I.get_or_init(|| {
        let mut sections = HashMap::new();
        let mut rest = data::DATETIME_DATA;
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
        Index { sections, parsed: Mutex::new(HashMap::new()) }
    })
}

fn load(id: &'static str) -> &'static DtLocale {
    let idx = index();
    {
        let cache = idx.parsed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(l) = cache.get(id) {
            return l;
        }
    }
    let base = id.split_once('-').and_then(|(lang, _)| idx.sections.get_key_value(lang).map(|(k, _)| load(k)));
    let body = idx.sections.get(id).copied().unwrap_or("");
    let loc: &'static DtLocale = Box::leak(Box::new(DtLocale::parse(id, body, base)));
    idx.parsed.lock().unwrap_or_else(|e| e.into_inner()).insert(id, loc);
    loc
}

/// The date data for `tag`, falling back to English for locales without data.
pub fn for_locale(tag: &str) -> &'static DtLocale {
    let idx = index();
    let id = number_data::find_section(tag)
        .and_then(|id| idx.sections.get_key_value(id).map(|(k, _)| *k))
        .or_else(|| idx.sections.get_key_value("en").map(|(k, _)| *k))
        .unwrap_or("en");
    load(id)
}

// ---- Day periods -------------------------------------------------------------------------

/// A flexible day period rule: a named span of minutes, or a named instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DayPeriodRule {
    Span(&'static str, u16, u16),
    At(&'static str, u16),
}

/// The CLDR day period rules of a language (`B`), or the English rules.
pub fn day_period_rules(language: &str) -> Vec<DayPeriodRule> {
    static RULES: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    let map = RULES.get_or_init(|| data::DAY_PERIOD_RULES.lines().filter_map(|l| l.split_once('\t')).collect());
    let raw = map.get(language).or_else(|| map.get("en")).copied().unwrap_or("");
    raw.split('|')
        .filter_map(|item| {
            if let Some((name, at)) = item.split_once('@') {
                return Some(DayPeriodRule::At(name, at.parse().ok()?));
            }
            let (name, span) = item.split_once('=')?;
            let (from, before) = span.split_once('-')?;
            Some(DayPeriodRule::Span(name, from.parse().ok()?, before.parse().ok()?))
        })
        .collect()
}

/// The flexible day period name (`morning1`, `noon`, ...) of a minute of the day. Spans that
/// wrap past midnight (`night1` from 21:00 before 06:00) are honoured. `noon` applies when
/// `exact_noon` holds; `midnight` is never used (ICU leaves it out as ambiguous).
pub fn day_period_of(language: &str, minute_of_day: u16, exact_noon: bool) -> Option<&'static str> {
    let rules = day_period_rules(language);
    if exact_noon && minute_of_day == 720 && rules.iter().any(|r| matches!(r, DayPeriodRule::At("noon", 720))) {
        return Some("noon");
    }
    for r in &rules {
        if let DayPeriodRule::Span(name, from, before) = *r {
            let inside = if from < before {
                minute_of_day >= from && minute_of_day < before
            } else {
                minute_of_day >= from || minute_of_day < before
            };
            if inside {
                return Some(name);
            }
        }
    }
    None
}

// ---- Metazones ---------------------------------------------------------------------------

struct MetaZones {
    zones: HashMap<&'static str, Vec<(&'static str, &'static str, &'static str)>>,
    golden: HashMap<&'static str, &'static str>,
}

fn meta_zones() -> &'static MetaZones {
    static M: OnceLock<MetaZones> = OnceLock::new();
    M.get_or_init(|| {
        let mut zones = HashMap::new();
        let mut golden = HashMap::new();
        for line in data::META_ZONES.lines() {
            let Some((zone, v)) = line.split_once('\t') else { continue };
            if zone == "@golden" {
                for item in v.split('|') {
                    if let Some((mz, z)) = item.split_once('=') {
                        golden.insert(mz, z);
                    }
                }
                continue;
            }
            let uses = v
                .split('|')
                .filter_map(|item| {
                    let mut it = item.split('@');
                    Some((it.next()?, it.next()?, it.next()?))
                })
                .collect();
            zones.insert(zone, uses);
        }
        MetaZones { zones, golden }
    })
}

/// The CLDR id under which a zone appears in the metazone table: the zone itself, or a
/// link of the same primary zone (CLDR keeps older names such as `Asia/Calcutta`).
pub fn cldr_zone_id(zone: &str) -> Option<&'static str> {
    let mz = meta_zones();
    if let Some((k, _)) = mz.zones.get_key_value(zone) {
        return Some(k);
    }
    let primary = crate::temporal::tz_links::primary_of(zone).unwrap_or(zone);
    if let Some((k, _)) = mz.zones.get_key_value(primary) {
        return Some(k);
    }
    crate::temporal::tz_links::TZ_LINKS
        .iter()
        .filter(|(_, p)| *p == primary)
        .find_map(|(link, _)| mz.zones.get_key_value(*link).map(|(k, _)| *k))
}

/// The metazone of a zone at a UTC date-time written `yyyy-MM-dd HH:mm`.
pub fn metazone_at(zone: &str, utc_stamp: &str) -> Option<&'static str> {
    let id = cldr_zone_id(zone)?;
    let uses = meta_zones().zones.get(id)?;
    uses.iter()
        .find(|(_, from, to)| (from.is_empty() || utc_stamp >= *from) && (to.is_empty() || utc_stamp < *to))
        .map(|(m, _, _)| *m)
}

/// The golden zone of a metazone (the zone whose city names the metazone generically).
pub fn golden_zone(metazone: &str) -> Option<&'static str> {
    meta_zones().golden.get(metazone).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_and_fallbacks() {
        let en = for_locale("en-US");
        assert_eq!(en.id, "en");
        assert_eq!(en.get("gregorian", "df:short"), Some("M/d/yy"));
        let gb = for_locale("en-GB");
        assert_eq!(gb.id, "en-gb");
        assert_eq!(gb.get("gregorian", "df:short"), Some("dd/MM/y"));
        // Month names come from the base language.
        assert!(gb.list("gregorian", "m:f:w").unwrap()[0] == "January");
        let he = for_locale("en");
        assert_eq!(he.get("hebrew", "ml:f:w"), Some("Adar II"));
        // The Hebrew calendar inherits its patterns from generic.
        assert!(he.get("hebrew", "df:short").is_some());
        assert!(!en.available_formats("gregorian").is_empty());
        assert_eq!(for_locale("xx").id, "en");
        assert_eq!(for_locale("zh-TW").id, "zh-hant");
    }

    #[test]
    fn day_periods_and_metazones() {
        assert_eq!(day_period_of("en", 0, true), Some("morning1"));
        assert_eq!(day_period_of("en", 22 * 60, true), Some("night1"));
        assert_eq!(day_period_of("en", 720, true), Some("noon"));
        assert_eq!(day_period_of("en", 720, false), Some("afternoon1"));
        assert_eq!(day_period_of("en", 9 * 60, true), Some("morning1"));
        assert_eq!(metazone_at("America/Los_Angeles", "2024-01-01 00:00"), Some("America_Pacific"));
        assert_eq!(metazone_at("Asia/Kolkata", "2024-01-01 00:00"), Some("India"));
        assert_eq!(golden_zone("America_Pacific"), Some("America/Los_Angeles"));
    }
}
