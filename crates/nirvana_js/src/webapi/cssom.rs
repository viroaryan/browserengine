//! CSS Object Model (<https://drafts.csswg.org/cssom/>): `CSSStyleSheet`, `StyleSheetList`
//! (`document.styleSheets`), `CSSRuleList`, every `CSSRule` interface, rule
//! `CSSStyleDeclaration`s and `MediaList`.
//!
//! The CSS side (tokenizing, rule placement, selector and value validation, shorthand
//! expansion and every serialization) lives in [`nirvana_css::cssom`]. Script builds the
//! WebIDL objects in `cssom_prelude.js` on these natives, which the prelude captures and
//! deletes:
//!
//! * `__cssomSheet(text, constructed)` → JSON
//!   `{"rules": [rule...], "ns": [prefix, uri, ...]}` (`""` prefix = default namespace);
//! * `__cssomRule(text, parent, ns)` → a rule's JSON, or the name of the `DOMException`
//!   to throw; `parent` is `top`, `grouping`, `nested`, `keyframes` or `page`;
//! * `__cssomCheckInsert(kinds, kind, index, constructed)` → `""` or an exception name,
//!   for a top-level `insertRule`;
//! * `__cssomDecl(state, op, a, b, c)` → `[newState, result]` on an encoded
//!   [`DeclarationBlock`] (ops: `get`, `prio`, `set`, `remove`, `text`, `settext`,
//!   `len`, `item`);
//! * `__cssomSelector(text, nested, ns)` → the canonical selector list or `null`;
//! * `__cssomPageSelector(text)` → the canonical `@page` selector or `null`;
//! * `__cssomKeyText(text)` → a canonical keyframe selector or `null`;
//! * `__cssomMedia(op, queries, arg)` → the new query list, or `null` when `delete`
//!   found nothing (ops: `parse`, `text`, `append`, `delete`);
//! * `__cssomIdent(text)` / `__cssomString(text)` / `__cssomUrl(text)` → serializations;
//! * `__cssomKeyframesName(name)` → the `@keyframes` name as it serializes;
//! * `__cssomIdlNames()` → `[[attribute, property], ...]` for `CSSStyleDeclaration`.

use nirvana_css::cssom::declarations::DeclarationBlock;
use nirvana_css::cssom::media::MediaList;
use nirvana_css::cssom::properties::all_idl_names;
use nirvana_css::cssom::rules::{self, Parent, Rule, json_string, parse_keyframe_selector, parse_sheet, parse_single_rule, rules_json};
use nirvana_css::cssom::selectors::Namespaces;
use nirvana_css::cssom::syntax::{parse_components, serialize_ident, serialize_string, serialize_url, trim_ws};
use priti12::{Value, Vm};

use crate::host::{arg, global_set, host_fn};

const CSSOM_PRELUDE: &str = include_str!("cssom_prelude.js");

/// Largest style sheet text the natives parse; a bigger sheet is cut here.
const MAX_SHEET_BYTES: usize = 8 << 20;
/// Most namespace prefixes read from a `ns` argument.
const MAX_NAMESPACES: usize = 256;
/// Most media queries read from a `queries` argument.
const MAX_QUERIES: usize = 4096;

fn string_arg(vm: &mut Vm, args: &[Value], i: usize) -> Result<String, Value> {
    Ok(vm.to_string(&arg(args, i))?.to_string())
}

fn str_array(vm: &mut Vm, items: Vec<String>) -> Value {
    let vals = items.into_iter().map(|s| Value::str(&s)).collect();
    vm.new_array(vals)
}

fn array_len(vm: &mut Vm, v: &Value) -> Result<usize, Value> {
    if !matches!(v, Value::Object(_)) {
        return Ok(0);
    }
    let n = vm.get(v, "length")?;
    let n = vm.to_number(&n)?;
    Ok(if n.is_finite() && n > 0.0 { n as usize } else { 0 })
}

