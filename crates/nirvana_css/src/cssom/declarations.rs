//! CSS declaration blocks (CSSOM §6.6, `CSSStyleDeclaration`'s backing store): an
//! ordered list of longhand and custom-property declarations, with shorthand-aware
//! `setProperty`, `getPropertyValue`, `removeProperty` and `cssText`.

use super::properties::{Property, all_longhands, canonical_name, lookup, parse_longhand_value, shorthands_of};
use super::shorthands::{expand, parse_pending, serialize};
use super::syntax::{Cv, parse_components, parse_declaration_list, serialize_ident, serialize_raw, trim_ws};

/// One declaration: a longhand or custom property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// What kind of block a declaration block is: which names it takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Context {
    /// Style properties (style rules, `style` attributes, nested declarations).
    #[default]
    Style,
    /// `@keyframes` keyframe blocks: properties, `!important` ignored entirely.
    Keyframe,
    /// `@page` and margin rules: properties plus page descriptors.
    Page,
    /// `@font-face` descriptors.
    FontFace,
    /// `@counter-style` descriptors.
    CounterStyle,
    /// `@property` descriptors.
    Property,
    /// `@font-palette-values` descriptors.
    FontPaletteValues,
    /// `@view-transition` descriptors.
    ViewTransition,
}

impl Context {
    pub fn from_name(name: &str) -> Context {
        match name {
            "keyframe" => Context::Keyframe,
            "page" => Context::Page,
            "font-face" => Context::FontFace,
            "counter-style" => Context::CounterStyle,
            "property" => Context::Property,
            "font-palette-values" => Context::FontPaletteValues,
            "view-transition" => Context::ViewTransition,
            _ => Context::Style,
        }
    }

    /// The descriptor names this context takes besides properties.
    fn descriptors(self) -> &'static [&'static str] {
        match self {
            Context::Style | Context::Keyframe => &[],
            Context::Page => &["size", "page-orientation", "marks", "bleed"],
            Context::FontFace => &[
                "font-family",
                "src",
                "font-style",
                "font-weight",
                "font-stretch",
                "font-width",
                "font-display",
                "unicode-range",
                "font-feature-settings",
                "font-variation-settings",
                "font-named-instance",
                "font-language-override",
                "ascent-override",
                "descent-override",
                "line-gap-override",
                "size-adjust",
            ],
            Context::CounterStyle => &["system", "negative", "prefix", "suffix", "range", "pad", "fallback", "symbols", "additive-symbols", "speak-as"],
            Context::Property => &["syntax", "inherits", "initial-value"],
            Context::FontPaletteValues => &["font-family", "base-palette", "override-colors"],
            Context::ViewTransition => &["navigation", "types"],
        }
    }

    fn takes_properties(self) -> bool {
        matches!(self, Context::Style | Context::Keyframe | Context::Page)
    }
}

/// An ordered declaration block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclarationBlock {
    pub decls: Vec<Declaration>,
    pub context: Context,
}

/// The canonical text of a descriptor value.
fn descriptor_value(name: &str, cvs: &[Cv]) -> Option<String> {
    let cvs = trim_ws(cvs);
    if cvs.is_empty() {
        return None;
    }
    Some(match name {
        "font-family" => super::values::canonical(cvs, super::values::Canon::FontFamily),
        "unicode-range" | "initial-value" => serialize_raw(cvs).trim().to_string(),
        _ => super::values::canonical(cvs, super::values::Canon::PreserveIdents),
    })
}

/// The value a custom property keeps: its tokens as written, trimmed.
fn custom_value(cvs: &[Cv]) -> String {
    serialize_raw(trim_ws(cvs)).trim().to_string()
}

