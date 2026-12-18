//! Unicode locale identifiers (UTS #35) as ECMA-402 uses them.
//!
//! - [`parse`] checks the `unicode_locale_id` grammar (`IsStructurallyValidLanguageTag`):
//!   no duplicate variants, no duplicate singletons, well-formed `-u-`, `-t-`, other and
//!   private-use extensions.
//! - [`canonicalize`] produces the canonical form (`CanonicalizeUnicodeLocaleId`): case
//!   normalisation, CLDR alias replacement for language, script, region and variant
//!   subtags (including the complex region replacements that consult likely subtags),
//!   sorted variants, sorted and de-duplicated extension keywords, BCP 47 value aliases
//!   (`islamicc` -> `islamic-civil`, `eire` -> `iedub`, `yes` -> `true`, ...) and
//!   canonical `-t-` extensions.
//! - [`add_likely_subtags`] / [`remove_likely_subtags`] implement UTS #35 §4.3 on top of
//!   CLDR likely subtags (used by `Intl.Locale.prototype.maximize` / `minimize`).
//!
//! The CLDR tables live in [`super::locale_data`] as packed strings and are parsed into
//! hash maps the first time they are needed.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::locale_data as data;

/// `unicode_language_id`: language, optional script and region, sorted variants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LanguageId {
    pub language: String,
    pub script: Option<String>,
    pub region: Option<String>,
    pub variants: Vec<String>,
}

/// A parsed `unicode_locale_id`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocaleId {
    pub id: LanguageId,
    /// `-u-` attributes (before the first key).
    pub attributes: Vec<String>,
    /// `-u-` keywords in source order; the value is `""` for a key with no type.
    pub keywords: Vec<(String, String)>,
    /// Whether a `-u-` extension was present at all.
    pub has_unicode_ext: bool,
    /// `-t-` extension: the transformed-content language and its fields.
    pub tlang: Option<LanguageId>,
    pub tfields: Vec<(String, String)>,
    pub has_transform_ext: bool,
    /// Other extensions (`a`, `b`, ...): singleton and the rest of the subtags.
    pub others: Vec<(char, String)>,
    /// Private use subtags after `-x-`, joined with `-`.
    pub private_use: Option<String>,
}

fn is_alpha(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphabetic())
}
fn is_digit(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}
fn is_alnum(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_alphanumeric())
}
fn len_in(s: &str, lo: usize, hi: usize) -> bool {
    (lo..=hi).contains(&s.len())
}