fn string_list(vm: &mut Vm, v: &Value, max: usize) -> Result<Vec<String>, Value> {
    let n = array_len(vm, v)?.min(max);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let item = vm.get(v, &i.to_string())?;
        out.push(vm.to_string(&item)?.to_string());
    }
    Ok(out)
}

/// Reads a `[prefix, uri, prefix, uri, ...]` namespace argument.
fn namespaces(vm: &mut Vm, v: &Value) -> Result<Namespaces, Value> {
    let flat = string_list(vm, v, MAX_NAMESPACES * 2)?;
    let mut ns = Namespaces::default();
    for pair in flat.chunks(2) {
        if let [prefix, uri] = pair {
            rules::register_namespace(&mut ns, prefix, uri);
        }
    }
    Ok(ns)
}

fn clip(mut s: String) -> String {
    if s.len() > MAX_SHEET_BYTES {
        let mut cut = MAX_SHEET_BYTES;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
    s
}

/// `__cssomSheet`: the whole sheet's JSON.
pub fn sheet_json(text: &str, constructed: bool) -> String {
    let sheet = parse_sheet(text, constructed);
    let mut ns: Vec<String> = Vec::new();
    if let Some(d) = &sheet.namespaces.default {
        ns.push(json_string(""));
        ns.push(json_string(d));
    }
    for (p, u) in &sheet.namespaces.prefixes {
        ns.push(json_string(p));
        ns.push(json_string(u));
    }
    let raws: Vec<String> = sheet.raws.iter().map(|r| json_string(r)).collect();
    let pres: Vec<String> = sheet.pres.iter().map(|r| json_string(r)).collect();
    format!(
        "{{\"rules\":{},\"raws\":[{}],\"pres\":[{}],\"tail\":{},\"ns\":[{}]}}",
        rules_json(&sheet.rules),
        raws.join(","),
        pres.join(","),
        json_string(&sheet.tail),
        ns.join(",")
    )
}

/// `__cssomRule`: one rule's JSON, or the exception name.
pub fn rule_json(text: &str, parent: &str, ns: &Namespaces) -> String {
    match parse_single_rule(text, Parent::from_name(parent), ns) {
        Ok(rule) => {
            let nested_parent = Parent::from_name(parent);
            if nested_parent != Parent::Top
                && let Err(e) = rules::check_nested_insert(&rule, nested_parent)
            {
                return e.name().to_string();
            }
            rule.to_json()
        }
        Err(e) => e.name().to_string(),
    }
}

/// `__cssomDecl`: runs `op` on the encoded block `state`.
pub fn decl_op(state: &str, op: &str, a: &str, b: &str, c: &str) -> (String, DeclResult) {
    let mut block = DeclarationBlock::decode(state);
    let result = match op {
        "get" => DeclResult::Str(block.get_property_value(a)),
        "prio" => DeclResult::Str(block.get_property_priority(a).to_string()),
        "set" => DeclResult::Bool(block.set_property(a, b, c)),
        "remove" => {
            let (old, _) = block.remove_property(a);
            DeclResult::Str(old)
        }
        "text" => DeclResult::Str(block.css_text()),
        "settext" => {
            block.set_css_text(a);
            DeclResult::Bool(true)
        }
        "len" => DeclResult::Num(block.len() as f64),
        "item" => DeclResult::Str(a.parse::<usize>().ok().and_then(|i| block.item(i)).unwrap_or("").to_string()),
        _ => DeclResult::Bool(false),
    };
    (block.encode(), result)
}

/// What a declaration op returns.
#[derive(Debug, Clone, PartialEq)]
pub enum DeclResult {
    Str(String),
    Bool(bool),
    Num(f64),
}

fn media_op(op: &str, queries: Vec<String>, a: &str) -> Option<Vec<String>> {
    let mut list = MediaList { queries };
    match op {
        "parse" => list.set_media_text(a),
        "append" => list.append_medium(a),
        "delete" => list.delete_medium(a).ok()?,
        _ => {}
    }
    Some(list.queries)
}

/// The keyframes name as `@keyframes` serializes it (a string when not an identifier).
pub fn keyframes_name(name: &str) -> String {
    let text = Rule::Keyframes { name: name.to_string(), keyframes: Vec::new() }.css_text();
    let head = text.trim_start_matches("@keyframes ");
    head.split(" {").next().unwrap_or("").to_string()
}

pub fn install(vm: &mut Vm) {
    let sheet_fn = host_fn(vm, "__cssomSheet", 2, |vm, _this, args, _| {
        let text = clip(string_arg(vm, args, 0)?);
        let constructed = arg(args, 1).truthy();
        Ok(Value::str(&sheet_json(&text, constructed)))
    });
    global_set(vm, "__cssomSheet", Value::Object(sheet_fn));

    let rule_fn = host_fn(vm, "__cssomRule", 3, |vm, _this, args, _| {
        let text = clip(string_arg(vm, args, 0)?);
        let parent = string_arg(vm, args, 1)?;
        let ns = namespaces(vm, &arg(args, 2))?;
        Ok(Value::str(&rule_json(&text, &parent, &ns)))
    });
    global_set(vm, "__cssomRule", Value::Object(rule_fn));

    let check_fn = host_fn(vm, "__cssomCheckInsert", 4, |vm, _this, args, _| {
        let kinds = string_list(vm, &arg(args, 0), usize::MAX)?;
        let kind = string_arg(vm, args, 1)?;
        let index = vm.to_number(&arg(args, 2))?;
        let constructed = arg(args, 3).truthy();
        let index = if index.is_finite() && index >= 0.0 { index as usize } else { usize::MAX };
        let refs: Vec<&str> = kinds.iter().map(String::as_str).collect();
        Ok(Value::str(match rules::check_top_level_insert(&refs, &kind, index, constructed) {
            Ok(()) => "",
            Err(e) => e.name(),
        }))
    });
    global_set(vm, "__cssomCheckInsert", Value::Object(check_fn));

    let decl_fn = host_fn(vm, "__cssomDecl", 5, |vm, _this, args, _| {
        let state = string_arg(vm, args, 0)?;
        let op = string_arg(vm, args, 1)?;
        let a = string_arg(vm, args, 2)?;
        let b = string_arg(vm, args, 3)?;
        let c = string_arg(vm, args, 4)?;
        let (state, result) = decl_op(&state, &op, &a, &b, &c);
        let result = match result {
            DeclResult::Str(s) => Value::str(&s),
            DeclResult::Bool(b) => Value::Bool(b),
            DeclResult::Num(n) => Value::Number(n),
        };
        Ok(vm.new_array(vec![Value::str(&state), result]))
    });
    global_set(vm, "__cssomDecl", Value::Object(decl_fn));

    // `__cssomSupports(a, b, two)`: `CSS.supports(conditionText)` or, with `two`,
    // `CSS.supports(property, value)`, checked by the style sheet's own grammar.
    let supports_fn = host_fn(vm, "__cssomSupports", 3, |vm, _this, args, _| {
        let a = clip(string_arg(vm, args, 0)?);
        let b = clip(string_arg(vm, args, 1)?);
        let two = arg(args, 2).truthy();
        Ok(Value::Bool(if two {
            nirvana_css::cssom::supports::supports_declaration(&a, &b)
        } else {
            nirvana_css::cssom::supports::supports_condition_text(&a)
        }))
    });
    global_set(vm, "__cssomSupports", Value::Object(supports_fn));

    // `__cssomAbsolutize(text, em, rem)`: a declared value with its numbers in computed
    // units, for properties the style engine does not compute itself.
    let abs_fn = host_fn(vm, "__cssomAbsolutize", 3, |vm, _this, args, _| {
        let text = clip(string_arg(vm, args, 0)?);
        let num = |vm: &mut Vm, i: usize| -> Result<f64, Value> {
            let n = vm.to_number(&arg(args, i))?;
            Ok(if n.is_finite() && n > 0.0 { n } else { 16.0 })
        };
        let em = num(vm, 1)?;
        let rem = num(vm, 2)?;
        let fm = nirvana_css::cssom::absolutize::FontMetrics { em, rem };
        Ok(Value::str(&nirvana_css::cssom::absolutize::absolutize(&text, fm)))
    });
    global_set(vm, "__cssomAbsolutize", Value::Object(abs_fn));

    let selector_fn = host_fn(vm, "__cssomSelector", 3, |vm, _this, args, _| {
        let text = clip(string_arg(vm, args, 0)?);
        let nested = arg(args, 1).truthy();
        let ns = namespaces(vm, &arg(args, 2))?;
        let cvs = parse_components(&text);
        let parsed = nirvana_css::cssom::selectors::parse_selector_cvs(trim_ws(&cvs), &ns, nested);
        Ok(parsed.map_or(Value::Null, |s| Value::str(&s)))
    });
    global_set(vm, "__cssomSelector", Value::Object(selector_fn));

    let page_fn = host_fn(vm, "__cssomPageSelector", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        let cvs = parse_components(&text);
        Ok(rules::page_selector(trim_ws(&cvs)).map_or(Value::Null, |s| Value::str(&s)))
    });
    global_set(vm, "__cssomPageSelector", Value::Object(page_fn));

    let key_fn = host_fn(vm, "__cssomKeyText", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        Ok(parse_keyframe_selector(&text).map_or(Value::Null, |s| Value::str(&s)))
    });
    global_set(vm, "__cssomKeyText", Value::Object(key_fn));

    let media_fn = host_fn(vm, "__cssomMedia", 3, |vm, _this, args, _| {
        let op = string_arg(vm, args, 0)?;
        let queries = string_list(vm, &arg(args, 1), MAX_QUERIES)?;
        let a = string_arg(vm, args, 2)?;
        Ok(match media_op(&op, queries, &a) {
            Some(q) => str_array(vm, q),
            None => Value::Null,
        })
    });
    global_set(vm, "__cssomMedia", Value::Object(media_fn));

    let ident_fn = host_fn(vm, "__cssomIdent", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        Ok(Value::str(&serialize_ident(&text)))
    });
    global_set(vm, "__cssomIdent", Value::Object(ident_fn));
    let string_fn = host_fn(vm, "__cssomString", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        Ok(Value::str(&serialize_string(&text)))
    });
    global_set(vm, "__cssomString", Value::Object(string_fn));
    let url_fn = host_fn(vm, "__cssomUrl", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        Ok(Value::str(&serialize_url(&text)))
    });
    global_set(vm, "__cssomUrl", Value::Object(url_fn));
    let kf_fn = host_fn(vm, "__cssomKeyframesName", 1, |vm, _this, args, _| {
        let text = string_arg(vm, args, 0)?;
        Ok(Value::str(&keyframes_name(&text)))
    });
    global_set(vm, "__cssomKeyframesName", Value::Object(kf_fn));

    let idl_fn = host_fn(vm, "__cssomIdlNames", 0, |vm, _this, _args, _| {
        let rows: Vec<Value> = all_idl_names().into_iter().map(|(attr, prop)| str_array(vm, vec![attr, prop])).collect();
        Ok(vm.new_array(rows))
    });
    global_set(vm, "__cssomIdlNames", Value::Object(idl_fn));

    let order_fn = host_fn(vm, "__cssomComputedOrder", 0, |vm, _this, _args, _| {
        let names: Vec<String> = nirvana_css::cssom::properties::computed_longhand_order()
            .into_iter()
            .map(str::to_string)
            .collect();
        Ok(str_array(vm, names))
    });
    global_set(vm, "__cssomComputedOrder", Value::Object(order_fn));
    let info_fn = host_fn(vm, "__cssomPropInfo", 1, |vm, _this, args, _| {
        let name = string_arg(vm, args, 0)?;
        Ok(match prop_info(&name) {
            Some(info) => {
                let longs = str_array(vm, info.longhands);
                let row = vec![
                    Value::str(&info.canonical),
                    Value::str(&info.initial),
                    Value::Bool(info.inherited),
                    longs,
                ];
                vm.new_array(row)
            }
            None => Value::Null,
        })
    });
    global_set(vm, "__cssomPropInfo", Value::Object(info_fn));

    if let Err(e) = crate::host::eval_cached_prelude!(vm, CSSOM_PRELUDE, "nirvana:cssom") {
        eprintln!("nirvana_js: CSSOM prelude failed: {e}");
    }
}

