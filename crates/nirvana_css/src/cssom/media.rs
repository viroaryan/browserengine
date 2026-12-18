//! Media query lists for CSSOM (`MediaList`, `CSSMediaRule.media`, `@import` media,
//! `<style media>`): parsing per Media Queries 4 with canonical serialization, invalid
//! queries reading `not all`, and `appendMedium`/`deleteMedium`.

use super::syntax::{Cv, NumKind, Tok, parse_components, serialize_cvs, split_commas, trim_ws};
use super::values::{Canon, canonical};

/// The media types Media Queries 4 recognizes (others are valid but never match).
const MEDIA_TYPES: &[&str] = &["all", "print", "screen"];
/// Deprecated media types: valid, never match.
const LEGACY_TYPES: &[&str] = &["tty", "tv", "projection", "handheld", "braille", "embossed", "aural", "speech"];

/// Range media features (accept `min-`/`max-` and range syntax).
const RANGE_FEATURES: &[&str] = &[
    "width",
    "height",
    "aspect-ratio",
    "resolution",
    "color",
    "color-index",
    "monochrome",
    "device-width",
    "device-height",
    "device-aspect-ratio",
    "-webkit-device-pixel-ratio",
    "horizontal-viewport-segments",
    "vertical-viewport-segments",
];

/// Discrete media features and their allowed keyword values (empty = numeric).
const DISCRETE_FEATURES: &[(&str, &[&str])] = &[
    ("orientation", &["portrait", "landscape"]),
    ("scan", &["interlace", "progressive"]),
    ("grid", &[]),
    ("update", &["none", "slow", "fast"]),
    ("overflow-block", &["none", "scroll", "paged"]),
    ("overflow-inline", &["none", "scroll"]),
    ("color-gamut", &["srgb", "p3", "rec2020"]),
    ("pointer", &["none", "coarse", "fine"]),
    ("hover", &["none", "hover"]),
    ("any-pointer", &["none", "coarse", "fine"]),
    ("any-hover", &["none", "hover"]),
    ("prefers-reduced-motion", &["no-preference", "reduce"]),
    ("prefers-reduced-transparency", &["no-preference", "reduce"]),
    ("prefers-reduced-data", &["no-preference", "reduce"]),
    ("prefers-contrast", &["no-preference", "less", "more", "custom"]),
    ("prefers-color-scheme", &["light", "dark"]),
    ("forced-colors", &["none", "active"]),
    ("inverted-colors", &["none", "inverted"]),
    ("display-mode", &["fullscreen", "standalone", "minimal-ui", "browser", "picture-in-picture", "window-controls-overlay"]),
    ("dynamic-range", &["standard", "high"]),
    ("video-dynamic-range", &["standard", "high"]),
    ("scripting", &["none", "initial-only", "enabled"]),
    ("environment-blending", &["opaque", "additive", "subtractive"]),
    ("nav-controls", &["none", "back"]),
    ("-webkit-transform-3d", &[]),
];

/// Parses a media query list into canonical query texts (invalid ones as `not all`).
pub fn parse_media_list(text: &str) -> Vec<String> {
    let cvs = parse_components(text);
    if trim_ws(&cvs).is_empty() {
        return Vec::new();
    }
    split_commas(&cvs).into_iter().map(|q| parse_media_query(q).unwrap_or_else(|| "not all".into())).collect()
}

/// Serializes a media list (`mediaText`).
pub fn serialize_media_list(list: &[String]) -> String {
    list.join(", ")
}