/// `unicode_language_subtag`: 2-3 or 5-8 letters.
fn is_language(s: &str) -> bool {
    is_alpha(s) && (len_in(s, 2, 3) || len_in(s, 5, 8))
}
fn is_script(s: &str) -> bool {
    s.len() == 4 && is_alpha(s)
}
fn is_region(s: &str) -> bool {
    (s.len() == 2 && is_alpha(s)) || (s.len() == 3 && is_digit(s))
}
/// `unicode_variant_subtag`: 5-8 alphanumerics, or a digit then 3 alphanumerics.
fn is_variant(s: &str) -> bool {
    is_alnum(s) && (len_in(s, 5, 8) || (s.len() == 4 && s.as_bytes()[0].is_ascii_digit()))
}
/// `-u-` key: alphanumeric then a letter.
fn is_ukey(s: &str) -> bool {
    s.len() == 2 && s.as_bytes()[0].is_ascii_alphanumeric() && s.as_bytes()[1].is_ascii_alphabetic()
}
/// `-t-` key: a letter then a digit.
fn is_tkey(s: &str) -> bool {
    s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1].is_ascii_digit()
}
/// `type` / `attribute` / `tvalue` subtag: 3-8 alphanumerics.
fn is_type_subtag(s: &str) -> bool {
    is_alnum(s) && len_in(s, 3, 8)
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (i, ch) in s.chars().enumerate() {
        if i == 0 {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

/// Parses a `unicode_language_id` from `parts[*i..]`, lowercasing everything (case is
/// fixed later). Returns `None` when the first subtag is not a language subtag.
fn parse_language_id(parts: &[&str], i: &mut usize, allow_variants: bool) -> Option<LanguageId> {
    let lang = parts.get(*i)?;
    if !is_language(lang) {
        return None;
    }
    let mut id = LanguageId { language: lang.to_ascii_lowercase(), ..Default::default() };
    *i += 1;
    if let Some(s) = parts.get(*i)
        && is_script(s)
    {
        id.script = Some(s.to_ascii_lowercase());
        *i += 1;
    }
    if let Some(r) = parts.get(*i)
        && is_region(r)
    {
        id.region = Some(r.to_ascii_lowercase());
        *i += 1;
    }
    if allow_variants {
        while let Some(v) = parts.get(*i)
            && is_variant(v)
        {
            id.variants.push(v.to_ascii_lowercase());
            *i += 1;
        }
    }
    Some(id)
}

fn has_duplicate(v: &[String]) -> bool {
    let mut sorted: Vec<&String> = v.iter().collect();
    sorted.sort();
    sorted.windows(2).any(|w| w[0] == w[1])
}

/// Parses `tag` per `IsStructurallyValidLanguageTag`. All subtags come back lowercase.
pub fn parse(tag: &str) -> Option<LocaleId> {
    if tag.is_empty() || !tag.is_ascii() {
        return None;
    }
    let parts: Vec<&str> = tag.split('-').collect();
    if parts.iter().any(|p| p.is_empty() || p.len() > 8 || !is_alnum(p)) {
        return None;
    }
    let mut i = 0;
    let id = parse_language_id(&parts, &mut i, true)?;
    if has_duplicate(&id.variants) {
        return None;
    }
    let mut loc = LocaleId { id, ..Default::default() };
    let mut seen_singletons: Vec<char> = Vec::new();
    while i < parts.len() {
        let singleton = parts[i];
        if singleton.len() != 1 {
            return None;
        }
        let c = singleton.as_bytes()[0].to_ascii_lowercase() as char;
        if seen_singletons.contains(&c) {
            return None;
        }
        seen_singletons.push(c);
        i += 1;
        match c {
            'x' => {
                if i >= parts.len() {
                    return None;
                }
                let rest: Vec<String> = parts[i..].iter().map(|p| p.to_ascii_lowercase()).collect();
                loc.private_use = Some(rest.join("-"));
                return Some(loc);
            }
            'u' => {
                loc.has_unicode_ext = true;
                let start = i;
                while let Some(p) = parts.get(i)
                    && is_type_subtag(p)
                {
                    loc.attributes.push(p.to_ascii_lowercase());
                    i += 1;
                }
                while let Some(k) = parts.get(i)
                    && is_ukey(k)
                {
                    i += 1;
                    let mut vals: Vec<String> = Vec::new();
                    while let Some(v) = parts.get(i)
                        && is_type_subtag(v)
                    {
                        vals.push(v.to_ascii_lowercase());
                        i += 1;
                    }
                    loc.keywords.push((k.to_ascii_lowercase(), vals.join("-")));
                }
                if i == start {
                    return None;
                }
            }
            't' => {
                loc.has_transform_ext = true;
                let start = i;
                if let Some(t) = parse_language_id(&parts, &mut i, true) {
                    if has_duplicate(&t.variants) {
                        return None;
                    }
                    loc.tlang = Some(t);
                }
                while let Some(k) = parts.get(i)
                    && is_tkey(k)
                {
                    i += 1;
                    let mut vals: Vec<String> = Vec::new();
                    while let Some(v) = parts.get(i)
                        && is_type_subtag(v)
                    {
                        vals.push(v.to_ascii_lowercase());
                        i += 1;
                    }
                    if vals.is_empty() {
                        return None;
                    }
                    loc.tfields.push((k.to_ascii_lowercase(), vals.join("-")));
                }
                if i == start {
                    return None;
                }
            }
            _ => {
                let start = i;
                while let Some(p) = parts.get(i)
                    && len_in(p, 2, 8)
                {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                let rest: Vec<String> = parts[start..i].iter().map(|p| p.to_ascii_lowercase()).collect();
                loc.others.push((c, rest.join("-")));
            }
        }
    }
    Some(loc)
}

/// `IsStructurallyValidLanguageTag`.
pub fn is_structurally_valid(tag: &str) -> bool {
    parse(tag).is_some()
}

// ---- CLDR tables -----------------------------------------------------------------------

struct Tables {
    language: HashMap<&'static str, &'static str>,
    script: HashMap<&'static str, &'static str>,
    territory: HashMap<&'static str, &'static str>,
    variant: HashMap<&'static str, &'static str>,
    subdivision: HashMap<&'static str, &'static str>,
    likely: HashMap<&'static str, &'static str>,
    value_alias: HashMap<&'static str, &'static str>,
    key_types: HashMap<&'static str, &'static str>,
    time_zones: HashMap<&'static str, &'static str>,
    week: HashMap<&'static str, &'static str>,
    time: HashMap<&'static str, &'static str>,
    calendars: HashMap<&'static str, &'static str>,
    currency_digits: HashMap<&'static str, &'static str>,
    numbering: HashMap<&'static str, &'static str>,
    default_numbering: HashMap<&'static str, &'static str>,
    native_numbering: HashMap<&'static str, &'static str>,
}

fn unpack(s: &'static str) -> HashMap<&'static str, &'static str> {
    s.split_ascii_whitespace()
        .filter_map(|e| e.split_once('>'))
        .collect()
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| Tables {
        language: unpack(data::LANGUAGE_ALIASES),
        script: unpack(data::SCRIPT_ALIASES),
        territory: unpack(data::TERRITORY_ALIASES),
        variant: unpack(data::VARIANT_ALIASES),
        subdivision: unpack(data::SUBDIVISION_ALIASES),
        likely: unpack(data::LIKELY_SUBTAGS),
        value_alias: unpack(data::KEY_VALUE_ALIASES),
        key_types: unpack(data::KEY_TYPES),
        time_zones: unpack(data::TIME_ZONES),
        week: unpack(data::WEEK_DATA),
        time: unpack(data::TIME_DATA),
        calendars: unpack(data::CALENDAR_PREFERENCES),
        currency_digits: unpack(data::CURRENCY_DIGITS),
        numbering: unpack(data::NUMBERING_SYSTEM_DIGITS),
        default_numbering: unpack(data::DEFAULT_NUMBERING_SYSTEMS),
        native_numbering: unpack(data::NATIVE_NUMBERING_SYSTEMS),
    })
}

// ---- Alias replacement (UTS #35 Annex C) -------------------------------------------------

/// Splits a replacement tag such as `sr-Latn` or `und-AX` into a lowercase language id.
fn split_replacement(rep: &str) -> LanguageId {
    let parts: Vec<&str> = rep.split('-').collect();
    let mut i = 0;
    parse_language_id(&parts, &mut i, true).unwrap_or_default()
}

/// Applies one languageAlias rule. `matched_region` / `matched_variants` are the source
/// fields that the rule's type matched: those are replaced, everything else in the
/// replacement is only filled in where the source has no value.
fn apply_language_rule(id: &mut LanguageId, rep: &str, matched_region: bool, matched_variants: &[String]) {
    let r = split_replacement(rep);
    if r.language != "und" {
        id.language = r.language;
    }
    if id.script.is_none() {
        id.script = r.script;
    }
    if matched_region {
        id.region = r.region;
    } else if id.region.is_none() {
        id.region = r.region;
    }
    id.variants.retain(|v| !matched_variants.contains(v));
    for v in r.variants {
        if !id.variants.contains(&v) {
            id.variants.push(v);
        }
    }
    id.variants.sort();
}

/// Finds and applies the best languageAlias rule; returns whether anything changed.
fn replace_language_alias(id: &mut LanguageId) -> bool {
    let t = tables();
    // 1. language + region (`sgn-GR` -> `gss`).
    if let Some(region) = id.region.clone() {
        let key = format!("{}-{}", id.language, region);
        if let Some(rep) = t.language.get(key.as_str()) {
            apply_language_rule(id, rep, true, &[]);
            return true;
        }
    }
    // 2. language (or `und`) + one or two variants, two-variant rules first.
    let vars = id.variants.clone();
    for lang in [id.language.clone(), "und".to_string()] {
        for (a, va) in vars.iter().enumerate() {
            for vb in vars.iter().skip(a + 1) {
                let key = format!("{lang}-{va}-{vb}");
                if let Some(rep) = t.language.get(key.as_str()) {
                    apply_language_rule(id, rep, false, &[va.clone(), vb.clone()]);
                    return true;
                }
            }
        }
        for v in &vars {
            let key = format!("{lang}-{v}");
            if let Some(rep) = t.language.get(key.as_str()) {
                apply_language_rule(id, rep, false, std::slice::from_ref(v));
                return true;
            }
        }
    }
    // 3. language alone.
    if let Some(rep) = t.language.get(id.language.as_str()) {
        let before = id.clone();
        apply_language_rule(id, rep, false, &[]);
        return *id != before;
    }
    false
}

/// Region replacement for `territoryAlias`. With several candidates, the region that likely
/// subtags give for the language and script is used when it is one of them.
fn replace_region_alias(id: &mut LanguageId) -> bool {
    let Some(region) = id.region.clone() else { return false };
    let Some(rep) = tables().territory.get(region.as_str()) else { return false };
    let candidates: Vec<&str> = rep.split('+').collect();
    let mut chosen = candidates[0].to_ascii_lowercase();
    if candidates.len() > 1 {
        let probe = LanguageId { language: id.language.clone(), script: id.script.clone(), region: None, variants: Vec::new() };
        if let Some(max) = add_likely(&probe)
            && let Some(r) = max.region
            && candidates.iter().any(|c| c.eq_ignore_ascii_case(&r))
        {
            chosen = r;
        }
    }
    if chosen == region {
        return false;
    }
    id.region = Some(chosen);
    true
}

fn replace_aliases(id: &mut LanguageId) {
    id.variants.sort();
    let t = tables();
    for _ in 0..16 {
        let mut changed = replace_language_alias(id);
        if let Some(s) = id.script.clone()
            && let Some(rep) = t.script.get(s.as_str())
        {
            id.script = Some(rep.to_ascii_lowercase());
            changed = true;
        }
        if replace_region_alias(id) {
            changed = true;
        }
        let mut new_vars = Vec::with_capacity(id.variants.len());
        for v in &id.variants {
            match t.variant.get(v.as_str()) {
                Some(rep) => {
                    new_vars.push(rep.to_ascii_lowercase());
                    changed = true;
                }
                None => new_vars.push(v.clone()),
            }
        }
        new_vars.sort();
        new_vars.dedup();
        id.variants = new_vars;
        if !changed {
            break;
        }
    }
}

/// Canonical form of a lowercase language id (aliases replaced, variants sorted).
fn canonical_language_id(mut id: LanguageId) -> LanguageId {
    replace_aliases(&mut id);
    id
}

fn language_id_string(id: &LanguageId, out: &mut String) {
    out.push_str(&id.language);
    if let Some(s) = &id.script {
        out.push('-');
        out.push_str(&title_case(s));
    }
    if let Some(r) = &id.region {
        out.push('-');
        out.push_str(&r.to_ascii_uppercase());
    }
    for v in &id.variants {
        out.push('-');
        out.push_str(v);
    }
}

/// Lowercase language-id string, as used inside a `-t-` extension.
fn language_id_lower(id: &LanguageId) -> String {
    let mut s = String::new();
    language_id_string(id, &mut s);
    s.to_ascii_lowercase()
}

/// Canonical type value for a `-u-` or `-t-` key.
fn canonical_value(ext: char, key: &str, value: &str) -> String {
    let t = tables();
    if ext == 'u' && value == "true" {
        return String::new();
    }
    let lookup = format!("{ext}:{key}:{value}");
    if let Some(v) = t.value_alias.get(lookup.as_str()) {
        let v = if ext == 'u' && *v == "true" { "" } else { v };
        return v.to_string();
    }
    if ext == 'u' && (key == "rg" || key == "sd") {
        if let Some(rep) = t.subdivision.get(value) {
            return rep.split('+').next().unwrap_or(value).to_string();
        }
    }
    value.to_string()
}

/// `CanonicalizeUnicodeLocaleId`: the canonical string form of a parsed locale.
pub fn to_canonical_string(loc: &LocaleId) -> String {
    let id = canonical_language_id(loc.id.clone());
    let mut out = String::new();
    language_id_string(&id, &mut out);

    let mut ext: Vec<(char, String)> = Vec::new();
    if loc.has_unicode_ext {
        let mut attrs = loc.attributes.clone();
        attrs.sort();
        attrs.dedup();
        let mut kws: Vec<(String, String)> = Vec::new();
        for (k, v) in &loc.keywords {
            if kws.iter().any(|(k2, _)| k2 == k) {
                continue;
            }
            kws.push((k.clone(), canonical_value('u', k, v)));
        }
        kws.sort_by(|a, b| a.0.cmp(&b.0));
        let mut s = attrs.join("-");
        for (k, v) in kws {
            if !s.is_empty() {
                s.push('-');
            }
            s.push_str(&k);
            if !v.is_empty() {
                s.push('-');
                s.push_str(&v);
            }
        }
        if !s.is_empty() {
            ext.push(('u', s));
        }
    }
    if loc.has_transform_ext {
        let mut s = String::new();
        if let Some(tl) = &loc.tlang {
            s.push_str(&language_id_lower(&canonical_language_id(tl.clone())));
        }
        let mut fields: Vec<(String, String)> = Vec::new();
        for (k, v) in &loc.tfields {
            if fields.iter().any(|(k2, _)| k2 == k) {
                continue;
            }
            fields.push((k.clone(), canonical_value('t', k, v)));
        }
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, v) in fields {
            if !s.is_empty() {
                s.push('-');
            }
            s.push_str(&k);
            s.push('-');
            s.push_str(&v);
        }
        ext.push(('t', s));
    }
    for (c, s) in &loc.others {
        ext.push((*c, s.clone()));
    }
    ext.sort_by_key(|e| e.0);
    for (c, s) in ext {
        out.push('-');
        out.push(c);
        out.push('-');
        out.push_str(&s);
    }
    if let Some(p) = &loc.private_use {
        out.push_str("-x-");
        out.push_str(p);
    }
    out
}

/// `CanonicalizeUnicodeLocaleId(tag)`, or `None` when `tag` is not structurally valid.
pub fn canonicalize(tag: &str) -> Option<String> {
    parse(tag).map(|l| to_canonical_string(&l))
}

// ---- Likely subtags (UTS #35 §4.3) ----------------------------------------------------------

fn add_likely(id: &LanguageId) -> Option<LanguageId> {
    let t = tables();
    let lang = id.language.as_str();
    let mut keys: Vec<String> = Vec::new();
    if let (Some(s), Some(r)) = (&id.script, &id.region) {
        keys.push(format!("{lang}-{s}-{r}"));
    }
    if let Some(r) = &id.region {
        keys.push(format!("{lang}-{r}"));
    }
    if let Some(s) = &id.script {
        keys.push(format!("{lang}-{s}"));
    }
    keys.push(lang.to_string());
    if lang != "und" {
        if let (Some(s), Some(r)) = (&id.script, &id.region) {
            keys.push(format!("und-{s}-{r}"));
        }
        if let Some(r) = &id.region {
            keys.push(format!("und-{r}"));
        }
        if let Some(s) = &id.script {
            keys.push(format!("und-{s}"));
        }
    }
    for k in &keys {
        if let Some(m) = t.likely.get(k.as_str()) {
            let found = split_replacement(m);
            return Some(LanguageId {
                language: if lang == "und" { found.language } else { id.language.clone() },
                script: id.script.clone().or(found.script),
                region: id.region.clone().or(found.region),
                variants: id.variants.clone(),
            });
        }
    }
    None
}

/// Splits a canonical tag into its language id and the remainder (`-u-...` etc.).
fn split_tag(tag: &str) -> Option<(LanguageId, String)> {
    let loc = parse(tag)?;
    let mut base = String::new();
    language_id_string(&loc.id, &mut base);
    let rest = tag.get(base.len()..).unwrap_or("").to_string();
    Some((loc.id, rest))
}

/// UTS #35 "Add Likely Subtags" on a canonical tag; extensions are kept. A tag that likely
/// subtags cannot expand comes back unchanged.
pub fn add_likely_subtags(tag: &str) -> String {
    let Some((id, rest)) = split_tag(tag) else { return tag.to_string() };
    match add_likely(&id) {
        Some(max) => {
            let mut s = String::new();
            language_id_string(&max, &mut s);
            s + &rest
        }
        None => tag.to_string(),
    }
}

/// UTS #35 "Remove Likely Subtags" (favouring the region) on a canonical tag.
pub fn remove_likely_subtags(tag: &str) -> String {
    let Some((id, rest)) = split_tag(tag) else { return tag.to_string() };
    let bare = LanguageId { variants: Vec::new(), ..id.clone() };
    let Some(max) = add_likely(&bare) else { return tag.to_string() };
    let trials = [
        LanguageId { language: max.language.clone(), ..Default::default() },
        LanguageId { language: max.language.clone(), region: max.region.clone(), ..Default::default() },
        LanguageId { language: max.language.clone(), script: max.script.clone(), ..Default::default() },
    ];
    let mut chosen = max.clone();
    for trial in trials {
        if add_likely(&trial).as_ref() == Some(&max) {
            chosen = trial;
            break;
        }
    }
    chosen.variants = id.variants;
    let mut s = String::new();
    language_id_string(&chosen, &mut s);
    s + &rest
}

// ---- Locale info lookups ------------------------------------------------------------------

/// Week data for a region: (first day 1..=7, minimal days, weekend start, weekend end).
pub fn week_info(region: &str) -> (u8, u8, u8, u8) {
    let t = tables();
    let r = region.to_ascii_lowercase();
    let v = t.week.get(r.as_str()).or_else(|| t.week.get("001")).copied().unwrap_or("1167");
    let d: Vec<u8> = v.bytes().map(|b| b - b'0').collect();
    (d[0], d[1], d[2], d[3])
}

/// Hour cycles a region (or `lang-REGION`) uses, preferred first, as `h11`..`h24`.
pub fn hour_cycles(language: &str, region: &str) -> Vec<&'static str> {
    let t = tables();
    let key = format!("{}-{}", language, region).to_ascii_lowercase();
    let reg = region.to_ascii_lowercase();
    let v = t
        .time
        .get(key.as_str())
        .or_else(|| t.time.get(reg.as_str()))
        .or_else(|| t.time.get("001"))
        .copied()
        .unwrap_or("H+H+h");
    let mut out: Vec<&'static str> = Vec::new();
    for f in v.split('+') {
        let hc = match f.trim_end_matches(['b', 'B']) {
            "h" => "h12",
            "H" => "h23",
            "K" => "h11",
            "k" => "h24",
            _ => continue,
        };
        if !out.contains(&hc) {
            out.push(hc);
        }
    }
    out
}

/// Calendars preferred in a region, most preferred first.
pub fn calendars_for_region(region: &str) -> Vec<&'static str> {
    let t = tables();
    let r = region.to_ascii_lowercase();
    t.calendars
        .get(r.as_str())
        .or_else(|| t.calendars.get("001"))
        .map(|v| v.split('+').collect())
        .unwrap_or_else(|| vec!["gregory"])
}