/// What `getComputedStyle` needs to know about a property name.
#[derive(Debug, PartialEq)]
struct PropInfo {
    /// The name after legacy aliases (`-webkit-transform` is `transform`).
    canonical: String,
    /// Initial value (longhands only; empty for shorthands and custom properties).
    initial: String,
    /// Whether the property inherits (custom properties do).
    inherited: bool,
    /// The longhands of a shorthand, empty for a longhand.
    longhands: Vec<String>,
}

fn prop_info(name: &str) -> Option<PropInfo> {
    use nirvana_css::cssom::properties::{canonical_name, longhand, shorthand};
    let canonical = canonical_name(name)?;
    if canonical.starts_with("--") {
        return Some(PropInfo { canonical, initial: String::new(), inherited: true, longhands: Vec::new() });
    }
    if let Some(l) = longhand(&canonical) {
        return Some(PropInfo { initial: l.initial.to_string(), inherited: l.inherited, longhands: Vec::new(), canonical });
    }
    let sh = shorthand(&canonical)?;
    Some(PropInfo {
        initial: String::new(),
        inherited: false,
        longhands: sh.longhands.iter().map(|l| l.to_string()).collect(),
        canonical,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn property_info_for_computed_styles() {
        let t = prop_info("-WEBKIT-transform").expect("alias");
        assert_eq!(t.canonical, "transform");
        assert!(!t.inherited && t.longhands.is_empty());
        let c = prop_info("color").expect("color");
        assert!(c.inherited);
        let m = prop_info("margin").expect("shorthand");
        assert_eq!(m.longhands, ["margin-top", "margin-right", "margin-bottom", "margin-left"]);
        assert!(prop_info("--x").expect("custom").inherited);
        assert_eq!(prop_info("bogus"), None);
    }

    #[test]
    fn sheet_json_shape() {
        let j = sheet_json("@namespace svg url(x); p{color:red}", false);
        assert!(j.starts_with("{\"rules\":[{\"t\":\"namespace\""));
        assert!(j.ends_with("\"ns\":[\"svg\",\"x\"]}"));
    }

    #[test]
    fn rule_errors() {
        let ns = Namespaces::default();
        assert_eq!(rule_json("p {", "top", &ns).chars().next(), Some('{'));
        assert_eq!(rule_json("", "top", &ns), "SyntaxError");
        assert_eq!(rule_json("@import 'x';", "grouping", &ns), "SyntaxError");
        assert_eq!(rule_json("p{}", "keyframes", &ns), "SyntaxError");
    }

    #[test]
    fn decl_ops() {
        let (s, r) = decl_op("", "set", "margin", "1px 2px", "");
        assert_eq!(r, DeclResult::Bool(true));
        let (_, r) = decl_op(&s, "get", "margin-left", "", "");
        assert_eq!(r, DeclResult::Str("2px".into()));
        let (_, r) = decl_op(&s, "text", "", "", "");
        assert_eq!(r, DeclResult::Str("margin: 1px 2px;".into()));
        let (s2, r) = decl_op(&s, "remove", "margin", "", "");
        assert_eq!(r, DeclResult::Str("1px 2px".into()));
        let (_, r) = decl_op(&s2, "len", "", "", "");
        assert_eq!(r, DeclResult::Num(0.0));
    }

    #[test]
    fn media_and_names() {
        assert_eq!(media_op("parse", vec![], "SCREEN, print"), Some(vec!["screen".to_string(), "print".to_string()]));
        assert_eq!(media_op("delete", vec!["screen".into()], "print"), None);
        assert_eq!(keyframes_name("foo"), "foo");
        assert_eq!(keyframes_name("none"), "\"none\"");
    }
}
