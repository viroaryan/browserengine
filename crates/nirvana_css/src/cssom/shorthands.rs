//! Shorthand properties: expanding a shorthand's value into its longhands
//! (CSSOM "set a CSS declaration" for shorthands) and recombining longhands into the
//! shortest shorthand text (CSSOM "serialize a CSS value" for shorthands).

use super::properties::{Longhand, Shorthand, ShorthandKind, css_wide_keyword, longhand, parse_longhand_value};
use super::syntax::{Cv, Tok, split_commas, trim_ws};
use super::values::{DataType, has_substitution, matches_single};

/// One expanded longhand: name and canonical value.
pub type Expanded = Vec<(&'static str, String)>;

/// Marks a longhand that a shorthand with `var()` set: its value waits for substitution
/// and reads as the empty string, while the shorthand reads back its own text.
pub const PENDING_PREFIX: char = '\u{1}';

/// The stored text of a pending-substitution longhand set through `shorthand`.
pub fn pending_value(shorthand: &str, text: &str) -> String {
    format!("{PENDING_PREFIX}{shorthand}{PENDING_PREFIX}{text}")
}

/// Splits a pending longhand value into `(shorthand, text)`.
pub fn parse_pending(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix(PENDING_PREFIX)?;
    rest.split_once(PENDING_PREFIX)
}

fn lh(name: &str) -> &'static Longhand {
    longhand(name).unwrap_or_else(|| longhand("width").expect("width is a longhand"))
}

/// Checks `items` (no whitespace) as a value of longhand `name`.
fn valid(name: &str, items: &[&Cv]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut cvs = Vec::with_capacity(items.len() * 2);
    for (i, c) in items.iter().enumerate() {
        if i > 0 {
            cvs.push(Cv::Token(Tok::Whitespace));
        }
        cvs.push((*c).clone());
    }
    // CSS-wide keywords are not valid inside a shorthand's value.
    if css_wide_keyword(&cvs).is_some() {
        return None;
    }
    parse_longhand_value(lh(name), &cvs)
}

fn initial(name: &str) -> String {
    lh(name).initial.to_string()
}

fn items(cvs: &[Cv]) -> Vec<&Cv> {
    cvs.iter().filter(|c| !c.is_ws()).collect()
}

fn split_slash<'a>(items: &[&'a Cv]) -> Vec<Vec<&'a Cv>> {
    let mut out = vec![Vec::new()];
    for c in items {
        if c.is_delim('/') {
            out.push(Vec::new());
        } else if let Some(last) = out.last_mut() {
            last.push(*c);
        }
    }
    out
}

/// Expands `value` for `sh`. `None` when invalid.
pub fn expand(sh: &Shorthand, cvs: &[Cv]) -> Option<Expanded> {
    let cvs = trim_ws(cvs);
    if cvs.is_empty() {
        return None;
    }
    if let Some(k) = css_wide_keyword(cvs) {
        return Some(sh.longhands.iter().map(|l| (*l, k.to_string())).collect());
    }
    if has_substitution(cvs) {
        let text = super::syntax::serialize_cvs(cvs);
        return Some(sh.longhands.iter().map(|l| (*l, pending_value(sh.name, &text))).collect());
    }
    let it = items(cvs);
    match sh.kind {
        ShorthandKind::Box4 => expand_box(sh.longhands, &it),
        ShorthandKind::Pair => expand_pair(sh, &it),
        ShorthandKind::AnyOrder => {
            let vals = any_order(sh.longhands, &it)?;
            Some(sh.longhands.iter().zip(vals).map(|(l, v)| (*l, v.unwrap_or_else(|| initial(l)))).collect())
        }
        ShorthandKind::Border => expand_border(sh, &it),
        ShorthandKind::BorderRadius => expand_radius(sh.longhands, &it),
        ShorthandKind::Position => expand_position(sh.longhands, cvs),
        ShorthandKind::Background => expand_layers(sh, cvs, &BACKGROUND_LAYER),
        ShorthandKind::Mask => expand_layers(sh, cvs, &MASK_LAYER),
        ShorthandKind::Font => expand_font(sh, &it),
        ShorthandKind::FontVariant => expand_font_variant(sh, &it),
        ShorthandKind::FontSynthesis => expand_font_synthesis(sh, &it),
        ShorthandKind::Flex => expand_flex(&it),
        ShorthandKind::Transition => expand_transition(cvs),
        ShorthandKind::Animation => expand_animation(cvs),
        ShorthandKind::GridLine => expand_grid_line(sh.longhands, &it),
        ShorthandKind::GridArea => expand_grid_area(&it),
        ShorthandKind::GridTemplate => expand_grid_template(sh, &it),
        ShorthandKind::WhiteSpace => expand_white_space(&it),
        ShorthandKind::TextWrap => {
            let vals = any_order(sh.longhands, &it)?;
            Some(sh.longhands.iter().zip(vals).map(|(l, v)| (*l, v.unwrap_or_else(|| initial(l)))).collect())
        }
        ShorthandKind::Container => {
            let parts = split_slash(&it);
            if parts.len() > 2 {
                return None;
            }
            let name = valid("container-name", &parts[0])?;
            let ty = match parts.get(1) {
                Some(p) => valid("container-type", p)?,
                None => "normal".into(),
            };
            Some(vec![("container-name", name), ("container-type", ty)])
        }
        ShorthandKind::ContainIntrinsicSize => expand_split_pair(sh.longhands, &it, true),
        ShorthandKind::BorderImage => expand_border_image(&it),
        ShorthandKind::TextEmphasis | ShorthandKind::TextStroke | ShorthandKind::Columns => {
            if sh.kind == ShorthandKind::Columns {
                return expand_columns(&it);
            }
            let vals = any_order(sh.longhands, &it)?;
            Some(sh.longhands.iter().zip(vals).map(|(l, v)| (*l, v.unwrap_or_else(|| initial(l)))).collect())
        }
        ShorthandKind::Timeline => expand_timeline(sh, cvs),
        ShorthandKind::Offset => expand_offset(&it),
        ShorthandKind::PageBreak => {
            if it.len() != 1 {
                return None;
            }
            let v = match it[0].ident().map(str::to_ascii_lowercase)?.as_str() {
                "always" => "page".to_string(),
                k @ ("auto" | "avoid" | "left" | "right") => k.to_string(),
                _ => return None,
            };
            if sh.name == "page-break-inside" && v != "auto" && v != "avoid" {
                return None;
            }
            Some(vec![(sh.longhands[0], v)])
        }
        ShorthandKind::Overscroll => expand_pair(sh, &it),
        ShorthandKind::PositionTry => {
            let (order, rest) = match it.first().and_then(|c| valid("position-try-order", &[c])) {
                Some(o) if it.len() > 1 => (o, &it[1..]),
                _ => ("normal".to_string(), &it[..]),
            };
            let fb = valid("position-try-fallbacks", rest)?;
            Some(vec![("position-try-order", order), ("position-try-fallbacks", fb)])
        }
        ShorthandKind::AnimationRange => {
            let lists = split_commas(cvs);
            let mut starts = Vec::new();
            let mut ends = Vec::new();
            for l in lists {
                let li = items(l);
                let (a, b) = split_two(&li, "animation-range-start", "animation-range-end")?;
                starts.push(a);
                ends.push(b.unwrap_or_else(|| "normal".into()));
            }
            Some(vec![("animation-range-start", starts.join(", ")), ("animation-range-end", ends.join(", "))])
        }
        ShorthandKind::ListStyle => expand_list_style(&it),
    }
}

/// Splits `items` into a value for `a` followed by an optional value for `b`, trying
/// every split point.
fn split_two(items: &[&Cv], a: &str, b: &str) -> Option<(String, Option<String>)> {
    if let Some(v) = valid(a, items) {
        return Some((v, None));
    }
    for k in 1..items.len() {
        if let (Some(x), Some(y)) = (valid(a, &items[..k]), valid(b, &items[k..])) {
            return Some((x, Some(y)));
        }
    }
    None
}