/// IANA time zones in a region, sorted (canonical names from CLDR's BCP 47 data).
pub fn time_zones_for_region(region: &str) -> Vec<&'static str> {
    let t = tables();
    let r = region.to_ascii_lowercase();
    let mut out: Vec<&'static str> = t
        .time_zones
        .iter()
        .filter(|(id, iana)| id.len() > 2 && id.starts_with(r.as_str()) && iana.contains('/'))
        .filter_map(|(_, iana)| iana.split(',').next())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The canonical IANA name for a time zone identifier (case-insensitive), or `None`.
pub fn canonical_time_zone(name: &str) -> Option<&'static str> {
    let t = tables();
    for iana in t.time_zones.values() {
        if iana.split(',').any(|z| z.eq_ignore_ascii_case(name)) {
            return iana.split(',').next();
        }
    }
    None
}

/// Non-deprecated BCP 47 types for `ext:key` (for example `u:ca`, `u:co`, `u:nu`).
pub fn key_types(ext_key: &str) -> Vec<&'static str> {
    tables().key_types.get(ext_key).map(|v| v.split('+').collect()).unwrap_or_default()
}

/// ISO 4217 minor unit digits (2 when CLDR lists none).
pub fn currency_minor_digits(code: &str) -> u32 {
    let c = code.to_ascii_lowercase();
    tables().currency_digits.get(c.as_str()).and_then(|d| d.parse().ok()).unwrap_or(2)
}

