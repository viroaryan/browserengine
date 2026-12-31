//! CSS Font Loading Level 3 (<https://drafts.csswg.org/css-font-loading/>): `FontFace`,
//! `FontFaceSet` (`document.fonts`, `self.fonts` in workers) and `FontFaceSetLoadEvent`.
//!
//! The CSS side (descriptor grammars and their serialization, the `font` shorthand,
//! "find the matching font faces", `@font-face` extraction) lives in
//! [`nirvana_font::css_font_loading`]; decoding and registering faces in
//! [`nirvana_font::webfont`]. Script builds the WebIDL objects in
//! `font_loading_prelude.js` on these natives, which the prelude captures and deletes:
//!
//! * `__nirvanaFontDesc(name, value)` → serialized descriptor, or `null` on a syntax error;
//! * `__nirvanaFontFamily(name)` → the `FontFace.family` serialization of `name`;
//! * `__nirvanaFontSrc(value)` → `[[kind, value, format], ...]` or `null`;
//! * `__nirvanaFontMatch(font, text, faces)` → `[indices, foundFamily]` or `null` on a
//!   syntax error, where `faces` is `[[family, style, weight, stretch, range], ...]`;
//! * `__nirvanaFontCss(cssText)` → the sheet's CSS-connected faces as
//!   `[[family, src, [[descriptor, value], ...]], ...]`;
//! * `__nirvanaFontRegister(family, weight, style, bytes)` → `"ok"` or `"invalid"`;
//! * `__nirvanaFontUnregister(family, weight, style, bytes)` → whether a face that
//!   `__nirvanaFontRegister` put in the registry was taken out;
//! * `__nirvanaFontLocal(name, family, weight, style)` → whether an installed face
//!   called `name` exists (it is then registered under `family`);
//! * `__nirvanaFontInfo(bytes)` → `[axes, palettes]` of a loaded face, where an axis is
//!   `[name, tag, min, max, default]` and a palette `[colors, light, dark]`.
//!
//! Registration goes into the process-wide font registry, so layout and canvas text in
//! the page draw with a face as soon as its `FontFace` reaches the `loaded` state.

use nirvana_font::css_font_loading::{
    self as cfl, Descriptor, FaceDescriptors, FontSrc, connected_faces, find_matching_faces, parse_font_query,
    parse_src, registry_key, serialize_family_name,
};
use nirvana_font::{WebFontCheck, check_web_font, register_local_alias, register_script_font, unregister_script_font};
use priti12::{Value, Vm};

use crate::host::{arg, global_set, host_fn};

const FONT_LOADING_PRELUDE: &str = include_str!("font_loading_prelude.js");

/// Largest font file a `FontFace` may hand to the decoder.
const MAX_FONT_BYTES: usize = 16 << 20;
/// Most faces one `__nirvanaFontMatch` call looks at; a set larger than this is a page
/// bug or an attack, and the rest are ignored rather than making matching quadratic.
const MAX_MATCH_FACES: usize = 4096;
/// Longest `text` argument matched against unicode ranges.
const MAX_MATCH_TEXT: usize = 1 << 16;

fn string_arg(vm: &mut Vm, args: &[Value], i: usize) -> Result<String, Value> {
    Ok(vm.to_string(&arg(args, i))?.to_string())
}

fn str_array(vm: &mut Vm, items: Vec<String>) -> Value {
    let vals = items.into_iter().map(|s| Value::str(&s)).collect();
    vm.new_array(vals)
}

fn array_len(vm: &mut Vm, v: &Value) -> Result<usize, Value> {
    let n = vm.get(v, "length")?;
    let n = vm.to_number(&n)?;
    Ok(if n.is_finite() && n > 0.0 { n as usize } else { 0 })
}

fn array_item(vm: &mut Vm, v: &Value, i: usize) -> Result<Value, Value> {
    vm.get(v, &i.to_string())
}

fn item_string(vm: &mut Vm, v: &Value, i: usize) -> Result<String, Value> {
    let item = array_item(vm, v, i)?;
    Ok(vm.to_string(&item)?.to_string())
}

/// Reads the `faces` argument of `__nirvanaFontMatch`.
fn read_faces(vm: &mut Vm, list: &Value) -> Result<Vec<FaceDescriptors>, Value> {
    if !matches!(list, Value::Object(_)) {
        return Ok(Vec::new());
    }
    let n = array_len(vm, list)?.min(MAX_MATCH_FACES);
    let mut faces = Vec::with_capacity(n);
    for i in 0..n {
        let row = array_item(vm, list, i)?;
        if !matches!(row, Value::Object(_)) {
            continue;
        }
        faces.push(FaceDescriptors {
            family: item_string(vm, &row, 0)?,
            style: item_string(vm, &row, 1)?,
            weight: item_string(vm, &row, 2)?,
            stretch: item_string(vm, &row, 3)?,
            unicode_range: item_string(vm, &row, 4)?,
        });
    }
    Ok(faces)
}