/// Parses `value` for property `name` (canonical) into longhand declarations.
fn parse_property(name: &str, cvs: &[Cv]) -> Option<Vec<(String, String)>> {
    match lookup(name)? {
        Property::Custom => Some(vec![(name.to_string(), custom_value(cvs))]),
        Property::Longhand(l) => parse_longhand_value(l, cvs).map(|v| vec![(l.name.to_string(), v)]),
        Property::Shorthand(s) => expand(s, cvs).map(|v| v.into_iter().map(|(n, v)| (n.to_string(), v)).collect()),
        Property::All => {
            let k = super::properties::css_wide_keyword(cvs)?;
            Some(all_longhands().map(|l| (l.name.to_string(), k.to_string())).collect())
        }
    }
}

impl DeclarationBlock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_context(context: Context) -> Self {
        Self { decls: Vec::new(), context }
    }

    /// "Parse a CSS declaration block": invalid declarations are dropped; a later
    /// declaration replaces an earlier one unless only the earlier is `!important`.
    pub fn parse(text: &str) -> Self {
        let mut b = Self::new();
        b.append_parsed(text);
        b
    }

    /// Parses `text` as a block of the given context.
    pub fn parse_in(text: &str, context: Context) -> Self {
        let mut b = Self::with_context(context);
        b.append_parsed(text);
        b
    }

    /// Parses `name: value` for this block's context into stored declarations.
    fn parse_for_context(&self, name: &str, cvs: &[Cv]) -> Option<Vec<(String, String)>> {
        let lower = name.to_ascii_lowercase();
        let lower = if self.context == Context::FontFace && lower == "font-width" { "font-stretch".to_string() } else { lower };
        if self.context.descriptors().contains(&lower.as_str()) {
            return descriptor_value(&lower, cvs).map(|v| vec![(lower, v)]);
        }
        if !self.context.takes_properties() {
            return None;
        }
        let canon = canonical_name(name)?;
        if self.context == Context::Keyframe && matches!(canon.as_str(), "animation" | "animation-name" | "animation-duration" | "animation-delay" | "animation-iteration-count" | "animation-direction" | "animation-fill-mode" | "animation-play-state" | "animation-composition" | "animation-timeline") {
            return None;
        }
        parse_property(&canon, cvs)
    }

    fn canonical_key(&self, name: &str) -> Option<String> {
        let lower = name.to_ascii_lowercase();
        if self.context.descriptors().contains(&lower.as_str()) {
            return Some(if self.context == Context::FontFace && lower == "font-width" { "font-stretch".into() } else { lower });
        }
        if !self.context.takes_properties() {
            return None;
        }
        canonical_name(name)
    }

    /// Encodes the block as an opaque string for script to hold: rows of
    /// name, value and importance separated by control characters.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        out.push(match self.context {
            Context::Style => 's',
            Context::Keyframe => 'k',
            Context::Page => 'p',
            Context::FontFace => 'f',
            Context::CounterStyle => 'c',
            Context::Property => 'r',
            Context::FontPaletteValues => 'v',
            Context::ViewTransition => 't',
        });
        for d in &self.decls {
            out.push('\u{3}');
            out.push_str(&d.name);
            out.push('\u{2}');
            out.push_str(&d.value);
            out.push('\u{2}');
            out.push(if d.important { '1' } else { '0' });
        }
        out
    }

    /// Decodes [`DeclarationBlock::encode`] output; anything malformed decodes empty.
    pub fn decode(state: &str) -> Self {
        let mut parts = state.split('\u{3}');
        let context = match parts.next().unwrap_or("s") {
            "k" => Context::Keyframe,
            "p" => Context::Page,
            "f" => Context::FontFace,
            "c" => Context::CounterStyle,
            "r" => Context::Property,
            "v" => Context::FontPaletteValues,
            "t" => Context::ViewTransition,
            _ => Context::Style,
        };
        let mut decls = Vec::new();
        for row in parts {
            let mut f = row.split('\u{2}');
            let (Some(name), Some(value), Some(imp)) = (f.next(), f.next(), f.next()) else { continue };
            decls.push(Declaration { name: name.to_string(), value: value.to_string(), important: imp == "1" });
        }
        Self { decls, context }
    }

    fn append_parsed(&mut self, text: &str) {
        for raw in parse_declaration_list(text) {
            self.apply_raw(&raw.name, &raw.value, raw.important);
        }
    }

    /// Adds one raw declaration as the parser sees it (used by rule bodies too).
    pub fn apply_raw(&mut self, name: &str, value: &[Cv], important: bool) {
        if important && self.context == Context::Keyframe {
            return;
        }
        let Some(longs) = self.parse_for_context(name, value) else { return };
        let important = important && self.context.takes_properties();
        for (n, v) in longs {
            if let Some(pos) = self.decls.iter().position(|d| d.name == n) {
                if self.decls[pos].important && !important {
                    continue;
                }
                self.decls.remove(pos);
            }
            self.decls.push(Declaration { name: n, value: v, important });
        }
    }

    /// The number of declarations (`length`).
    pub fn len(&self) -> usize {
        self.decls.len()
    }

    pub fn is_empty(&self) -> bool {
        self.decls.is_empty()
    }

    /// `item(index)`.
    pub fn item(&self, index: usize) -> Option<&str> {
        self.decls.get(index).map(|d| d.name.as_str())
    }

    fn find(&self, name: &str) -> Option<&Declaration> {
        self.decls.iter().find(|d| d.name == name)
    }

    /// `getPropertyValue(name)`.
    pub fn get_property_value(&self, name: &str) -> String {
        let Some(canon) = self.canonical_key(name) else { return String::new() };
        match lookup(&canon) {
            Some(Property::Shorthand(s)) => {
                let decls: Vec<&Declaration> = match s.longhands.iter().map(|l| self.find(l)).collect::<Option<Vec<_>>>() {
                    Some(d) => d,
                    None => return String::new(),
                };
                if decls.iter().any(|d| d.important != decls[0].important) {
                    return String::new();
                }
                serialize(s, &|l| self.find(l).map(|d| d.value.clone())).unwrap_or_default()
            }
            Some(Property::All) => {
                let mut first: Option<&Declaration> = None;
                for l in all_longhands() {
                    let Some(d) = self.find(l.name) else { return String::new() };
                    match first {
                        None => first = Some(d),
                        Some(f) if f.value != d.value || f.important != d.important => return String::new(),
                        _ => {}
                    }
                }
                first.map(|d| d.value.clone()).unwrap_or_default()
            }
            _ => match self.find(&canon) {
                Some(d) if parse_pending(&d.value).is_some() => String::new(),
                Some(d) => d.value.clone(),
                None => String::new(),
            },
        }
    }

    /// `getPropertyPriority(name)`.
    pub fn get_property_priority(&self, name: &str) -> &'static str {
        let Some(canon) = self.canonical_key(name) else { return "" };
        let important = match lookup(&canon) {
            Some(Property::Shorthand(s)) => s.longhands.iter().all(|l| self.find(l).is_some_and(|d| d.important)),
            Some(Property::All) => all_longhands().all(|l| self.find(l.name).is_some_and(|d| d.important)),
            _ => self.find(&canon).is_some_and(|d| d.important),
        };
        if important { "important" } else { "" }
    }

    /// `setProperty(name, value, priority)`: returns whether the block changed. An
    /// empty value removes the property; an invalid name, value or priority is ignored.
    pub fn set_property(&mut self, name: &str, value: &str, priority: &str) -> bool {
        let Some(canon) = self.canonical_key(name) else { return false };
        if value.trim().is_empty() || value.chars().all(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{c}')) {
            return self.remove_property(&canon).1;
        }
        let important = match priority.to_ascii_lowercase().as_str() {
            "" => false,
            "important" => true,
            _ => return false,
        };
        let cvs = parse_components(value);
        // A value with `!important` or a trailing `;` is not a single value.
        if cvs.iter().any(|c| matches!(c, Cv::Token(super::syntax::Tok::Semicolon))) || has_bang_important(&cvs) {
            return false;
        }
        if important && !self.context.takes_properties() {
            return false;
        }
        let Some(longs) = self.parse_for_context(&canon, &cvs) else { return false };
        let mut changed = false;
        for (n, v) in longs {
            match self.decls.iter_mut().find(|d| d.name == n) {
                Some(d) => {
                    if d.value != v || d.important != important {
                        d.value = v;
                        d.important = important;
                        changed = true;
                    }
                }
                None => {
                    self.decls.push(Declaration { name: n, value: v, important });
                    changed = true;
                }
            }
        }
        changed
    }

    /// `removeProperty(name)`: the old value, and whether anything was removed.
    pub fn remove_property(&mut self, name: &str) -> (String, bool) {
        let Some(canon) = self.canonical_key(name) else { return (String::new(), false) };
        let old = self.get_property_value(&canon);
        let names: Vec<String> = match lookup(&canon) {
            Some(Property::Shorthand(s)) => s.longhands.iter().map(|l| l.to_string()).collect(),
            Some(Property::All) => all_longhands().map(|l| l.name.to_string()).collect(),
            _ => vec![canon],
        };
        let before = self.decls.len();
        self.decls.retain(|d| !names.contains(&d.name));
        (old, self.decls.len() != before)
    }

    /// Replaces the contents with the parse of `text` (`cssText` setter).
    pub fn set_css_text(&mut self, text: &str) {
        self.decls.clear();
        self.append_parsed(text);
    }

    /// "Serialize a CSS declaration block" (`cssText` getter), shorthands recombined.
    pub fn css_text(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut done = vec![false; self.decls.len()];
        let index_of = |name: &str| self.decls.iter().position(|d| d.name == name);
        // `all` with one keyword for every longhand.
        let all_value = self.get_property_value("all");
        if !all_value.is_empty() {
            let imp = self.get_property_priority("all") == "important";
            out.push(decl_text("all", &all_value, imp));
            for l in all_longhands() {
                if let Some(i) = index_of(l.name) {
                    done[i] = true;
                }
            }
        }
        for (i, d) in self.decls.iter().enumerate() {
            if done[i] {
                continue;
            }
            let mut emitted = false;
            let candidates = if self.context.takes_properties() { shorthands_of(&d.name) } else { &[] };
            for sh in candidates {
                let idx: Option<Vec<usize>> = sh.longhands.iter().map(|l| index_of(l)).collect();
                let Some(idx) = idx else { continue };
                if idx.iter().any(|&k| done[k]) {
                    continue;
                }
                let important = self.decls[idx[0]].important;
                if idx.iter().any(|&k| self.decls[k].important != important) {
                    continue;
                }
                let Some(value) = serialize(sh, &|l| self.find(l).map(|x| x.value.clone())) else { continue };
                if value.is_empty() {
                    continue;
                }
                out.push(decl_text(sh.name, &value, important));
                for k in idx {
                    done[k] = true;
                }
                emitted = true;
                break;
            }
            if emitted {
                continue;
            }
            if parse_pending(&d.value).is_some() {
                // Part of a pending shorthand that could not be written as one; the
                // longhand itself has no value to show.
                done[i] = true;
                continue;
            }
            let name = if d.name.starts_with("--") { serialize_custom_name(&d.name) } else { d.name.clone() };
            out.push(decl_text(&name, &d.value, d.important));
            done[i] = true;
        }
        out.join(" ")
    }

    /// The declarations as `[name, value, important]` rows with pending values
    /// resolved for the cascade (a pending longhand keeps its shorthand's text).
    pub fn cascade_rows(&self) -> Vec<(String, String, bool)> {
        let mut out = Vec::new();
        let mut pending_done: Vec<String> = Vec::new();
        for d in &self.decls {
            if let Some((owner, text)) = parse_pending(&d.value) {
                if !pending_done.iter().any(|p| p == owner) {
                    pending_done.push(owner.to_string());
                    out.push((owner.to_string(), text.to_string(), d.important));
                }
                continue;
            }
            out.push((d.name.clone(), d.value.clone(), d.important));
        }
        out
    }
}