fn expand_box(longhands: &[&'static str], it: &[&Cv]) -> Option<Expanded> {
    if it.is_empty() || it.len() > 4 {
        return None;
    }
    let mut v = Vec::with_capacity(it.len());
    for (k, c) in it.iter().enumerate() {
        v.push(valid(longhands[k], &[c])?);
    }
    let (t, r, b, l) = match v.len() {
        1 => (v[0].clone(), v[0].clone(), v[0].clone(), v[0].clone()),
        2 => (v[0].clone(), v[1].clone(), v[0].clone(), v[1].clone()),
        3 => (v[0].clone(), v[1].clone(), v[2].clone(), v[1].clone()),
        _ => (v[0].clone(), v[1].clone(), v[2].clone(), v[3].clone()),
    };
    Some(vec![(longhands[0], t), (longhands[1], r), (longhands[2], b), (longhands[3], l)])
}

fn expand_pair(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    let (a, b) = sh.longhands.split_first().map(|(a, rest)| (*a, rest[0]))?;
    let (x, y) = split_two(it, a, b)?;
    let y = match y {
        Some(y) => y,
        None => {
            // The second value mirrors the first; `place-*` maps a first value the
            // justify-* longhand cannot take (`baseline` variants) to `start`-ish
            // defaults per CSS Align §8.
            match valid(b, it) {
                Some(v) => v,
                None if sh.name.starts_with("place-")
                    && x.contains("baseline") => {
                        if b == "justify-content" { "start".into() } else { x.clone() }
                    }
                None => return None,
            }
        }
    };
    if sh.name == "place-content" && x.contains("baseline") && y.contains("baseline") {
        return Some(vec![(a, x), (b, "start".into())]);
    }
    Some(vec![(a, x), (b, y)])
}

fn expand_split_pair(longhands: &[&'static str], it: &[&Cv], mirror: bool) -> Option<Expanded> {
    let (x, y) = split_two(it, longhands[0], longhands[1])?;
    let y = match y {
        Some(y) => y,
        None if mirror => x.clone(),
        None => initial(longhands[1]),
    };
    Some(vec![(longhands[0], x), (longhands[1], y)])
}

/// Matches components of `items` in any order, each to one of `longhands`, each at
/// most once. Returns the value for each longhand (`None` = not given).
fn any_order(longhands: &[&'static str], it: &[&Cv]) -> Option<Vec<Option<String>>> {
    fn go(longhands: &[&'static str], it: &[&Cv], pos: usize, acc: &mut Vec<Option<String>>) -> bool {
        if pos == it.len() {
            return acc.iter().any(Option::is_some);
        }
        for k in 0..longhands.len() {
            if acc[k].is_some() {
                continue;
            }
            // Longest component first, so `first baseline` stays one value.
            for end in (pos + 1..=it.len()).rev() {
                if let Some(v) = valid(longhands[k], &it[pos..end]) {
                    acc[k] = Some(v);
                    if go(longhands, it, end, acc) {
                        return true;
                    }
                    acc[k] = None;
                }
            }
        }
        false
    }
    let mut acc = vec![None; longhands.len()];
    if go(longhands, it, 0, &mut acc) { Some(acc) } else { None }
}

fn expand_border(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    let sides = if sh.name == "border" { 4 } else { 2 };
    let width = sh.longhands[0];
    let style = sh.longhands[sides];
    let color = sh.longhands[2 * sides];
    let vals = any_order(&[width, style, color], it)?;
    let mut out = Vec::new();
    for (group, v) in vals.into_iter().enumerate() {
        let base = group * sides;
        let value = v.unwrap_or_else(|| initial(sh.longhands[base]));
        for k in 0..sides {
            out.push((sh.longhands[base + k], value.clone()));
        }
    }
    for l in &sh.longhands[3 * sides..] {
        out.push((*l, initial(l)));
    }
    Some(out)
}

fn box_values<T: Clone>(v: &[T]) -> Option<[T; 4]> {
    Some(match v.len() {
        1 => [v[0].clone(), v[0].clone(), v[0].clone(), v[0].clone()],
        2 => [v[0].clone(), v[1].clone(), v[0].clone(), v[1].clone()],
        3 => [v[0].clone(), v[1].clone(), v[2].clone(), v[1].clone()],
        4 => [v[0].clone(), v[1].clone(), v[2].clone(), v[3].clone()],
        _ => return None,
    })
}

fn expand_radius(longhands: &[&'static str], it: &[&Cv]) -> Option<Expanded> {
    let parts = split_slash(it);
    if parts.len() > 2 || parts.iter().any(Vec::is_empty) {
        return None;
    }
    let one = |c: &&Cv| -> Option<String> {
        if matches_single(DataType::NonNegLengthPercentage, c) { valid("padding-top", &[c]) } else { None }
    };
    let h: Vec<String> = parts[0].iter().map(one).collect::<Option<_>>()?;
    let h = box_values(&h)?;
    let v = match parts.get(1) {
        Some(p) => box_values(&p.iter().map(one).collect::<Option<Vec<_>>>()?)?,
        None => h.clone(),
    };
    Some(
        longhands
            .iter()
            .enumerate()
            .map(|(k, l)| (*l, if h[k] == v[k] { h[k].clone() } else { format!("{} {}", h[k], v[k]) }))
            .collect(),
    )
}

/// One `<position>` split into its horizontal and vertical parts.
fn split_position(it: &[&Cv]) -> Option<(String, String)> {
    let canon = |c: &&Cv| valid("background-position-x", &[c]).or_else(|| valid("background-position-y", &[c]));
    let is_h = |c: &&Cv| c.is_ident("left") || c.is_ident("right");
    let is_v = |c: &&Cv| c.is_ident("top") || c.is_ident("bottom");
    let is_c = |c: &&Cv| c.is_ident("center");
    let lp = |c: &&Cv| matches_single(DataType::LengthPercentage, c);
    match it.len() {
        1 => {
            let a = canon(&it[0])?;
            if is_v(&it[0]) { Some(("center".into(), a)) } else if is_h(&it[0]) || is_c(&it[0]) || lp(&it[0]) { Some((a, "center".into())) } else { None }
        }
        2 => {
            let (a, b) = (&it[0], &it[1]);
            if (is_v(a) || (is_c(a) && is_h(b))) && (is_h(b) || is_c(b)) {
                return Some((canon(b)?, canon(a)?));
            }
            if (is_h(a) || is_c(a) || lp(a)) && (is_v(b) || is_c(b) || lp(b)) {
                return Some((canon(a)?, canon(b)?));
            }
            None
        }
        3 | 4 => {
            // Keyword-offset pairs.
            let mut groups: Vec<Vec<&Cv>> = Vec::new();
            for c in it {
                if lp(c) {
                    groups.last_mut()?.push(*c);
                } else {
                    groups.push(vec![*c]);
                }
            }
            if groups.len() != 2 || groups.iter().any(|g| g.len() > 2) {
                return None;
            }
            let text = |g: &Vec<&Cv>, axis: &str| valid(axis, g);
            let first_vertical = is_v(&groups[0][0]) || (is_c(&groups[0][0]) && is_h(&groups[1][0]));
            let (hg, vg) = if first_vertical { (&groups[1], &groups[0]) } else { (&groups[0], &groups[1]) };
            if !(is_h(&hg[0]) || is_c(&hg[0])) || !(is_v(&vg[0]) || is_c(&vg[0])) {
                return None;
            }
            if (is_c(&hg[0]) && hg.len() > 1) || (is_c(&vg[0]) && vg.len() > 1) {
                return None;
            }
            Some((text(hg, "background-position-x")?, text(vg, "background-position-y")?))
        }
        _ => None,
    }
}

fn expand_position(longhands: &[&'static str], cvs: &[Cv]) -> Option<Expanded> {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for layer in split_commas(cvs) {
        let (x, y) = split_position(&items(layer))?;
        xs.push(x);
        ys.push(y);
    }
    Some(vec![(longhands[0], xs.join(", ")), (longhands[1], ys.join(", "))])
}

/// The parts of one background or mask layer.
struct LayerSpec {
    image: &'static str,
    position: Option<(&'static str, &'static str)>,
    mask_position: Option<&'static str>,
    size: &'static str,
    repeat: &'static str,
    attachment: Option<&'static str>,
    origin: &'static str,
    clip: &'static str,
    extra: &'static [&'static str],
    color: Option<&'static str>,
}

static BACKGROUND_LAYER: LayerSpec = LayerSpec {
    image: "background-image",
    position: Some(("background-position-x", "background-position-y")),
    mask_position: None,
    size: "background-size",
    repeat: "background-repeat",
    attachment: Some("background-attachment"),
    origin: "background-origin",
    clip: "background-clip",
    extra: &[],
    color: Some("background-color"),
};

static MASK_LAYER: LayerSpec = LayerSpec {
    image: "mask-image",
    position: None,
    mask_position: Some("mask-position"),
    size: "mask-size",
    repeat: "mask-repeat",
    attachment: None,
    origin: "mask-origin",
    clip: "mask-clip",
    extra: &["mask-composite", "mask-mode"],
    color: None,
};

#[derive(Default, Clone)]
struct Layer {
    image: Option<String>,
    pos: Option<(String, String)>,
    mask_pos: Option<String>,
    size: Option<String>,
    repeat: Option<String>,
    attachment: Option<String>,
    boxes: Vec<String>,
    extra: Vec<Option<String>>,
    color: Option<String>,
}

fn parse_layer(spec: &LayerSpec, it: &[&Cv], last: bool) -> Option<Layer> {
    let mut layer = Layer { extra: vec![None; spec.extra.len()], ..Layer::default() };
    let mut i = 0;
    'outer: while i < it.len() {
        let c = it[i];
        if layer.image.is_none()
            && let Some(v) = valid(spec.image, &[c])
        {
            layer.image = Some(v);
            i += 1;
            continue;
        }
        // Position, optionally followed by `/ size`.
        if layer.pos.is_none() && layer.mask_pos.is_none() {
            let slash = it[i..].iter().position(|c| c.is_delim('/')).map(|p| i + p);
            let max_end = slash.unwrap_or(it.len()).min(i + 4);
            for end in (i + 1..=max_end).rev() {
                if let Some((x, y)) = split_position(&it[i..end]) {
                    if spec.position.is_some() {
                        layer.pos = Some((x, y));
                    } else {
                        layer.mask_pos = Some(valid(spec.mask_position.unwrap_or("mask-position"), &it[i..end])?);
                    }
                    i = end;
                    if it.get(i).is_some_and(|c| c.is_delim('/')) {
                        let size_end = (i + 2..=(i + 3).min(it.len())).rev().find(|&e| valid(spec.size, &it[i + 1..e]).is_some())?;
                        layer.size = valid(spec.size, &it[i + 1..size_end]);
                        i = size_end;
                    }
                    continue 'outer;
                }
            }
        }
        if layer.repeat.is_none() {
            for end in (i + 1..=(i + 2).min(it.len())).rev() {
                if let Some(v) = valid(spec.repeat, &it[i..end]) {
                    layer.repeat = Some(v);
                    i = end;
                    continue 'outer;
                }
            }
        }
        if let Some(att) = spec.attachment
            && layer.attachment.is_none()
            && let Some(v) = valid(att, &[c])
        {
            layer.attachment = Some(v);
            i += 1;
            continue;
        }
        if layer.boxes.len() < 2 {
            let target = if layer.boxes.is_empty() { spec.origin } else { spec.clip };
            if let Some(v) = valid(target, &[c]).or_else(|| valid(spec.clip, &[c]).filter(|_| !layer.boxes.is_empty())) {
                layer.boxes.push(v);
                i += 1;
                continue;
            }
        }
        for (k, e) in spec.extra.iter().enumerate() {
            if layer.extra[k].is_none()
                && let Some(v) = valid(e, &[c])
            {
                layer.extra[k] = Some(v);
                i += 1;
                continue 'outer;
            }
        }
        if let Some(col) = spec.color
            && last
            && layer.color.is_none()
            && let Some(v) = valid(col, &[c])
        {
            layer.color = Some(v);
            i += 1;
            continue;
        }
        return None;
    }
    Some(layer)
}

fn expand_layers(sh: &Shorthand, cvs: &[Cv], spec: &LayerSpec) -> Option<Expanded> {
    let layers_cvs = split_commas(cvs);
    let n = layers_cvs.len();
    let mut layers = Vec::with_capacity(n);
    for (k, l) in layers_cvs.iter().enumerate() {
        let li = items(l);
        if li.is_empty() {
            return None;
        }
        layers.push(parse_layer(spec, &li, k + 1 == n)?);
    }
    let join = |f: &dyn Fn(&Layer) -> String| layers.iter().map(f).collect::<Vec<_>>().join(", ");
    let mut out: Expanded = Vec::new();
    for l in sh.longhands {
        let v = if *l == spec.image {
            join(&|x| x.image.clone().unwrap_or_else(|| "none".into()))
        } else if Some(*l) == spec.position.map(|p| p.0) {
            join(&|x| x.pos.as_ref().map_or("0%".into(), |p| p.0.clone()))
        } else if Some(*l) == spec.position.map(|p| p.1) {
            join(&|x| x.pos.as_ref().map_or("0%".into(), |p| p.1.clone()))
        } else if Some(*l) == spec.mask_position {
            join(&|x| x.mask_pos.clone().unwrap_or_else(|| "0% 0%".into()))
        } else if *l == spec.size {
            join(&|x| x.size.clone().unwrap_or_else(|| "auto".into()))
        } else if *l == spec.repeat {
            join(&|x| x.repeat.clone().unwrap_or_else(|| "repeat".into()))
        } else if Some(*l) == spec.attachment {
            join(&|x| x.attachment.clone().unwrap_or_else(|| "scroll".into()))
        } else if *l == spec.origin {
            join(&|x| x.boxes.first().cloned().unwrap_or_else(|| initial(spec.origin)))
        } else if *l == spec.clip {
            join(&|x| x.boxes.get(1).or(x.boxes.first()).cloned().unwrap_or_else(|| initial(spec.clip)))
        } else if Some(*l) == spec.color {
            layers.last().and_then(|x| x.color.clone()).unwrap_or_else(|| "transparent".into())
        } else if let Some(k) = spec.extra.iter().position(|e| e == l) {
            join(&|x| x.extra[k].clone().unwrap_or_else(|| initial(spec.extra[k])))
        } else {
            initial(l)
        };
        out.push((*l, v));
    }
    Some(out)
}

const SYSTEM_FONTS: &[&str] = &["caption", "icon", "menu", "message-box", "small-caption", "status-bar"];

fn expand_font(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    let mut vals: Vec<(&'static str, String)> = sh.longhands.iter().map(|l| (*l, initial(l))).collect();
    let set = |vals: &mut Vec<(&'static str, String)>, name: &str, v: String| {
        if let Some(e) = vals.iter_mut().find(|e| e.0 == name) {
            e.1 = v;
        }
    };
    if it.len() == 1
        && let Some(k) = it[0].ident().map(str::to_ascii_lowercase).filter(|k| SYSTEM_FONTS.contains(&k.as_str()))
    {
        set(&mut vals, "font-family", k);
        return Some(vals);
    }
    let mut i = 0;
    let mut seen = [false; 4];
    let mut normals = 0;
    // Up to four of style, variant (normal | small-caps), weight, stretch keyword.
    while i < it.len() && seen.iter().filter(|s| **s).count() + normals < 4 {
        let c = it[i];
        if c.is_ident("normal") {
            normals += 1;
            i += 1;
            continue;
        }
        if !seen[0] && (c.is_ident("italic") || c.is_ident("oblique")) {
            let mut v = c.ident()?.to_ascii_lowercase();
            if v == "oblique" && it.get(i + 1).is_some_and(|n| matches_single(DataType::Angle, n)) {
                v = valid("font-style", &it[i..i + 2])?;
                i += 1;
            }
            set(&mut vals, "font-style", v);
            seen[0] = true;
            i += 1;
            continue;
        }
        if !seen[1] && c.is_ident("small-caps") {
            set(&mut vals, "font-variant-caps", "small-caps".into());
            seen[1] = true;
            i += 1;
            continue;
        }
        if !seen[2]
            && (c.is_ident("bold") || c.is_ident("bolder") || c.is_ident("lighter") || matches!(c, Cv::Token(Tok::Number { value, .. }) if (1.0..=1000.0).contains(value)))
        {
            set(&mut vals, "font-weight", valid("font-weight", &[c])?);
            seen[2] = true;
            i += 1;
            continue;
        }
        if !seen[3]
            && c.ident().is_some()
            && let Some(v) = valid("font-stretch", &[c]).filter(|v| v != "normal")
        {
            set(&mut vals, "font-stretch", v);
            seen[3] = true;
            i += 1;
            continue;
        }
        break;
    }
    let size = valid("font-size", &[it.get(i)?])?;
    set(&mut vals, "font-size", size);
    i += 1;
    if it.get(i).is_some_and(|c| c.is_delim('/')) {
        let lh = valid("line-height", &[it.get(i + 1)?])?;
        set(&mut vals, "line-height", lh);
        i += 2;
    }
    let family_cvs: Vec<Cv> = rebuild(&it[i..]);
    if family_cvs.is_empty() {
        return None;
    }
    let fam = parse_longhand_value(lh("font-family"), &family_cvs)?;
    if css_wide_keyword(&family_cvs).is_some() {
        return None;
    }
    set(&mut vals, "font-family", fam);
    Some(vals)
}

/// Rebuilds component values from items, putting whitespace back between items that
/// are not commas.
fn rebuild(it: &[&Cv]) -> Vec<Cv> {
    let mut out = Vec::with_capacity(it.len() * 2);
    for (k, c) in it.iter().enumerate() {
        if k > 0 && !c.is_comma() && !it[k - 1].is_comma() {
            out.push(Cv::Token(Tok::Whitespace));
        }
        out.push((*c).clone());
    }
    out
}

fn expand_font_variant(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    let mut groups: Vec<Vec<&Cv>> = vec![Vec::new(); sh.longhands.len()];
    if it.len() == 1 && (it[0].is_ident("normal") || it[0].is_ident("none")) {
        return Some(
            sh.longhands
                .iter()
                .map(|l| (*l, if *l == "font-variant-ligatures" && it[0].is_ident("none") { "none".into() } else { "normal".into() }))
                .collect(),
        );
    }
    for c in it {
        if c.is_ident("normal") {
            return None;
        }
        let k = sh.longhands.iter().position(|l| valid(l, &[c]).is_some() && !c.is_ident("none") || (*l == "font-variant-ligatures" && c.is_ident("none")))?;
        groups[k].push(*c);
    }
    let mut out = Vec::new();
    for (k, l) in sh.longhands.iter().enumerate() {
        let v = if groups[k].is_empty() { "normal".into() } else { valid(l, &groups[k])? };
        out.push((*l, v));
    }
    Some(out)
}

fn expand_font_synthesis(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    if it.len() == 1 && it[0].is_ident("none") {
        return Some(sh.longhands.iter().map(|l| (*l, "none".to_string())).collect());
    }
    let mut on = [false; 4];
    for c in it {
        let k = match c.ident()?.to_ascii_lowercase().as_str() {
            "weight" => 0,
            "style" => 1,
            "small-caps" => 2,
            "position" => 3,
            _ => return None,
        };
        if on[k] {
            return None;
        }
        on[k] = true;
    }
    Some(sh.longhands.iter().enumerate().map(|(k, l)| (*l, if on[k] { "auto" } else { "none" }.to_string())).collect())
}

fn expand_flex(it: &[&Cv]) -> Option<Expanded> {
    let mk = |g: &str, s: &str, b: &str| Some(vec![("flex-grow", g.to_string()), ("flex-shrink", s.to_string()), ("flex-basis", b.to_string())]);
    if it.len() == 1 && it[0].is_ident("none") {
        return mk("0", "0", "auto");
    }
    let mut nums: Vec<String> = Vec::new();
    let mut basis: Option<String> = None;
    let mut basis_pos = 0;
    for (k, c) in it.iter().enumerate() {
        if matches!(c, Cv::Token(Tok::Number { .. })) && nums.len() < 2 && (basis.is_none() || basis_pos == 0) {
            // Two numbers must be adjacent.
            if nums.len() == 1 && basis.is_some() {
                return None;
            }
            nums.push(valid("flex-grow", &[c])?);
        } else if basis.is_none() {
            basis = Some(valid("flex-basis", &[c])?);
            basis_pos = k;
        } else {
            return None;
        }
    }
    if nums.is_empty() && basis.is_none() {
        return None;
    }
    if nums.is_empty() && basis.as_deref() == Some("auto") && it.len() == 1 {
        return mk("1", "1", "auto");
    }
    let grow = nums.first().cloned().unwrap_or_else(|| "1".into());
    let shrink = nums.get(1).cloned().unwrap_or_else(|| "1".into());
    let basis = basis.unwrap_or_else(|| "0%".into());
    mk(&grow, &shrink, &basis)
}

fn expand_transition(cvs: &[Cv]) -> Option<Expanded> {
    let names = ["transition-property", "transition-duration", "transition-timing-function", "transition-delay", "transition-behavior"];
    let items_list = split_commas(cvs);
    let n = items_list.len();
    let mut cols: Vec<Vec<String>> = vec![Vec::new(); 5];
    for item in &items_list {
        let it = items(item);
        let (mut prop, mut dur, mut ease, mut delay, mut beh) = (None, None, None, None, None);
        for c in &it {
            if matches_single(DataType::Time, c) {
                if dur.is_none() {
                    dur = Some(valid("transition-duration", &[c])?);
                } else if delay.is_none() {
                    delay = Some(valid("transition-delay", &[c])?);
                } else {
                    return None;
                }
            } else if ease.is_none() && matches_single(DataType::TimingFunction, c) {
                ease = Some(valid("transition-timing-function", &[c])?);
            } else if beh.is_none() && (c.is_ident("normal") || c.is_ident("allow-discrete")) {
                beh = Some(c.ident()?.to_ascii_lowercase());
            } else if prop.is_none() && c.ident().is_some() {
                // `none` is only valid as the sole item.
                if c.is_ident("none") && n > 1 {
                    return None;
                }
                prop = Some(valid("transition-property", &[c])?);
            } else {
                return None;
            }
        }
        if it.is_empty() {
            return None;
        }
        cols[0].push(prop.unwrap_or_else(|| "all".into()));
        cols[1].push(dur.unwrap_or_else(|| "0s".into()));
        cols[2].push(ease.unwrap_or_else(|| "ease".into()));
        cols[3].push(delay.unwrap_or_else(|| "0s".into()));
        cols[4].push(beh.unwrap_or_else(|| "normal".into()));
    }
    Some(names.iter().zip(cols).map(|(n, c)| (*n, c.join(", "))).collect())
}

fn expand_animation(cvs: &[Cv]) -> Option<Expanded> {
    let names = [
        "animation-name",
        "animation-duration",
        "animation-timing-function",
        "animation-delay",
        "animation-iteration-count",
        "animation-direction",
        "animation-fill-mode",
        "animation-play-state",
        "animation-timeline",
        "animation-range-start",
        "animation-range-end",
        "animation-composition",
    ];
    let mut cols: Vec<Vec<String>> = vec![Vec::new(); names.len()];
    for item in split_commas(cvs) {
        let it = items(item);
        if it.is_empty() {
            return None;
        }
        let mut slot: Vec<Option<String>> = vec![None; 8];
        for c in &it {
            let time = matches_single(DataType::Time, c);
            if time && slot[1].is_none() {
                slot[1] = Some(valid("animation-duration", &[c])?);
            } else if time && slot[3].is_none() {
                slot[3] = Some(valid("animation-delay", &[c])?);
            } else if slot[2].is_none() && matches_single(DataType::TimingFunction, c) {
                slot[2] = Some(valid("animation-timing-function", &[c])?);
            } else if slot[4].is_none() && (c.is_ident("infinite") || matches!(c, Cv::Token(Tok::Number { .. }))) {
                slot[4] = Some(valid("animation-iteration-count", &[c])?);
            } else if slot[5].is_none() && ["normal", "reverse", "alternate", "alternate-reverse"].iter().any(|k| c.is_ident(k)) && !(c.is_ident("normal") && slot[5].is_none() && it.iter().filter(|x| x.is_ident("normal")).count() == 0) {
                slot[5] = Some(c.ident()?.to_ascii_lowercase());
            } else if slot[6].is_none() && ["none", "forwards", "backwards", "both"].iter().any(|k| c.is_ident(k)) && !(c.is_ident("none") && slot[0].is_none() && it.len() == 1) {
                slot[6] = Some(c.ident()?.to_ascii_lowercase());
            } else if slot[7].is_none() && (c.is_ident("running") || c.is_ident("paused")) {
                slot[7] = Some(c.ident()?.to_ascii_lowercase());
            } else if slot[0].is_none() && (c.ident().is_some() || matches!(c, Cv::Token(Tok::Str(_)))) {
                slot[0] = Some(valid("animation-name", &[c])?);
            } else {
                return None;
            }
        }
        let defaults = ["none", "auto", "ease", "0s", "1", "normal", "none", "running"];
        for k in 0..8 {
            cols[k].push(slot[k].take().unwrap_or_else(|| defaults[k].to_string()));
        }
        cols[8].push("auto".into());
        cols[9].push("normal".into());
        cols[10].push("normal".into());
        cols[11].push("replace".into());
    }
    Some(names.iter().zip(cols).map(|(n, c)| (*n, c.join(", "))).collect())
}

fn is_custom_ident_value(v: &str) -> bool {
    !v.is_empty() && v != "auto" && !v.contains(' ') && !v.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
}

fn expand_grid_line(longhands: &[&'static str], it: &[&Cv]) -> Option<Expanded> {
    let parts = split_slash(it);
    if parts.len() > 2 {
        return None;
    }
    let start = valid(longhands[0], &parts[0])?;
    let end = match parts.get(1) {
        Some(p) => valid(longhands[1], p)?,
        None if is_custom_ident_value(&start) => start.clone(),
        None => "auto".into(),
    };
    Some(vec![(longhands[0], start), (longhands[1], end)])
}

fn expand_grid_area(it: &[&Cv]) -> Option<Expanded> {
    let parts = split_slash(it);
    if parts.len() > 4 {
        return None;
    }
    let names = ["grid-row-start", "grid-column-start", "grid-row-end", "grid-column-end"];
    let mut vals: Vec<String> = Vec::new();
    for (k, p) in parts.iter().enumerate() {
        vals.push(valid(names[k], p)?);
    }
    let fallback = |v: &String| if is_custom_ident_value(v) { v.clone() } else { "auto".into() };
    while vals.len() < 4 {
        let k = vals.len();
        let src = if k == 1 { &vals[0] } else { &vals[k - 2] };
        vals.push(fallback(src));
    }
    Some(names.iter().zip(vals).map(|(n, v)| (*n, v)).collect())
}

fn expand_grid_template(sh: &Shorthand, it: &[&Cv]) -> Option<Expanded> {
    let full = sh.name == "grid";
    let mut out: Expanded = sh.longhands.iter().map(|l| (*l, initial(l))).collect();
    let set = |out: &mut Expanded, n: &str, v: String| {
        if let Some(e) = out.iter_mut().find(|e| e.0 == n) {
            e.1 = v;
        }
    };
    if it.len() == 1 && it[0].is_ident("none") {
        return Some(out);
    }
    let parts = split_slash(it);
    if parts.len() > 2 {
        return None;
    }
    let canon = |p: &[&Cv]| -> Option<String> {
        if p.is_empty() {
            return None;
        }
        Some(super::values::canonical(&rebuild(p), super::values::Canon::PreserveIdents))
    };
    // `grid`: auto-flow forms.
    if full {
        let has_auto_flow = |p: &[&Cv]| p.iter().any(|c| c.is_ident("auto-flow"));
        if parts.len() == 2 && has_auto_flow(&parts[1]) {
            let dense = parts[1].iter().any(|c| c.is_ident("dense"));
            let rest: Vec<&Cv> = parts[1].iter().copied().filter(|c| !c.is_ident("auto-flow") && !c.is_ident("dense")).collect();
            set(&mut out, "grid-template-rows", canon(&parts[0])?);
            set(&mut out, "grid-auto-flow", if dense { "column dense".into() } else { "column".into() });
            if !rest.is_empty() {
                set(&mut out, "grid-auto-columns", canon(&rest)?);
            }
            return Some(out);
        }
        if parts.len() == 2 && has_auto_flow(&parts[0]) {
            let dense = parts[0].iter().any(|c| c.is_ident("dense"));
            let rest: Vec<&Cv> = parts[0].iter().copied().filter(|c| !c.is_ident("auto-flow") && !c.is_ident("dense")).collect();
            set(&mut out, "grid-template-columns", canon(&parts[1])?);
            set(&mut out, "grid-auto-flow", if dense { "row dense".into() } else { "row".into() });
            if !rest.is_empty() {
                set(&mut out, "grid-auto-rows", canon(&rest)?);
            }
            return Some(out);
        }
    }
    let strings: Vec<String> = parts[0]
        .iter()
        .filter_map(|c| match c {
            Cv::Token(Tok::Str(s)) => Some(super::syntax::serialize_string(s)),
            _ => None,
        })
        .collect();
    if strings.is_empty() {
        if parts.len() != 2 {
            return None;
        }
        set(&mut out, "grid-template-rows", canon(&parts[0])?);
        set(&mut out, "grid-template-columns", canon(&parts[1])?);
        return Some(out);
    }
    // Areas form: `[names]? "row" <size>? [names]?` repeated, `/ columns`.
    let row_sizes: Vec<&Cv> = parts[0].iter().copied().filter(|c| !matches!(c, Cv::Token(Tok::Str(_)))).collect();
    let mut rows_text = Vec::new();
    for (idx, c) in parts[0].iter().enumerate() {
        match c {
            Cv::Token(Tok::Str(_)) => {
                // A row with no explicit size is `auto`.
                let next_is_size = parts[0].get(idx + 1).is_some_and(|n| !matches!(n, Cv::Token(Tok::Str(_)) | Cv::Block { .. }));
                if !next_is_size {
                    rows_text.push("auto".to_string());
                }
            }
            other => rows_text.push(super::values::canonical(&[(*other).clone()], super::values::Canon::PreserveIdents)),
        }
    }
    let _ = row_sizes;
    set(&mut out, "grid-template-areas", strings.join(" "));
    set(&mut out, "grid-template-rows", rows_text.join(" "));
    if let Some(cols) = parts.get(1) {
        set(&mut out, "grid-template-columns", canon(cols)?);
    }
    Some(out)
}

fn expand_white_space(it: &[&Cv]) -> Option<Expanded> {
    let pair = |c: &str, w: &str| Some(vec![("white-space-collapse", c.to_string()), ("text-wrap-mode", w.to_string())]);
    if it.len() == 1 {
        match it[0].ident().map(str::to_ascii_lowercase).as_deref() {
            Some("normal") => return pair("collapse", "wrap"),
            Some("pre") => return pair("preserve", "nowrap"),
            Some("nowrap") => return pair("collapse", "nowrap"),
            Some("pre-wrap") => return pair("preserve", "wrap"),
            Some("pre-line") => return pair("preserve-breaks", "wrap"),
            Some("break-spaces") => return pair("break-spaces", "wrap"),
            _ => {}
        }
    }
    let vals = any_order(&["white-space-collapse", "text-wrap-mode"], it)?;
    let c = vals[0].clone().unwrap_or_else(|| "collapse".into());
    let w = vals[1].clone().unwrap_or_else(|| "wrap".into());
    pair(&c, &w)
}

fn expand_border_image(it: &[&Cv]) -> Option<Expanded> {
    let names = ["border-image-source", "border-image-slice", "border-image-width", "border-image-outset", "border-image-repeat"];
    let mut source = None;
    let mut repeat = None;
    let mut slice_group: Option<(String, Option<String>, Option<String>)> = None;
    let mut i = 0;
    'outer: while i < it.len() {
        if source.is_none()
            && let Some(v) = valid("border-image-source", &[it[i]])
        {
            source = Some(v);
            i += 1;
            continue;
        }
        if repeat.is_none() {
            for end in (i + 1..=(i + 2).min(it.len())).rev() {
                if let Some(v) = valid("border-image-repeat", &it[i..end]) {
                    repeat = Some(v);
                    i = end;
                    continue 'outer;
                }
            }
        }
        if slice_group.is_none() {
            // slice [ / width? [ / outset ]? ]?
            let mut end = i;
            while end < it.len() && !it[end].is_delim('/') && (matches!(it[end], Cv::Token(Tok::Number { .. } | Tok::Percentage { .. })) || it[end].is_ident("fill")) {
                end += 1;
            }
            let slice = valid("border-image-slice", &it[i..end])?;
            let mut width = None;
            let mut outset = None;
            let mut j = end;
            if it.get(j).is_some_and(|c| c.is_delim('/')) {
                let mut e = j + 1;
                while e < it.len() && !it[e].is_delim('/') && valid("border-image-width", &it[j + 1..=e]).is_some() {
                    e += 1;
                }
                if e > j + 1 {
                    width = Some(valid("border-image-width", &it[j + 1..e])?);
                }
                j = e;
                if it.get(j).is_some_and(|c| c.is_delim('/')) {
                    let mut e2 = j + 1;
                    while e2 < it.len() && valid("border-image-outset", &it[j + 1..=e2]).is_some() {
                        e2 += 1;
                    }
                    outset = Some(valid("border-image-outset", &it[j + 1..e2])?);
                    j = e2;
                } else if width.is_none() {
                    return None;
                }
            }
            slice_group = Some((slice, width, outset));
            i = j;
            continue;
        }
        return None;
    }
    let (slice, width, outset) = slice_group.unwrap_or_else(|| ("100%".into(), None, None));
    let vals = [
        source.unwrap_or_else(|| "none".into()),
        slice,
        width.unwrap_or_else(|| "1".into()),
        outset.unwrap_or_else(|| "0".into()),
        repeat.unwrap_or_else(|| "stretch".into()),
    ];
    Some(names.iter().zip(vals).map(|(n, v)| (*n, v)).collect())
}

fn expand_columns(it: &[&Cv]) -> Option<Expanded> {
    if it.is_empty() || it.len() > 2 {
        return None;
    }
    let mut width = None;
    let mut count = None;
    let mut autos = 0;
    for c in it {
        if c.is_ident("auto") {
            autos += 1;
        } else if matches!(c, Cv::Token(Tok::Number { .. })) && count.is_none() {
            count = Some(valid("column-count", &[c])?);
        } else if width.is_none() {
            width = Some(valid("column-width", &[c])?);
        } else {
            return None;
        }
    }
    let _ = autos;
    Some(vec![("column-width", width.unwrap_or_else(|| "auto".into())), ("column-count", count.unwrap_or_else(|| "auto".into()))])
}

fn expand_timeline(sh: &Shorthand, cvs: &[Cv]) -> Option<Expanded> {
    let mut names = Vec::new();
    let mut axes = Vec::new();
    let mut insets = Vec::new();
    for item in split_commas(cvs) {
        let it = items(item);
        let name = valid(sh.longhands[0], &it[..1.min(it.len())])?;
        let mut axis = "block".to_string();
        let mut inset = "auto".to_string();
        let mut k = 1;
        if let Some(c) = it.get(k)
            && let Some(a) = valid(sh.longhands[1], &[c])
        {
            axis = a;
            k += 1;
        }
        if k < it.len() {
            if sh.name != "view-timeline" {
                return None;
            }
            inset = valid("view-timeline-inset", &it[k..])?;
        }
        names.push(name);
        axes.push(axis);
        insets.push(inset);
    }
    let mut out = vec![(sh.longhands[0], names.join(", ")), (sh.longhands[1], axes.join(", "))];
    if sh.name == "view-timeline" {
        out.push(("view-timeline-inset", insets.join(", ")));
    }
    Some(out)
}

fn expand_offset(it: &[&Cv]) -> Option<Expanded> {
    let parts = split_slash(it);
    if parts.len() > 2 {
        return None;
    }
    let main = &parts[0];
    let mut i = 0;
    let mut position = "normal".to_string();
    let mut path = "none".to_string();
    let mut distance = "0px".to_string();
    let mut rotate = "auto".to_string();
    // Optional leading position (up to 4 items) before a path.
    let path_at = main.iter().position(|c| c.function_name().is_some() || matches!(c, Cv::Token(Tok::Url(_))) || c.is_ident("none"));
    if let Some(p) = path_at
        && p > 0
    {
        position = valid("offset-position", &main[..p])?;
        i = p;
    } else if path_at.is_none() && !main.is_empty() {
        position = valid("offset-position", main)?;
        i = main.len();
    }
    if i < main.len() {
        path = valid("offset-path", &[main[i]])?;
        i += 1;
        while i < main.len() {
            if matches_single(DataType::LengthPercentage, main[i]) {
                distance = valid("offset-distance", &[main[i]])?;
                i += 1;
            } else {
                let end = (i + 1..=(i + 2).min(main.len())).rev().find(|&e| valid("offset-rotate", &main[i..e]).is_some())?;
                rotate = valid("offset-rotate", &main[i..end])?;
                i = end;
            }
        }
    }
    let anchor = match parts.get(1) {
        Some(p) => valid("offset-anchor", p)?,
        None => "auto".into(),
    };
    Some(vec![
        ("offset-position", position),
        ("offset-path", path),
        ("offset-distance", distance),
        ("offset-rotate", rotate),
        ("offset-anchor", anchor),
    ])
}

fn expand_list_style(it: &[&Cv]) -> Option<Expanded> {
    let nones = it.iter().filter(|c| c.is_ident("none")).count();
    let rest: Vec<&Cv> = it.iter().copied().filter(|c| !c.is_ident("none")).collect();
    let (mut position, mut image, mut ty) = (None, None, None);
    if !rest.is_empty() {
        let vals = any_order(&["list-style-position", "list-style-image", "list-style-type"], &rest)?;
        position = vals[0].clone();
        image = vals[1].clone();
        ty = vals[2].clone();
    }
    match nones {
        0 => {}
        1 => {
            if ty.is_none() {
                ty = Some("none".into());
            } else if image.is_none() {
                image = Some("none".into());
            } else {
                return None;
            }
        }
        2 => {
            if ty.is_some() || image.is_some() {
                return None;
            }
            ty = Some("none".into());
            image = Some("none".into());
        }
        _ => return None,
    }
    Some(vec![
        ("list-style-position", position.unwrap_or_else(|| "outside".into())),
        ("list-style-image", image.unwrap_or_else(|| "none".into())),
        ("list-style-type", ty.unwrap_or_else(|| "disc".into())),
    ])
}

// ---------------------------------------------------------------------------------------
// Serialization
// ---------------------------------------------------------------------------------------

/// Serializes `sh` from its longhands' values (`get` returns each longhand's stored
/// value). `None` when the longhands cannot be expressed by the shorthand (CSSOM then
/// returns the empty string / lists longhands in `cssText`).
pub fn serialize(sh: &Shorthand, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let vals: Vec<String> = sh.longhands.iter().map(|l| get(l)).collect::<Option<_>>()?;
    // Pending substitution: all longhands set by this same shorthand text.
    if let Some((owner, text)) = parse_pending(&vals[0]) {
        if owner == sh.name && vals.iter().all(|v| v == &vals[0]) {
            return Some(text.to_string());
        }
        return None;
    }
    if vals.iter().any(|v| parse_pending(v).is_some()) {
        return None;
    }
    // CSS-wide keywords: all the same, or none at all.
    let wide = |v: &str| matches!(v, "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "revert-rule");
    if wide(&vals[0]) {
        return if vals.iter().all(|v| v == &vals[0]) { Some(vals[0].clone()) } else { None };
    }
    if vals.iter().any(|v| wide(v)) {
        return None;
    }
    let v = |name: &str| -> &str { sh.longhands.iter().position(|l| *l == name).map_or("", |k| vals[k].as_str()) };
    match sh.kind {
        ShorthandKind::Box4 => Some(serialize_box(&vals)),
        ShorthandKind::Pair | ShorthandKind::Overscroll => {
            let baseline_start = sh.name == "place-content" && vals[0].contains("baseline") && vals[1] == "start";
            if vals[0] == vals[1] || baseline_start {
                Some(vals[0].clone())
            } else {
                Some(format!("{} {}", vals[0], vals[1]))
            }
        }
        ShorthandKind::AnyOrder | ShorthandKind::TextEmphasis | ShorthandKind::TextStroke => serialize_any_order(sh.longhands, &vals),
        ShorthandKind::Border => {
            let sides = if sh.name == "border" { 4 } else { 2 };
            for g in 0..3 {
                let first = &vals[g * sides];
                if vals[g * sides..(g + 1) * sides].iter().any(|x| x != first) {
                    return None;
                }
            }
            for (k, l) in sh.longhands.iter().enumerate().skip(3 * sides) {
                if vals[k] != initial(l) {
                    return None;
                }
            }
            let parts = [vals[0].clone(), vals[sides].clone(), vals[2 * sides].clone()];
            serialize_any_order(&[sh.longhands[0], sh.longhands[sides], sh.longhands[2 * sides]], &parts)
        }
        ShorthandKind::BorderRadius => {
            let mut h = Vec::new();
            let mut vv = Vec::new();
            for x in &vals {
                let mut it = x.split(' ');
                let a = it.next().unwrap_or("0px").to_string();
                let b = it.next().map_or(a.clone(), str::to_string);
                h.push(a);
                vv.push(b);
            }
            let hs = serialize_box(&h);
            let vs = serialize_box(&vv);
            Some(if hs == vs { hs } else { format!("{hs} / {vs}") })
        }
        ShorthandKind::Position => {
            let xs: Vec<&str> = vals[0].split(", ").collect();
            let ys: Vec<&str> = vals[1].split(", ").collect();
            if xs.len() != ys.len() {
                return None;
            }
            Some(xs.iter().zip(&ys).map(|(x, y)| format!("{x} {y}")).collect::<Vec<_>>().join(", "))
        }
        ShorthandKind::Background => serialize_layers(sh, &vals, &BACKGROUND_LAYER),
        ShorthandKind::Mask => serialize_layers(sh, &vals, &MASK_LAYER),
        ShorthandKind::Font => serialize_font(sh, &vals),
        ShorthandKind::FontVariant => {
            if vals.iter().all(|x| x == "normal") {
                return Some("normal".into());
            }
            if v("font-variant-ligatures") == "none" {
                return if vals.iter().filter(|x| *x != "normal").count() == 1 { Some("none".into()) } else { None };
            }
            Some(vals.iter().filter(|x| *x != "normal").cloned().collect::<Vec<_>>().join(" "))
        }
        ShorthandKind::FontSynthesis => {
            let words = ["weight", "style", "small-caps", "position"];
            let mut on = Vec::new();
            for (k, x) in vals.iter().enumerate() {
                match x.as_str() {
                    "auto" => on.push(words[k]),
                    "none" => {}
                    _ => return None,
                }
            }
            Some(if on.is_empty() { "none".into() } else { on.join(" ") })
        }
        ShorthandKind::Flex => Some(format!("{} {} {}", vals[0], vals[1], vals[2])),
        ShorthandKind::Transition => serialize_transition(&vals),
        ShorthandKind::Animation => serialize_animation(&vals),
        ShorthandKind::GridLine => {
            let (s, e) = (&vals[0], &vals[1]);
            let implied = if is_custom_ident_value(s) { s.clone() } else { "auto".into() };
            Some(if *e == implied { s.clone() } else { format!("{s} / {e}") })
        }
        ShorthandKind::GridArea => {
            let mut parts = vals.clone();
            let implied = |v: &String| if is_custom_ident_value(v) { v.clone() } else { "auto".into() };
            if parts[3] == implied(&parts[1]) {
                parts.pop();
                if parts[2] == implied(&parts[0]) {
                    parts.pop();
                    if parts[1] == implied(&parts[0]) {
                        parts.pop();
                    }
                }
            }
            Some(parts.join(" / "))
        }
        ShorthandKind::GridTemplate => {
            let rows = v("grid-template-rows");
            let cols = v("grid-template-columns");
            let areas = v("grid-template-areas");
            if sh.name == "grid" && (v("grid-auto-rows") != "auto" || v("grid-auto-columns") != "auto" || v("grid-auto-flow") != "row") {
                if rows == "none" && areas == "none" && v("grid-auto-columns") == "auto" && v("grid-auto-flow").starts_with("row") {
                    let dense = if v("grid-auto-flow").contains("dense") { " dense" } else { "" };
                    let auto_rows = if v("grid-auto-rows") == "auto" { String::new() } else { format!(" {}", v("grid-auto-rows")) };
                    return Some(format!("auto-flow{dense}{auto_rows} / {cols}"));
                }
                if cols == "none" && areas == "none" && v("grid-auto-rows") == "auto" && v("grid-auto-flow").starts_with("column") {
                    let dense = if v("grid-auto-flow").contains("dense") { " dense" } else { "" };
                    let auto_cols = if v("grid-auto-columns") == "auto" { String::new() } else { format!(" {}", v("grid-auto-columns")) };
                    return Some(format!("{rows} / auto-flow{dense}{auto_cols}"));
                }
                return None;
            }
            if areas == "none" {
                if rows == "none" && cols == "none" {
                    return Some("none".into());
                }
                return Some(format!("{rows} / {cols}"));
            }
            // Interleave area strings with row sizes.
            let strings = split_strings(areas);
            let sizes: Vec<&str> = rows.split(' ').collect();
            if strings.len() != sizes.len() {
                return None;
            }
            let body: Vec<String> = strings.iter().zip(&sizes).map(|(s, z)| if *z == "auto" { s.clone() } else { format!("{s} {z}") }).collect();
            Some(if cols == "none" { body.join(" ") } else { format!("{} / {cols}", body.join(" ")) })
        }
        ShorthandKind::WhiteSpace => Some(
            match (vals[0].as_str(), vals[1].as_str()) {
                ("collapse", "wrap") => "normal",
                ("preserve", "nowrap") => "pre",
                ("collapse", "nowrap") => "nowrap",
                ("preserve", "wrap") => "pre-wrap",
                ("preserve-breaks", "wrap") => "pre-line",
                ("break-spaces", "wrap") => "break-spaces",
                _ => return Some(format!("{} {}", vals[0], vals[1])),
            }
            .to_string(),
        ),
        ShorthandKind::TextWrap => Some(if vals[1] == "auto" {
            vals[0].clone()
        } else if vals[0] == "wrap" {
            vals[1].clone()
        } else {
            format!("{} {}", vals[0], vals[1])
        }),
        ShorthandKind::Container => Some(if vals[1] == "normal" { vals[0].clone() } else { format!("{} / {}", vals[0], vals[1]) }),
        ShorthandKind::ContainIntrinsicSize => Some(if vals[0] == vals[1] { vals[0].clone() } else { format!("{} {}", vals[0], vals[1]) }),
        ShorthandKind::BorderImage => {
            let mut out = Vec::new();
            if vals[0] != "none" {
                out.push(vals[0].clone());
            }
            if vals[1] != "100%" || vals[2] != "1" || vals[3] != "0" {
                let mut s = vals[1].clone();
                if vals[2] != "1" || vals[3] != "0" {
                    s.push_str(" / ");
                    if vals[2] != "1" {
                        s.push_str(&vals[2]);
                    }
                    if vals[3] != "0" {
                        if vals[2] != "1" {
                            s.push(' ');
                        }
                        s.push_str("/ ");
                        s.push_str(&vals[3]);
                    }
                }
                out.push(s.replace("  ", " "));
            }
            if vals[4] != "stretch" {
                out.push(vals[4].clone());
            }
            Some(if out.is_empty() { "none".into() } else { out.join(" ") })
        }
        ShorthandKind::Columns => Some(match (vals[0].as_str(), vals[1].as_str()) {
            ("auto", "auto") => "auto".into(),
            ("auto", c) => c.to_string(),
            (w, "auto") => w.to_string(),
            (w, c) => format!("{w} {c}"),
        }),
        ShorthandKind::Timeline => {
            let names: Vec<&str> = vals[0].split(", ").collect();
            let axes: Vec<&str> = vals[1].split(", ").collect();
            if names.len() != axes.len() {
                return None;
            }
            Some(names.iter().zip(&axes).map(|(n, a)| if *a == "block" { n.to_string() } else { format!("{n} {a}") }).collect::<Vec<_>>().join(", "))
        }
        ShorthandKind::Offset => {
            let mut out = Vec::new();
            if vals[0] != "normal" {
                out.push(vals[0].clone());
            }
            if vals[1] != "none" || out.is_empty() {
                out.push(vals[1].clone());
            }
            if vals[2] != "0px" {
                out.push(vals[2].clone());
            }
            if vals[3] != "auto" {
                out.push(vals[3].clone());
            }
            let mut s = out.join(" ");
            if vals[4] != "auto" {
                s = format!("{s} / {}", vals[4]);
            }
            Some(s)
        }
        ShorthandKind::PageBreak => match vals[0].as_str() {
            "page" => Some("always".into()),
            k @ ("auto" | "avoid" | "left" | "right") => Some(k.into()),
            _ => None,
        },
        ShorthandKind::PositionTry => Some(if vals[0] == "normal" { vals[1].clone() } else { format!("{} {}", vals[0], vals[1]) }),
        ShorthandKind::AnimationRange => {
            let s: Vec<&str> = vals[0].split(", ").collect();
            let e: Vec<&str> = vals[1].split(", ").collect();
            if s.len() != e.len() {
                return None;
            }
            Some(s.iter().zip(&e).map(|(a, b)| if *b == "normal" { a.to_string() } else { format!("{a} {b}") }).collect::<Vec<_>>().join(", "))
        }
        ShorthandKind::ListStyle => {
            let mut out = Vec::new();
            if vals[0] != "outside" {
                out.push(vals[0].clone());
            }
            if vals[1] != "none" {
                out.push(vals[1].clone());
            }
            if vals[2] != "disc" {
                out.push(vals[2].clone());
            }
            if vals[1] == "none" && vals[2] == "none" {
                out.retain(|x| x != "none");
                out.push("none".into());
            }
            Some(if out.is_empty() { "outside".into() } else { out.join(" ") })
        }
    }
}

fn split_strings(areas: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in areas.chars() {
        if in_str {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
                out.push(std::mem::take(&mut cur));
            }
        } else if c == '"' {
            in_str = true;
            cur.push(c);
        }
    }
    out
}

fn serialize_box(v: &[String]) -> String {
    let (t, r, b, l) = (&v[0], &v[1], &v[2], &v[3]);
    if l == r {
        if b == t {
            if r == t { t.clone() } else { format!("{t} {r}") }
        } else {
            format!("{t} {r} {b}")
        }
    } else {
        format!("{t} {r} {b} {l}")
    }
}

fn serialize_any_order(longhands: &[&'static str], vals: &[String]) -> Option<String> {
    let parts: Vec<&String> = longhands.iter().zip(vals).filter(|(l, v)| **v != initial(l)).map(|(_, v)| v).collect();
    if parts.is_empty() {
        // Everything initial: the style component reads best (`none`), else the first.
        let k = longhands.iter().position(|l| l.ends_with("-style") || *l == "text-decoration-line").unwrap_or(0);
        return Some(vals[k].clone());
    }
    Some(parts.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" "))
}

fn serialize_layers(sh: &Shorthand, vals: &[String], spec: &LayerSpec) -> Option<String> {
    let get = |name: &str| -> Vec<String> {
        sh.longhands.iter().position(|l| *l == name).map_or_else(Vec::new, |k| vals[k].split(", ").map(str::to_string).collect())
    };
    let images = get(spec.image);
    let n = images.len();
    let list = |name: &str| -> Option<Vec<String>> {
        let v = get(name);
        if v.len() == n { Some(v) } else { None }
    };
    let (xs, ys) = match spec.position {
        Some((x, y)) => (list(x)?, list(y)?),
        None => (vec![String::new(); n], vec![String::new(); n]),
    };
    let mpos = match spec.mask_position {
        Some(m) => list(m)?,
        None => vec![String::new(); n],
    };
    let sizes = list(spec.size)?;
    let repeats = list(spec.repeat)?;
    let atts = match spec.attachment {
        Some(a) => list(a)?,
        None => vec![String::new(); n],
    };
    let origins = list(spec.origin)?;
    let clips = list(spec.clip)?;
    let extras: Vec<Vec<String>> = spec.extra.iter().map(|e| list(e)).collect::<Option<_>>()?;
    let mut layers = Vec::new();
    for k in 0..n {
        let mut parts: Vec<String> = Vec::new();
        if images[k] != "none" {
            parts.push(images[k].clone());
        }
        let pos_initial = if spec.position.is_some() { xs[k] == "0%" && ys[k] == "0%" } else { mpos[k] == "0% 0%" };
        let pos_text = if spec.position.is_some() { format!("{} {}", xs[k], ys[k]) } else { mpos[k].clone() };
        if sizes[k] != "auto" {
            parts.push(format!("{pos_text} / {}", sizes[k]));
        } else if !pos_initial {
            parts.push(pos_text);
        }
        if repeats[k] != "repeat" {
            parts.push(repeats[k].clone());
        }
        if spec.attachment.is_some() && atts[k] != "scroll" {
            parts.push(atts[k].clone());
        }
        let oi = initial(spec.origin);
        let ci = initial(spec.clip);
        if origins[k] != oi || clips[k] != ci {
            if origins[k] == clips[k] {
                parts.push(origins[k].clone());
            } else {
                parts.push(origins[k].clone());
                parts.push(clips[k].clone());
            }
        }
        for (e, list) in spec.extra.iter().zip(&extras) {
            if list[k] != initial(e) {
                parts.push(list[k].clone());
            }
        }
        if k + 1 == n
            && let Some(c) = spec.color
        {
            let color = sh.longhands.iter().position(|l| *l == c).map(|i| vals[i].clone()).unwrap_or_default();
            if color != "transparent" {
                parts.push(color);
            }
        }
        layers.push(if parts.is_empty() { "none".to_string() } else { parts.join(" ") });
    }
    Some(layers.join(", "))
}

fn serialize_font(sh: &Shorthand, vals: &[String]) -> Option<String> {
    let v = |name: &str| -> &str { sh.longhands.iter().position(|l| *l == name).map_or("", |k| vals[k].as_str()) };
    if SYSTEM_FONTS.contains(&v("font-family")) {
        return Some(v("font-family").to_string());
    }
    // Reset-only sub-properties must be initial.
    for l in ["font-size-adjust", "font-kerning", "font-feature-settings", "font-optical-sizing", "font-variant-alternates", "font-variant-east-asian", "font-variant-emoji", "font-variant-ligatures", "font-variant-numeric", "font-variant-position", "font-variation-settings", "font-language-override"] {
        if v(l) != initial(l) {
            return None;
        }
    }
    let caps = v("font-variant-caps");
    if caps != "normal" && caps != "small-caps" {
        return None;
    }
    let stretch = v("font-stretch");
    if stretch.ends_with('%') {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for x in [v("font-style"), caps, v("font-weight"), stretch] {
        if x != "normal" {
            parts.push(x.to_string());
        }
    }
    let lh = v("line-height");
    if lh == "normal" {
        parts.push(v("font-size").to_string());
    } else {
        parts.push(format!("{} / {lh}", v("font-size")));
    }
    parts.push(v("font-family").to_string());
    Some(parts.join(" "))
}

fn serialize_transition(vals: &[String]) -> Option<String> {
    let cols: Vec<Vec<&str>> = vals.iter().map(|v| v.split(", ").collect()).collect();
    let n = cols[0].len();
    if cols.iter().any(|c| c.len() != n) {
        return None;
    }
    let mut items = Vec::new();
    for k in 0..n {
        let mut p = Vec::new();
        if cols[0][k] != "all" {
            p.push(cols[0][k]);
        }
        if cols[1][k] != "0s" || cols[3][k] != "0s" {
            p.push(cols[1][k]);
        }
        if cols[2][k] != "ease" {
            p.push(cols[2][k]);
        }
        if cols[3][k] != "0s" {
            p.push(cols[3][k]);
        }
        if cols[4][k] != "normal" {
            p.push(cols[4][k]);
        }
        items.push(if p.is_empty() { "all".to_string() } else { p.join(" ") });
    }
    Some(items.join(", "))
}

fn serialize_animation(vals: &[String]) -> Option<String> {
    let cols: Vec<Vec<&str>> = vals.iter().map(|v| v.split(", ").collect()).collect();
    let n = cols[0].len();
    if cols.iter().take(8).any(|c| c.len() != n) {
        return None;
    }
    // Reset-only parts must be initial.
    for (k, init) in [(8, "auto"), (9, "normal"), (10, "normal"), (11, "replace")] {
        if cols[k].iter().any(|x| *x != init) {
            return None;
        }
    }
    let defaults = ["none", "auto", "ease", "0s", "1", "normal", "none", "running"];
    let mut items = Vec::new();
    for k in 0..n {
        let mut p: Vec<&str> = Vec::new();
        // duration, easing, delay, count, direction, fill, state, name (name last so a
        // keyword-looking name cannot be misread).
        if cols[1][k] != defaults[1] || cols[3][k] != defaults[3] {
            p.push(cols[1][k]);
        }
        if cols[2][k] != defaults[2] {
            p.push(cols[2][k]);
        }
        if cols[3][k] != defaults[3] {
            p.push(cols[3][k]);
        }
        for j in 4..8 {
            if cols[j][k] != defaults[j] {
                p.push(cols[j][k]);
            }
        }
        if cols[0][k] != "none" || p.is_empty() {
            p.push(cols[0][k]);
        }
        items.push(p.join(" "));
    }
    Some(items.join(", "))
}

#[cfg(test)]
mod tests {
    use super::super::properties::shorthand;
    use super::super::syntax::parse_components;
    use super::*;
    use std::collections::HashMap;

    fn ex(name: &str, value: &str) -> Option<HashMap<&'static str, String>> {
        expand(shorthand(name).expect("shorthand"), &parse_components(value)).map(|v| v.into_iter().collect())
    }

    fn round(name: &str, value: &str) -> Option<String> {
        let m = ex(name, value)?;
        serialize(shorthand(name).expect("shorthand"), &|l| m.get(l).cloned())
    }

    #[test]
    fn box_and_pair() {
        let m = ex("margin", "1px 2px").expect("valid");
        assert_eq!(m["margin-left"], "2px");
        assert_eq!(m["margin-bottom"], "1px");
        assert_eq!(round("margin", "1px 2px 1px 2px").as_deref(), Some("1px 2px"));
        assert_eq!(round("padding", "0 0 0 0").as_deref(), Some("0px"));
        assert!(ex("padding", "-1px").is_none());
        assert_eq!(round("gap", "1px 1px").as_deref(), Some("1px"));
        assert_eq!(round("overflow", "hidden scroll").as_deref(), Some("hidden scroll"));
        assert_eq!(ex("place-items", "first baseline center").expect("valid")["align-items"], "first baseline");
    }

    #[test]
    fn border_family() {
        let m = ex("border", "solid 1px red").expect("valid");
        assert_eq!(m["border-left-color"], "red");
        assert_eq!(m["border-top-width"], "1px");
        assert_eq!(m["border-image-source"], "none");
        assert_eq!(round("border", "red solid 1px").as_deref(), Some("1px solid red"));
        assert_eq!(round("border-top", "thin").as_deref(), Some("thin"));
        assert!(ex("border", "1px 2px").is_none());
        assert_eq!(round("border-radius", "1px 2px / 3px").as_deref(), Some("1px 2px / 3px"));
        assert_eq!(round("border-radius", "5px").as_deref(), Some("5px"));
    }

    #[test]
    fn background_layers() {
        let m = ex("background", "url(a.png) no-repeat center / cover, red").expect("valid");
        assert_eq!(m["background-image"], "url(\"a.png\"), none");
        assert_eq!(m["background-size"], "cover, auto");
        assert_eq!(m["background-position-x"], "center, 0%");
        assert_eq!(m["background-color"], "red");
        assert_eq!(round("background", "red").as_deref(), Some("red"));
        assert!(ex("background", "red, url(a)").is_none());
        assert_eq!(round("background-position", "5% .5%").as_deref(), Some("5% 0.5%"));
        assert_eq!(round("background-position", "top").as_deref(), Some("center top"));
    }

    #[test]
    fn font_and_flex() {
        let m = ex("font", "italic bold 12px/30px Georgia, serif").expect("valid");
        assert_eq!(m["font-style"], "italic");
        assert_eq!(m["font-weight"], "bold");
        assert_eq!(m["line-height"], "30px");
        assert_eq!(m["font-family"], "Georgia, serif");
        assert_eq!(round("font", "12px 'Lucida Grande'").as_deref(), Some("12px Lucida Grande"));
        assert!(ex("font", "bold").is_none());
        assert_eq!(round("flex", "1").as_deref(), Some("1 1 0%"));
        assert_eq!(round("flex", "none").as_deref(), Some("0 0 auto"));
        assert_eq!(round("flex", "2 3 10px").as_deref(), Some("2 3 10px"));
        assert_eq!(round("flex", "auto").as_deref(), Some("1 1 auto"));
    }

    #[test]
    fn lists_of_items() {
        assert_eq!(round("transition", "opacity 1s").as_deref(), Some("opacity 1s"));
        assert_eq!(round("transition", "all 0s ease 0s").as_deref(), Some("all"));
        let m = ex("animation", "spin 2s infinite linear").expect("valid");
        assert_eq!(m["animation-name"], "spin");
        assert_eq!(m["animation-iteration-count"], "infinite");
        assert_eq!(m["animation-timing-function"], "linear");
        assert_eq!(round("animation", "spin 2s infinite linear").as_deref(), Some("2s linear infinite spin"));
    }

    #[test]
    fn grid_and_misc() {
        assert_eq!(round("grid-area", "a").as_deref(), Some("a"));
        assert_eq!(round("grid-area", "1 / 2").as_deref(), Some("1 / 2"));
        assert_eq!(round("grid-row", "1 / span 2").as_deref(), Some("1 / span 2"));
        assert_eq!(round("grid-template", "1fr / auto 2fr").as_deref(), Some("1fr / auto 2fr"));
        assert_eq!(round("white-space", "pre-wrap").as_deref(), Some("pre-wrap"));
        assert_eq!(round("list-style", "none").as_deref(), Some("none"));
        assert_eq!(round("columns", "3 10em").as_deref(), Some("10em 3"));
        assert_eq!(round("page-break-before", "always").as_deref(), Some("always"));
        assert_eq!(round("margin", "inherit").as_deref(), Some("inherit"));
        assert_eq!(round("margin", "var(--a) 1px").as_deref(), Some("var(--a) 1px"));
        assert_eq!(round("text-decoration", "underline red").as_deref(), Some("underline red"));
        assert_eq!(round("border-image", "url(a.png) 30 / 2 round").as_deref(), Some("url(\"a.png\") 30 / 2 round"));
    }
}