/// Parses one query; `None` when invalid.
pub fn parse_media_query(cvs: &[Cv]) -> Option<String> {
    let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    if items.is_empty() {
        return None;
    }
    // `<media-condition>` form.
    if matches!(items[0], Cv::Block { open: '(', .. }) || (items[0].is_ident("not") && items.get(1).is_some_and(|c| matches!(c, Cv::Block { open: '(', .. }))) {
        return condition(&items, true);
    }
    let mut i = 0;
    let mut prefix = "";
    if items[0].is_ident("not") {
        prefix = "not ";
        i = 1;
    } else if items[0].is_ident("only") {
        prefix = "only ";
        i = 1;
    }
    let ty = items.get(i)?.ident()?.to_ascii_lowercase();
    if matches!(ty.as_str(), "not" | "only" | "and" | "or" | "layer") {
        return None;
    }
    let ty_ok = MEDIA_TYPES.contains(&ty.as_str()) || LEGACY_TYPES.contains(&ty.as_str()) || is_ident_like(&ty);
    if !ty_ok {
        return None;
    }
    i += 1;
    if i == items.len() {
        return Some(format!("{prefix}{ty}"));
    }
    if !items[i].is_ident("and") {
        return None;
    }
    let rest = condition(&items[i + 1..], false)?;
    if prefix.is_empty() && ty == "all" {
        return Some(rest);
    }
    Some(format!("{prefix}{ty} and {rest}"))
}

fn is_ident_like(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// `<media-condition>` (with `or` when `allow_or`).
fn condition(items: &[&Cv], allow_or: bool) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    if items[0].is_ident("not") {
        if items.len() != 2 {
            return None;
        }
        return Some(format!("not {}", in_parens(items[1])?));
    }
    let mut out = in_parens(items[0])?;
    let mut op: Option<&str> = None;
    let mut i = 1;
    while i < items.len() {
        let this = if items[i].is_ident("and") {
            "and"
        } else if items[i].is_ident("or") && allow_or {
            "or"
        } else {
            return None;
        };
        if op.is_some_and(|o| o != this) {
            return None;
        }
        op = Some(this);
        let next = in_parens(items.get(i + 1)?)?;
        out.push_str(&format!(" {this} {next}"));
        i += 2;
    }
    Some(out)
}

/// `<media-in-parens>`: a nested condition, a feature or `<general-enclosed>`.
fn in_parens(cv: &Cv) -> Option<String> {
    match cv {
        Cv::Block { open: '(', body } => {
            let inner: Vec<&Cv> = body.iter().filter(|c| !c.is_ws()).collect();
            if inner.is_empty() {
                return None;
            }
            if matches!(inner[0], Cv::Block { open: '(', .. }) || inner[0].is_ident("not") {
                return condition(&inner, true).map(|c| format!("({c})"));
            }
            feature(&inner).map(|f| format!("({f})"))
        }
        // `<general-enclosed>` function form is valid and never matches.
        Cv::Function { .. } => None,
        _ => None,
    }
}

fn feature_known(name: &str) -> Option<(bool, &'static [&'static str])> {
    if RANGE_FEATURES.contains(&name) {
        return Some((true, &[]));
    }
    DISCRETE_FEATURES.iter().find(|(n, _)| *n == name).map(|(_, kws)| (false, *kws))
}

/// A media feature: boolean, plain (`name: value`), or range.
fn feature(items: &[&Cv]) -> Option<String> {
    // Boolean.
    if items.len() == 1 {
        let name = items[0].ident()?.to_ascii_lowercase();
        if name.starts_with("min-") || name.starts_with("max-") {
            return None;
        }
        feature_known(&name)?;
        return Some(name);
    }
    // Plain `name: value`.
    if let Some(name) = items[0].ident()
        && items.get(1).is_some_and(|c| matches!(c, Cv::Token(Tok::Colon)))
    {
        let name = name.to_ascii_lowercase();
        let base = name.strip_prefix("min-").or_else(|| name.strip_prefix("max-"));
        let (range, kws) = feature_known(base.unwrap_or(&name))?;
        if base.is_some() && !range {
            return None;
        }
        let value = feature_value(&items[2..], range, kws, base.unwrap_or(&name))?;
        return Some(format!("{name}: {value}"));
    }
    // Range syntax: `value op name`, `name op value`, `value op name op value`.
    range_feature(items)
}