fn serialize_custom_name(name: &str) -> String {
    // Custom property names keep their case; escape only what needs escaping.
    let rest = &name[2..];
    format!("--{}", serialize_ident(rest).trim_start_matches("\\-").to_string().as_str())
}

fn decl_text(name: &str, value: &str, important: bool) -> String {
    if important { format!("{name}: {value} !important;") } else { format!("{name}: {value};") }
}

fn has_bang_important(cvs: &[Cv]) -> bool {
    let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    items.windows(2).any(|w| w[0].is_delim('!') && w[1].is_ident("important"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_serialize() {
        let b = DeclarationBlock::parse("margin: 1px; color: RED; bogus: 1; width: red; margin-left: 2px");
        assert_eq!(b.css_text(), "margin: 1px 1px 1px 2px; color: red;");
        assert_eq!(b.len(), 5);
        assert_eq!(b.get_property_value("margin"), "1px 1px 1px 2px");
        let b = DeclarationBlock::parse("color: red !important; color: blue");
        assert_eq!(b.css_text(), "color: red !important;");
        let b = DeclarationBlock::parse("a: b; --Foo:  x  y ; width: 0");
        assert_eq!(b.css_text(), "--Foo: x y; width: 0px;");
    }

    #[test]
    fn set_get_remove() {
        let mut b = DeclarationBlock::new();
        assert!(b.set_property("border", "1px solid red", ""));
        assert_eq!(b.css_text(), "border: 1px solid red;");
        assert!(b.set_property("border-top-color", "blue", ""));
        assert_eq!(b.get_property_value("border"), "");
        assert_eq!(b.get_property_value("border-color"), "blue red red");
        assert!(!b.set_property("width", "10px", "bogus"));
        assert!(b.set_property("WIDTH", "10px", "IMPORTANT"));
        assert_eq!(b.get_property_priority("width"), "important");
        assert_eq!(b.remove_property("width").0, "10px");
        assert_eq!(b.get_property_value("width"), "");
        assert!(!b.set_property("width", "10px !important", ""));
        assert!(b.set_property("color", "red", ""));
        assert!(b.set_property("color", "", ""));
        assert_eq!(b.get_property_value("color"), "");
    }

    #[test]
    fn pending_shorthand() {
        let mut b = DeclarationBlock::new();
        b.set_property("margin", "var(--m) 1px", "");
        assert_eq!(b.get_property_value("margin"), "var(--m) 1px");
        assert_eq!(b.get_property_value("margin-top"), "");
        assert_eq!(b.css_text(), "margin: var(--m) 1px;");
        assert_eq!(b.cascade_rows(), vec![("margin".to_string(), "var(--m) 1px".to_string(), false)]);
    }

    #[test]
    fn descriptor_blocks() {
        let b = DeclarationBlock::parse_in("font-family: 'My Font'; src: url(a.woff) format('woff'); color: red; unicode-range: U+0-7F", Context::FontFace);
        assert_eq!(b.css_text(), "font-family: My Font; src: url(\"a.woff\") format(\"woff\"); unicode-range: U+0-7F;");
        let round = DeclarationBlock::decode(&b.encode());
        assert_eq!(round, b);
        let k = DeclarationBlock::parse_in("opacity: 0; color: red !important; animation-name: x", Context::Keyframe);
        assert_eq!(k.css_text(), "opacity: 0;");
    }

    #[test]
    fn all_keyword() {
        let b = DeclarationBlock::parse("all: initial");
        assert_eq!(b.get_property_value("all"), "initial");
        assert_eq!(b.css_text(), "all: initial;");
    }
}