/// Serialized descriptor value, or `None` for a syntax error or an unknown descriptor.
pub fn descriptor_value(name: &str, value: &str) -> Option<String> {
    let d = Descriptor::from_name(name)?;
    cfl::parse_descriptor(d, value).ok()
}

/// `[indices, foundFamily]` for `load()` / `check()`, or `None` on a syntax error.
pub fn match_faces(font: &str, text: &str, faces: &[FaceDescriptors]) -> Option<(Vec<usize>, bool)> {
    let query = parse_font_query(font).ok()?;
    let text: String = text.chars().take(MAX_MATCH_TEXT).collect();
    Some(find_matching_faces(&query, &text, faces))
}

/// Registers decoded font bytes under the face's family and registry key.
pub fn register_bytes(family: &str, weight: &str, style: &str, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_FONT_BYTES || check_web_font(bytes) != WebFontCheck::Valid {
        return false;
    }
    // A face with an empty family name is valid but can never be named by a `font`
    // value, so there is nothing to put in the registry.
    if family.trim().trim_matches(['"', '\'']).is_empty() {
        return true;
    }
    let (w, italic) = registry_key(weight, style);
    register_script_font(family, w, italic, bytes)
}

/// Takes a face that [`register_bytes`] registered back out of the font registry.
pub fn unregister_bytes(family: &str, weight: &str, style: &str, bytes: &[u8]) -> bool {
    if bytes.len() > MAX_FONT_BYTES {
        return false;
    }
    let (w, italic) = registry_key(weight, style);
    unregister_script_font(family, w, italic, bytes)
}