fn comparison(items: &[&Cv], i: usize) -> Option<(String, usize)> {
    let c = items.get(i)?;
    let first = match c {
        Cv::Token(Tok::Delim(ch @ ('<' | '>' | '='))) => *ch,
        _ => return None,
    };
    if first != '=' && items.get(i + 1).is_some_and(|n| n.is_delim('=')) {
        return Some((format!("{first}="), 2));
    }
    Some((first.to_string(), 1))
}

fn range_feature(items: &[&Cv]) -> Option<String> {
    // Find the feature name (the identifier that is a known range feature).
    let name_at = items.iter().position(|c| c.ident().is_some_and(|n| RANGE_FEATURES.contains(&n.to_ascii_lowercase().as_str())))?;
    let name = items[name_at].ident()?.to_ascii_lowercase();
    if name_at == 0 {
        let (op, n) = comparison(items, 1)?;
        let value = feature_value(&items[1 + n..], true, &[], &name)?;
        return Some(format!("{name} {op} {value}"));
    }
    // value op name [op value]
    let mut j = name_at;
    let (op1, n1) = {
        // Operator just before the name.
        let start = if j >= 2 && items[j - 1].is_delim('=') && matches!(items[j - 2], Cv::Token(Tok::Delim('<' | '>'))) { j - 2 } else { j - 1 };
        let (op, n) = comparison(items, start)?;
        if start + n != j {
            return None;
        }
        j = start;
        (op, n)
    };
    let _ = n1;
    let left = feature_value(&items[..j], true, &[], &name)?;
    let after = name_at + 1;
    if after == items.len() {
        return Some(format!("{left} {op1} {name}"));
    }
    let (op2, n2) = comparison(items, after)?;
    // Both operators must point the same way, and `=` cannot be chained.
    let dir = |o: &str| o.starts_with('<');
    if op1 == "=" || op2 == "=" || dir(&op1) != dir(&op2) {
        return None;
    }
    let right = feature_value(&items[after + n2..], true, &[], &name)?;
    Some(format!("{left} {op1} {name} {op2} {right}"))
}

/// Canonical text of a feature value.
fn feature_value(items: &[&Cv], range: bool, kws: &[&str], name: &str) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    // Ratios: `a / b` or a single number.
    if name.ends_with("aspect-ratio") {
        let nums: Vec<&&Cv> = items.iter().filter(|c| !c.is_delim('/')).collect();
        let slash = items.iter().filter(|c| c.is_delim('/')).count();
        let ok = nums.iter().all(|c| matches!(c, Cv::Token(Tok::Number { value, .. }) if *value >= 0.0));
        if !ok || slash > 1 || nums.len() != slash + 1 {
            return None;
        }
        let a = num(nums[0])?;
        let b = if slash == 1 { num(nums[1])? } else { "1".into() };
        return Some(format!("{a} / {b}"));
    }
    if items.len() != 1 {
        return None;
    }
    let c = items[0];
    if !kws.is_empty() {
        let k = c.ident()?.to_ascii_lowercase();
        return if kws.contains(&k.as_str()) { Some(k) } else { None };
    }
    let text = canonical(std::slice::from_ref(c), Canon::Standard);
    let ok = match c {
        Cv::Token(Tok::Number { value, kind, .. }) => {
            // Unitless zero lengths, integer features (`color`, `grid`), pixel ratio.
            (*value == 0.0 && range)
                || matches!(name, "color" | "color-index" | "monochrome" | "grid" | "horizontal-viewport-segments" | "vertical-viewport-segments") && *kind == NumKind::Integer && *value >= 0.0
                || name == "-webkit-device-pixel-ratio"
                || name == "-webkit-transform-3d"
        }
        Cv::Token(Tok::Dimension { unit, .. }) => {
            let u = unit.to_ascii_lowercase();
            if name == "resolution" {
                matches!(u.as_str(), "dpi" | "dpcm" | "dppx" | "x")
            } else {
                super::values::matches_single(super::values::DataType::Length, c) && u != "fr"
            }
        }
        Cv::Function { name: f, .. } => matches!(f.to_ascii_lowercase().as_str(), "calc" | "min" | "max" | "clamp"),
        _ => false,
    };
    ok.then_some(text)
}