/// The ten digits (0 to 9) of a numeric CLDR numbering system such as `deva` or `thai`.
pub fn numbering_system_digits(nu: &str) -> Option<[char; 10]> {
    let digits = tables().numbering.get(nu)?;
    let mut out = ['0'; 10];
    for (i, ch) in digits.chars().enumerate().take(10) {
        out[i] = ch;
    }
    Some(out)
}

/// The CLDR default numbering system of a locale (`ar-SA` -> `arab`, `hi` -> `latn`), found by
/// truncating the lowercase tag one subtag at a time.
pub fn default_numbering_system(tag: &str) -> &'static str {
    chain_lookup(&tables().default_numbering, tag).unwrap_or("latn")
}

/// The CLDR native numbering system of a locale when it differs from the default
/// (`hi` -> `deva`, `ar` -> `arab`, `ar-SA` -> none because its default is already `arab`).
pub fn native_numbering_system(tag: &str) -> Option<&'static str> {
    let native = chain_lookup(&tables().native_numbering, tag)?;
    (native != default_numbering_system(tag)).then_some(native)
}

/// Looks `tag` up in a table keyed by lowercase locale ids, dropping extensions, then trying the
/// tag without its script, then truncating one subtag at a time (`ar-arab-sa` -> `ar-sa` -> `ar`).
fn chain_lookup(map: &HashMap<&'static str, &'static str>, tag: &str) -> Option<&'static str> {
    let mut t = tag.to_ascii_lowercase();
    if let Some(i) = t.find("-u-").or_else(|| t.find("-x-")).or_else(|| t.find("-t-")) {
        t.truncate(i);
    }
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() >= 3 && parts[1].len() == 4 {
        let no_script = format!("{}-{}", parts[0], parts[2..].join("-"));
        if let Some(nu) = map.get(t.as_str()).or_else(|| map.get(no_script.as_str())) {
            return Some(nu);
        }
    }
    loop {
        if let Some(nu) = map.get(t.as_str()) {
            return Some(nu);
        }
        match t.rfind('-') {
            Some(i) => t.truncate(i),
            None => return None,
        }
    }
}