/// Installs the natives and the font loading interfaces.
pub fn install(vm: &mut Vm) {
    let desc_fn = host_fn(vm, "__nirvanaFontDesc", 2, |vm, _this, args, _| {
        let name = string_arg(vm, args, 0)?;
        let value = string_arg(vm, args, 1)?;
        Ok(descriptor_value(&name, &value).map_or(Value::Null, |s| Value::str(&s)))
    });
    global_set(vm, "__nirvanaFontDesc", Value::Object(desc_fn));

    let family_fn = host_fn(vm, "__nirvanaFontFamily", 1, |vm, _this, args, _| {
        let name = string_arg(vm, args, 0)?;
        Ok(Value::str(&serialize_family_name(&name)))
    });
    global_set(vm, "__nirvanaFontFamily", Value::Object(family_fn));

    let src_fn = host_fn(vm, "__nirvanaFontSrc", 1, |vm, _this, args, _| {
        let value = string_arg(vm, args, 0)?;
        let Ok(list) = parse_src(&value) else {
            return Ok(Value::Null);
        };
        let rows: Vec<Value> = list
            .into_iter()
            .map(|s| match s {
                FontSrc::Url { url, format } => {
                    str_array(vm, vec!["url".into(), url, format.unwrap_or_default()])
                }
                FontSrc::Local(name) => str_array(vm, vec!["local".into(), name, String::new()]),
            })
            .collect();
        Ok(vm.new_array(rows))
    });
    global_set(vm, "__nirvanaFontSrc", Value::Object(src_fn));

    let match_fn = host_fn(vm, "__nirvanaFontMatch", 3, |vm, _this, args, _| {
        let font = string_arg(vm, args, 0)?;
        let text = string_arg(vm, args, 1)?;
        let faces = read_faces(vm, &arg(args, 2))?;
        let Some((indices, found)) = match_faces(&font, &text, &faces) else {
            return Ok(Value::Null);
        };
        let idx: Vec<Value> = indices.into_iter().map(|i| Value::Number(i as f64)).collect();
        let idx = vm.new_array(idx);
        Ok(vm.new_array(vec![idx, Value::Bool(found)]))
    });
    global_set(vm, "__nirvanaFontMatch", Value::Object(match_fn));

    let css_fn = host_fn(vm, "__nirvanaFontCss", 1, |vm, _this, args, _| {
        let css = string_arg(vm, args, 0)?;
        let faces = connected_faces(&css);
        let mut rows = Vec::with_capacity(faces.len());
        for face in faces {
            let descs: Vec<Value> = face
                .descriptors
                .into_iter()
                .map(|(d, v)| str_array(vm, vec![d.attribute_name().to_string(), v]))
                .collect();
            let descs = vm.new_array(descs);
            let row = vec![Value::str(&face.family), Value::str(&face.src), descs];
            rows.push(vm.new_array(row));
        }
        Ok(vm.new_array(rows))
    });
    global_set(vm, "__nirvanaFontCss", Value::Object(css_fn));

    let register_fn = host_fn(vm, "__nirvanaFontRegister", 4, |vm, _this, args, _| {
        let family = string_arg(vm, args, 0)?;
        let weight = string_arg(vm, args, 1)?;
        let style = string_arg(vm, args, 2)?;
        let Some(bytes) = priti12::typed_array::bytes_of(vm, &arg(args, 3)) else {
            return Err(vm.type_error("font data is not a BufferSource"));
        };
        let ok = register_bytes(&family, &weight, &style, &bytes);
        Ok(Value::str(if ok { "ok" } else { "invalid" }))
    });
    global_set(vm, "__nirvanaFontRegister", Value::Object(register_fn));

    let unregister_fn = host_fn(vm, "__nirvanaFontUnregister", 4, |vm, _this, args, _| {
        let family = string_arg(vm, args, 0)?;
        let weight = string_arg(vm, args, 1)?;
        let style = string_arg(vm, args, 2)?;
        let Some(bytes) = priti12::typed_array::bytes_of(vm, &arg(args, 3)) else {
            return Err(vm.type_error("font data is not a BufferSource"));
        };
        Ok(Value::Bool(unregister_bytes(&family, &weight, &style, &bytes)))
    });
    global_set(vm, "__nirvanaFontUnregister", Value::Object(unregister_fn));

    let local_fn = host_fn(vm, "__nirvanaFontLocal", 4, |vm, _this, args, _| {
        let name = string_arg(vm, args, 0)?;
        let family = string_arg(vm, args, 1)?;
        let weight = string_arg(vm, args, 2)?;
        let style = string_arg(vm, args, 3)?;
        let (w, italic) = registry_key(&weight, &style);
        Ok(Value::Bool(register_local_alias(&name, &family, w, italic)))
    });
    global_set(vm, "__nirvanaFontLocal", Value::Object(local_fn));

    let info_fn = host_fn(vm, "__nirvanaFontInfo", 1, |vm, _this, args, _| {
        let bytes = priti12::typed_array::bytes_of(vm, &arg(args, 0)).unwrap_or_default();
        let info = nirvana_font::webfont::decode_web_font_bytes(&bytes)
            .and_then(|sfnt| cfl::font_info(&sfnt))
            .unwrap_or_default();
        let axes: Vec<Value> = info
            .axes
            .into_iter()
            .map(|a| {
                let row = vec![
                    Value::str(&a.name),
                    Value::str(&a.tag),
                    Value::Number(a.min),
                    Value::Number(a.max),
                    Value::Number(a.default),
                ];
                vm.new_array(row)
            })
            .collect();
        let palettes: Vec<Value> = info
            .palettes
            .into_iter()
            .map(|p| {
                let colors = str_array(vm, p.colors);
                vm.new_array(vec![colors, Value::Bool(p.usable_with_light), Value::Bool(p.usable_with_dark)])
            })
            .collect();
        let axes = vm.new_array(axes);
        let palettes = vm.new_array(palettes);
        Ok(vm.new_array(vec![axes, palettes]))
    });
    global_set(vm, "__nirvanaFontInfo", Value::Object(info_fn));

    if let Err(e) = crate::host::eval_cached_prelude!(vm, FONT_LOADING_PRELUDE, "nirvana:font-loading") {
        eprintln!("nirvana_js: font loading prelude failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(family: &str, weight: &str) -> FaceDescriptors {
        FaceDescriptors {
            family: family.into(),
            style: "normal".into(),
            weight: weight.into(),
            stretch: "normal".into(),
            unicode_range: "U+0-10FFFF".into(),
        }
    }

    #[test]
    fn descriptor_lookup_by_attribute_name() {
        assert_eq!(descriptor_value("weight", "bold").as_deref(), Some("bold"));
        assert_eq!(descriptor_value("lineGapOverride", "10%").as_deref(), Some("10%"));
        assert_eq!(descriptor_value("width", "condensed").as_deref(), Some("condensed"));
        assert_eq!(descriptor_value("nope", "x"), None);
        assert_eq!(descriptor_value("display", "var(--x)"), None);
    }

    #[test]
    fn matching_reports_syntax_errors() {
        let faces = vec![face("Ahem", "400"), face("Ahem", "700")];
        assert_eq!(match_faces("12px Ahem", " ", &faces), Some((vec![0], true)));
        assert_eq!(match_faces("bold 12px Ahem", " ", &faces), Some((vec![1], true)));
        assert_eq!(match_faces("12px serif", " ", &faces), Some((vec![], false)));
        assert_eq!(match_faces("initial", " ", &faces), None);
        assert_eq!(match_faces("var(--x) serif", " ", &faces), None);
    }

    #[test]
    fn registration_rejects_bad_bytes() {
        assert!(!register_bytes("Bogus", "normal", "normal", &[0u8; 8]));
        assert!(!register_bytes("Bogus", "normal", "normal", &vec![0u8; MAX_FONT_BYTES + 1]));
        assert!(register_bytes("Nirvana Test Default", "normal", "normal", nirvana_font::DEFAULT_FONT_BYTES));
    }

    #[test]
    fn unregistration_takes_back_a_registered_face() {
        let bytes = nirvana_font::DEFAULT_FONT_BYTES;
        assert!(register_bytes("Nirvana Test Unreg", "bold", "italic", bytes));
        assert!(unregister_bytes("Nirvana Test Unreg", "bold", "italic", bytes));
        assert!(!unregister_bytes("Nirvana Test Unreg", "bold", "italic", bytes));
        assert!(register_bytes("", "normal", "normal", bytes));
    }
}