fn num(c: &Cv) -> Option<String> {
    match c {
        Cv::Token(Tok::Number { value, .. }) => Some(super::syntax::format_number(*value)),
        _ => None,
    }
}

/// `MediaList` state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaList {
    pub queries: Vec<String>,
}

/// Why `deleteMedium` failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotFound;

impl MediaList {
    pub fn parse(text: &str) -> Self {
        Self { queries: parse_media_list(text) }
    }

    pub fn media_text(&self) -> String {
        serialize_media_list(&self.queries)
    }

    pub fn set_media_text(&mut self, text: &str) {
        self.queries = parse_media_list(text);
    }

    /// `appendMedium(medium)`: parse one query; ignored if invalid or present.
    pub fn append_medium(&mut self, medium: &str) {
        let list = parse_media_list(medium);
        if list.len() != 1 || list[0] == "not all" && !medium.trim().eq_ignore_ascii_case("not all") {
            return;
        }
        if !self.queries.contains(&list[0]) {
            self.queries.push(list[0].clone());
        }
    }

    /// `deleteMedium(medium)`: removes every equal query.
    pub fn delete_medium(&mut self, medium: &str) -> Result<(), NotFound> {
        let list = parse_media_list(medium);
        if list.len() != 1 {
            return Err(NotFound);
        }
        let before = self.queries.len();
        self.queries.retain(|q| *q != list[0]);
        if self.queries.len() == before { Err(NotFound) } else { Ok(()) }
    }
}

/// Normalized text of an `@supports` / `@container` prelude (`conditionText`).
pub fn condition_text(prelude: &[Cv]) -> String {
    serialize_cvs(prelude)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> String {
        serialize_media_list(&parse_media_list(s))
    }

    #[test]
    fn media_queries_serialize_canonically() {
        assert_eq!(q("SCREEN"), "screen");
        assert_eq!(q("screen, print"), "screen, print");
        assert_eq!(q("all and (MIN-WIDTH: 100PX)"), "(min-width: 100px)");
        assert_eq!(q("only screen and (color)"), "only screen and (color)");
        assert_eq!(q("not print and (max-width:.5em)"), "not print and (max-width: 0.5em)");
        assert_eq!(q("(width >= 600px)"), "(width >= 600px)");
        assert_eq!(q("(400px<width<=700px)"), "(400px < width <= 700px)");
        assert_eq!(q("(aspect-ratio: 16/9)"), "(aspect-ratio: 16 / 9)");
        assert_eq!(q("(orientation: PORTRAIT)"), "(orientation: portrait)");
        assert_eq!(q("not ((color) and (hover))"), "not ((color) and (hover))");
        assert_eq!(q("(color) or (hover)"), "(color) or (hover)");
        assert_eq!(q(""), "");
    }

    #[test]
    fn invalid_queries_read_not_all() {
        assert_eq!(q("screen and"), "not all");
        assert_eq!(q("(bogus-feature)"), "not all");
        assert_eq!(q("(min-orientation: portrait)"), "not all");
        assert_eq!(q("screen, @foo"), "screen, not all");
        assert_eq!(q("(color) and (hover) or (grid)"), "not all");
        assert_eq!(q("(width: 10)"), "not all");
    }

    #[test]
    fn media_list_mutation() {
        let mut m = MediaList::parse("screen");
        m.append_medium("print");
        m.append_medium("screen");
        assert_eq!(m.media_text(), "screen, print");
        assert!(m.delete_medium("screen").is_ok());
        assert_eq!(m.delete_medium("screen"), Err(NotFound));
        assert_eq!(m.media_text(), "print");
    }
}