/// All numeric numbering systems, sorted.
pub fn numbering_systems() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = tables().numbering.keys().copied().collect();
    v.sort_unstable();
    v
}

/// Canonical value for one `-u-` keyword (used by `Intl.Locale` options and `ResolveLocale`).
pub fn canonical_unicode_value(key: &str, value: &str) -> String {
    canonical_value('u', &key.to_ascii_lowercase(), &value.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(tag: &str) -> String {
        canonicalize(tag).unwrap_or_else(|| format!("<invalid {tag}>"))
    }

    #[test]
    fn case_and_order() {
        assert_eq!(c("DE-de"), "de-DE");
        assert_eq!(c("sl-rozaj-biske-1994"), "sl-1994-biske-rozaj");
        assert_eq!(c("cmn-hans-cn-u-ca-t-ca-x-t-u"), "zh-Hans-CN-t-ca-u-ca-x-t-u");
        assert_eq!(c("en-x-u-foo-a-bar"), "en-x-u-foo-a-bar");
        assert_eq!(c("da-u-attr-co-search"), "da-u-attr-co-search");
    }

    #[test]
    fn language_aliases() {
        assert_eq!(c("sh"), "sr-Latn");
        assert_eq!(c("sh-Cyrl"), "sr-Cyrl");
        assert_eq!(c("cnr-BA"), "sr-BA");
        assert_eq!(c("sgn-GR"), "gss");
        assert_eq!(c("art-lojban"), "jbo");
        assert_eq!(c("hy-arevela"), "hy");
        assert_eq!(c("hy-arevmda"), "hyw");
        assert_eq!(c("ja-latn-hepburn-heploc"), "ja-Latn-alalc97");
        assert_eq!(c("aar-x-private"), "aa-x-private");
        assert_eq!(c("de-DD"), "de-DE");
    }

    #[test]
    fn complex_regions() {
        assert_eq!(c("ru-SU"), "ru-RU");
        assert_eq!(c("hy-810"), "hy-AM");
        assert_eq!(c("und-Armn-SU"), "und-Armn-AM");
        assert_eq!(c("sr-Latn-CS"), "sr-Latn-RS");
        assert_eq!(c("az-NT"), "az-SA");
    }

    #[test]
    fn extension_values() {
        assert_eq!(c("en-u-ca-islamicc"), "en-u-ca-islamic-civil");
        assert_eq!(c("en-u-tz-eire"), "en-u-tz-iedub");
        assert_eq!(c("en-u-kb-yes"), "en-u-kb");
        assert_eq!(c("en-u-ks-primary"), "en-u-ks-level1");
        assert_eq!(c("en-u-rg-cn11"), "en-u-rg-cnbj");
        assert_eq!(c("DE-T-M0-DIN-K0-QWERTZ"), "de-t-k0-qwertz-m0-din");
        assert_eq!(c("en-t-iw"), "en-t-he");
        assert_eq!(c("und-Latn-t-und-hani-m0-names"), "und-Latn-t-und-hani-m0-prprname");
    }

    #[test]
    fn invalid_tags() {
        for bad in ["", "i-klingon", "en-gb-oed", "x-private", "de-1996-1996", "en-u", "en-t", "en-a-b",
            "de-a-foo-a-bar", "en-u-ca-", "abcd", "en_US", "en-x"] {
            assert!(canonicalize(bad).is_none(), "{bad} should be invalid");
        }
    }

    #[test]
    fn likely_subtags() {
        assert_eq!(add_likely_subtags("en"), "en-Latn-US");
        assert_eq!(add_likely_subtags("und"), "en-Latn-US");
        assert_eq!(add_likely_subtags("und-RS"), "sr-Cyrl-RS");
        assert_eq!(add_likely_subtags("zh-TW"), "zh-Hant-TW");
        assert_eq!(add_likely_subtags("en-u-ca-gregory"), "en-Latn-US-u-ca-gregory");
        assert_eq!(remove_likely_subtags("en-Latn-US"), "en");
        assert_eq!(remove_likely_subtags("zh-Hant-TW"), "zh-TW");
        assert_eq!(remove_likely_subtags("sr-Cyrl-RS"), "sr");
    }

    #[test]
    fn locale_info() {
        assert_eq!(week_info("US").0, 7);
        assert_eq!(week_info("DE").0, 1);
        assert_eq!(hour_cycles("en", "US")[0], "h12");
        assert_eq!(hour_cycles("de", "DE")[0], "h23");
        assert!(time_zones_for_region("IN").contains(&"Asia/Calcutta") || time_zones_for_region("IN").contains(&"Asia/Kolkata"));
        assert_eq!(currency_minor_digits("JPY"), 0);
        assert_eq!(currency_minor_digits("USD"), 2);
        assert_eq!(numbering_system_digits("thai").unwrap()[3], '\u{0E53}');
        assert!(numbering_systems().contains(&"latn"));
    }

    #[test]
    fn default_and_native_numbering_follow_cldr() {
        assert_eq!(default_numbering_system("en"), "latn");
        assert_eq!(default_numbering_system("ar"), "latn");
        assert_eq!(default_numbering_system("ar-SA"), "arab");
        assert_eq!(default_numbering_system("ar-Arab-SA"), "arab");
        assert_eq!(default_numbering_system("ar-SA-u-nu-latn"), "arab");
        assert_eq!(default_numbering_system("bn"), "beng");
        assert_eq!(default_numbering_system("mr-IN"), "deva");
        assert_eq!(default_numbering_system("fa"), "arabext");
        assert_eq!(default_numbering_system("hi"), "latn");
        assert_eq!(native_numbering_system("hi"), Some("deva"));
        assert_eq!(native_numbering_system("ar"), Some("arab"));
        assert_eq!(native_numbering_system("ar-SA"), None);
        assert_eq!(native_numbering_system("en"), None);
    }
}
