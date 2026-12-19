//! SVG `<filter>` elements referenced from CSS `filter: url(#id)` (Filter Effects 1
//! §6–§9): reading the element's region and primitives out of the DOM, and running
//! them on a compositing layer's pixels with the primitives in [`crate::filters`].
//!
//! Buffers hold straight (non-premultiplied) RGBA8, like the layer they come from.
//! Each primitive works in linearRGB unless `color-interpolation-filters: sRGB` says
//! otherwise; the result goes back to sRGB before it is stored.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;

use nirvana_core::color::Rgba;
use nirvana_dom::{DomTree, NodeId, NodeType};
use nirvana_style::effects::{SvgFilter, SvgInput, SvgLen, SvgPrimitive, SvgPrimitiveKind, SvgTransfer};

use crate::filters::{
    BlendMode, ColorMatrix5x4, CompositeOp, FeComponentTransfer, FeMorphology, MorphologyOp, RgbaBuffer,
    TransferFunc, apply_gaussian_blur, fe_blend, fe_composite,
};
use crate::layer::PxRect;

/// Most primitives one filter may hold; a longer chain is cut there.
const MAX_PRIMITIVES: usize = 64;
/// Largest filter region side, in device pixels.
const MAX_REGION_SIDE: f32 = 4096.0;

// ------------------------------------------------------------------ reading the DOM

/// An attribute by its SVG name, or as the HTML parser may have lower-cased it.
fn attr<'d>(dom: &'d DomTree, n: NodeId, name: &str) -> Option<&'d str> {
    dom.get_attribute(n, name)
        .or_else(|| dom.get_attribute(n, &name.to_ascii_lowercase()))
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// A presentation attribute or the same property in the element's `style` attribute.
fn prop(dom: &DomTree, n: NodeId, name: &str) -> Option<String> {
    if let Some(style) = dom.get_attribute(n, "style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':')
                && k.trim().eq_ignore_ascii_case(name)
            {
                return Some(v.trim().to_string());
            }
        }
    }
    attr(dom, n, name).map(str::to_string)
}

fn number(s: &str) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// A list of numbers separated by spaces and/or commas.
fn numbers(s: &str) -> Vec<f32> {
    s.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).filter_map(number).collect()
}

fn svg_len(s: &str) -> Option<SvgLen> {
    let s = s.trim();
    if let Some(p) = s.strip_suffix('%') {
        return number(p).map(SvgLen::Pct);
    }
    let s = s.strip_suffix("px").unwrap_or(s);
    number(s).map(SvgLen::Num)
}

/// A CSS colour (names, hex, `rgb()`, Color 4 functions), parsed as the `color`
/// property would be.
fn color(s: &str) -> Option<Rgba> {
    let decls = nirvana_css::parser::parse_inline_declarations(&format!("color:{}", s.trim()));
    match decls.first().map(|d| &d.value) {
        Some(nirvana_css::ast::PropertyValue::Color(c)) => Some(*c),
        _ => None,
    }
}

/// `flood-color` / `lighting-color` with an opacity property folded into alpha.
fn color_with_opacity(dom: &DomTree, n: NodeId, color_prop: &str, opacity_prop: &str) -> Rgba {
    let mut c = prop(dom, n, color_prop).and_then(|v| color(&v)).unwrap_or(Rgba { r: 0, g: 0, b: 0, a: 255 });
    if let Some(o) = prop(dom, n, opacity_prop) {
        let o = o.strip_suffix('%').and_then(number).map(|p| p / 100.0).or_else(|| number(&o)).unwrap_or(1.0);
        c.a = (c.a as f32 * o.clamp(0.0, 1.0)).round() as u8;
    }
    c
}

fn input(s: Option<&str>) -> SvgInput {
    match s {
        None => SvgInput::Previous,
        Some("SourceGraphic") => SvgInput::SourceGraphic,
        Some("SourceAlpha") => SvgInput::SourceAlpha,
        Some("BackgroundImage" | "BackgroundAlpha" | "FillPaint" | "StrokePaint") => SvgInput::Empty,
        Some(name) => SvgInput::Named(name.to_string()),
    }
}

/// The element's local name, lower-cased (`fecolormatrix`): HTML parsing may or may not
/// restore SVG's camel case.
fn local_name(dom: &DomTree, n: NodeId) -> Option<String> {
    let tag = dom.tag_name(n)?;
    Some(tag.rsplit(':').next().unwrap_or(tag).to_ascii_lowercase())
}

fn element_children(dom: &DomTree, n: NodeId) -> Vec<NodeId> {
    dom.children(n).into_iter().filter(|&c| dom.node_type(c) == Some(NodeType::Element)).collect()
}

fn transfer(dom: &DomTree, n: NodeId) -> SvgTransfer {
    let num = |name: &str, d: f32| attr(dom, n, name).and_then(number).unwrap_or(d);
    match attr(dom, n, "type") {
        Some("table") => {
            let v = attr(dom, n, "tableValues").map(numbers).unwrap_or_default();
            if v.is_empty() { SvgTransfer::Identity } else { SvgTransfer::Table(v) }
        }
        Some("discrete") => {
            let v = attr(dom, n, "tableValues").map(numbers).unwrap_or_default();
            if v.is_empty() { SvgTransfer::Identity } else { SvgTransfer::Discrete(v) }
        }
        Some("linear") => SvgTransfer::Linear { slope: num("slope", 1.0), intercept: num("intercept", 0.0) },
        Some("gamma") => SvgTransfer::Gamma {
            amplitude: num("amplitude", 1.0),
            exponent: num("exponent", 1.0),
            offset: num("offset", 0.0),
        },
        _ => SvgTransfer::Identity,
    }
}

/// The 5x4 matrix an `feColorMatrix` stands for (Filter Effects 1 §9.6).
fn color_matrix(dom: &DomTree, n: NodeId) -> [f32; 20] {
    const IDENTITY: [f32; 20] = [
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
    ];
    let values = attr(dom, n, "values").map(numbers);
    match attr(dom, n, "type").unwrap_or("matrix") {
        "saturate" => {
            let s = values.and_then(|v| v.first().copied()).unwrap_or(1.0);
            ColorMatrix5x4::saturate(s).m
        }
        "hueRotate" => {
            let a = values.and_then(|v| v.first().copied()).unwrap_or(0.0);
            ColorMatrix5x4::hue_rotate(a).m
        }
        "luminanceToAlpha" => [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.2125, 0.7154, 0.0721, 0.0, 0.0,
        ],
        _ => match values {
            Some(v) if v.len() == 20 => {
                let mut m = [0.0; 20];
                m.copy_from_slice(&v);
                m
            }
            _ => IDENTITY,
        },
    }
}

/// `stdDeviation` / `radius`: one number for both axes or two (x then y).
fn pair(dom: &DomTree, n: NodeId, name: &str, default: f32) -> (f32, f32) {
    match attr(dom, n, name).map(numbers).as_deref() {
        Some([a]) => (*a, *a),
        Some([a, b, ..]) => (*a, *b),
        _ => (default, default),
    }
}

/// Reads one primitive element; `None` for an element that is not a primitive.
fn primitive(dom: &DomTree, n: NodeId, inherited_linear: bool) -> Option<SvgPrimitive> {
    let name = local_name(dom, n)?;
    let num = |a: &str, d: f32| attr(dom, n, a).and_then(number).unwrap_or(d);
    let mut inputs = vec![input(attr(dom, n, "in"))];
    let kind = match name.as_str() {
        "feflood" => {
            inputs.clear();
            SvgPrimitiveKind::Flood(color_with_opacity(dom, n, "flood-color", "flood-opacity"))
        }
        "feoffset" => SvgPrimitiveKind::Offset { dx: num("dx", 0.0), dy: num("dy", 0.0) },
        "fegaussianblur" => {
            let (sx, sy) = pair(dom, n, "stdDeviation", 0.0);
            SvgPrimitiveKind::GaussianBlur { sx, sy }
        }
        "fecolormatrix" => SvgPrimitiveKind::ColorMatrix(color_matrix(dom, n)),
        "fecomponenttransfer" => {
            let mut funcs = [SvgTransfer::Identity, SvgTransfer::Identity, SvgTransfer::Identity, SvgTransfer::Identity];
            for c in element_children(dom, n) {
                let slot = match local_name(dom, c).as_deref() {
                    Some("fefuncr") => 0,
                    Some("fefuncg") => 1,
                    Some("fefuncb") => 2,
                    Some("fefunca") => 3,
                    _ => continue,
                };
                funcs[slot] = transfer(dom, c);
            }
            SvgPrimitiveKind::ComponentTransfer(Box::new(funcs))
        }
        "fecomposite" => {
            inputs.push(input(attr(dom, n, "in2")));
            SvgPrimitiveKind::Composite {
                op: attr(dom, n, "operator").unwrap_or("over").to_string(),
                k: [num("k1", 0.0), num("k2", 0.0), num("k3", 0.0), num("k4", 0.0)],
            }
        }
        "feblend" => {
            inputs.push(input(attr(dom, n, "in2")));
            SvgPrimitiveKind::Blend(attr(dom, n, "mode").unwrap_or("normal").to_string())
        }
        "femerge" => {
            inputs = element_children(dom, n)
                .into_iter()
                .filter(|&c| local_name(dom, c).as_deref() == Some("femergenode"))
                .map(|c| input(attr(dom, c, "in")))
                .collect();
            SvgPrimitiveKind::Merge
        }
        "femorphology" => {
            let (rx, ry) = pair(dom, n, "radius", 0.0);
            SvgPrimitiveKind::Morphology { dilate: attr(dom, n, "operator") == Some("dilate"), rx, ry }
        }
        "fedropshadow" => {
            let (sx, sy) = pair(dom, n, "stdDeviation", 2.0);
            SvgPrimitiveKind::DropShadow {
                dx: num("dx", 2.0),
                dy: num("dy", 2.0),
                sx,
                sy,
                color: color_with_opacity(dom, n, "flood-color", "flood-opacity"),
            }
        }
        "fetile" | "feimage" | "feturbulence" | "fediffuselighting" | "fespecularlighting" | "feconvolvematrix"
        | "fedisplacementmap" => SvgPrimitiveKind::Passthrough,
        _ => return None,
    };
    let linear_rgb = match prop(dom, n, "color-interpolation-filters").as_deref() {
        Some(v) if v.eq_ignore_ascii_case("sRGB") => false,
        Some(v) if v.eq_ignore_ascii_case("linearRGB") => true,
        _ => inherited_linear,
    };
    let sub = |a: &str| attr(dom, n, a).and_then(svg_len);
    Some(SvgPrimitive {
        kind,
        inputs,
        result: attr(dom, n, "result").map(str::to_string),
        subregion: [sub("x"), sub("y"), sub("width"), sub("height")],
        linear_rgb,
    })
}

/// Reads the `<filter>` element with `id` (Filter Effects 1 §6). `None` when there is no
/// such element or it is not a `<filter>`: the whole `filter` list is then ignored.
/// The element with `id` in the tree scope of `from` (its document, or the shadow tree
/// it sits in: CSS Scoping 1 §3.5), and its lowercased tag name.
pub fn element_by_id(dom: &DomTree, from: NodeId, id: &str) -> Option<(NodeId, String)> {
    let mut scope = from;
    while let Some(p) = dom.parent(scope) {
        scope = p;
    }
    let node = dom
        .nodes()
        .find(|&n| dom.get_attribute(n, "id") == Some(id) && dom.is_inclusive_ancestor(scope, n))?;
    Some((node, local_name(dom, node)?))
}

pub fn from_dom(dom: &DomTree, id: &str, bounds: (f32, f32)) -> Option<SvgFilter> {
    // Only an element still in the document counts: a removed `<filter>` stops applying.
    let root = dom.root_id();
    let node = dom
        .nodes()
        .find(|&n| dom.get_attribute(n, "id") == Some(id) && dom.is_inclusive_ancestor(root, n))?;
    if local_name(dom, node).as_deref() != Some("filter") {
        return None;
    }
    let bbox_units = attr(dom, node, "filterUnits") != Some("userSpaceOnUse");
    let primitive_bbox_units = attr(dom, node, "primitiveUnits") == Some("objectBoundingBox");
    // -10% / 120% in either unit system (Filter Effects 1 §6.1).
    let default = [SvgLen::Pct(-10.0), SvgLen::Pct(-10.0), SvgLen::Pct(120.0), SvgLen::Pct(120.0)];
    let region = [
        attr(dom, node, "x").and_then(svg_len).unwrap_or(default[0]),
        attr(dom, node, "y").and_then(svg_len).unwrap_or(default[1]),
        attr(dom, node, "width").and_then(svg_len).unwrap_or(default[2]),
        attr(dom, node, "height").and_then(svg_len).unwrap_or(default[3]),
    ];
    let linear = !matches!(prop(dom, node, "color-interpolation-filters").as_deref(), Some(v) if v.eq_ignore_ascii_case("sRGB"));
    let primitives: Vec<SvgPrimitive> = element_children(dom, node)
        .into_iter()
        .filter_map(|c| primitive(dom, c, linear))
        .take(MAX_PRIMITIVES)
        .collect();
    let mut filter = SvgFilter { bbox_units, primitive_bbox_units, region, primitives, outset: 0.0 };
    // The region's reach past the border box on each side, in CSS px.
    let (bw, bh) = bounds;
    let r = region_rect(&filter, (0.0, 0.0, bw, bh), 1.0);
    filter.outset = [-r.0, -r.1, r.0 + r.2 - bw, r.1 + r.3 - bh].into_iter().fold(0.0f32, f32::max).min(MAX_REGION_SIDE);
    Some(filter)
}

// ------------------------------------------------------------------ running it

/// The filter region in device px: `bbox` is the element's border box there.
fn region_rect(f: &SvgFilter, bbox: (f32, f32, f32, f32), scale: f32) -> (f32, f32, f32, f32) {
    let (bx, by, bw, bh) = bbox;
    let resolve = |l: SvgLen, origin: f32, size: f32| match (l, f.bbox_units) {
        (SvgLen::Pct(p), _) => origin + p / 100.0 * size,
        (SvgLen::Num(v), true) => origin + v * size,
        (SvgLen::Num(v), false) => origin + v * scale,
    };
    let extent = |l: SvgLen, size: f32| match (l, f.bbox_units) {
        (SvgLen::Pct(p), _) => p / 100.0 * size,
        (SvgLen::Num(v), true) => v * size,
        (SvgLen::Num(v), false) => v * scale,
    };
    (
        resolve(f.region[0], bx, bw),
        resolve(f.region[1], by, bh),
        extent(f.region[2], bw).clamp(0.0, MAX_REGION_SIDE),
        extent(f.region[3], bh).clamp(0.0, MAX_REGION_SIDE),
    )
}

fn srgb_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let v = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (v * 255.0 + 0.5) as u8
}

/// Converts the colour channels of a buffer between sRGB and linearRGB.
fn convert(buf: &mut RgbaBuffer, to_linear: bool) {
    static TO_LIN: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    static TO_SRGB: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();
    let lut = if to_linear {
        TO_LIN.get_or_init(|| std::array::from_fn(|i| (srgb_to_linear(i as u8) * 255.0 + 0.5) as u8))
    } else {
        TO_SRGB.get_or_init(|| std::array::from_fn(|i| linear_to_srgb(i as f32 / 255.0)))
    };
    for p in buf.pixels.as_chunks_mut::<4>().0 {
        p[0] = lut[p[0] as usize];
        p[1] = lut[p[1] as usize];
        p[2] = lut[p[2] as usize];
    }
}

fn transfer_func(t: &SvgTransfer) -> TransferFunc {
    match t {
        SvgTransfer::Identity => TransferFunc::Identity,
        SvgTransfer::Table(v) => TransferFunc::Table(v.clone()),
        SvgTransfer::Discrete(v) => TransferFunc::Discrete(v.clone()),
        SvgTransfer::Linear { slope, intercept } => TransferFunc::Linear { slope: *slope, intercept: *intercept },
        SvgTransfer::Gamma { amplitude, exponent, offset } => {
            TransferFunc::Gamma { amplitude: *amplitude, exponent: *exponent, offset: *offset }
        }
    }
}

fn blend_mode(name: &str) -> BlendMode {
    match name {
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "color-dodge" => BlendMode::ColorDodge,
        "color-burn" => BlendMode::ColorBurn,
        "hard-light" => BlendMode::HardLight,
        "soft-light" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        _ => BlendMode::Normal,
    }
}

/// Moves a buffer's content by whole device pixels, dropping what leaves it.
fn shift(src: &RgbaBuffer, dx: i32, dy: i32) -> RgbaBuffer {
    let (w, h) = (src.width as i32, src.height as i32);
    let mut out = RgbaBuffer::new(src.width, src.height);
    for y in 0..h {
        let sy = y - dy;
        if sy < 0 || sy >= h {
            continue;
        }
        for x in 0..w {
            let sx = x - dx;
            if sx < 0 || sx >= w {
                continue;
            }
            let si = ((sy * w + sx) * 4) as usize;
            let di = ((y * w + x) * 4) as usize;
            out.pixels[di..di + 4].copy_from_slice(&src.pixels[si..si + 4]);
        }
    }
    out
}

/// The running state of one filter: named results, the last result, and sizes.
struct Run<'a> {
    filter: &'a SvgFilter,
    source: RgbaBuffer,
    results: HashMap<&'a str, RgbaBuffer>,
    last: Option<RgbaBuffer>,
    /// The element's border box, relative to the region, in device px.
    bbox: (f32, f32, f32, f32),
    scale: f32,
}

impl Run<'_> {
    fn input(&self, i: &SvgInput) -> RgbaBuffer {
        match i {
            SvgInput::Previous => self.last.clone().unwrap_or_else(|| self.source.clone()),
            SvgInput::SourceGraphic => self.source.clone(),
            SvgInput::SourceAlpha => {
                let mut b = self.source.clone();
                for p in b.pixels.as_chunks_mut::<4>().0 {
                    p[0] = 0;
                    p[1] = 0;
                    p[2] = 0;
                }
                b
            }
            SvgInput::Named(n) => match self.results.get(n.as_str()) {
                Some(b) => b.clone(),
                // An unknown name reads as the previous result (Filter Effects 1 §8.2).
                None => self.last.clone().unwrap_or_else(|| self.source.clone()),
            },
            SvgInput::Empty => RgbaBuffer::new(self.source.width, self.source.height),
        }
    }

    /// A primitive length along x (`horizontal`) or y, in device px.
    fn length(&self, v: f32, horizontal: bool) -> f32 {
        if self.filter.primitive_bbox_units {
            v * if horizontal { self.bbox.2 } else { self.bbox.3 }
        } else {
            v * self.scale
        }
    }

    /// Zeroes what lies outside the primitive's subregion.
    fn clip_subregion(&self, p: &SvgPrimitive, buf: &mut RgbaBuffer) {
        if p.subregion.iter().all(Option::is_none) {
            return;
        }
        let (w, h) = (buf.width as f32, buf.height as f32);
        let pos = |l: Option<SvgLen>, horizontal: bool, default: f32| match l {
            None => default,
            Some(SvgLen::Pct(pc)) => {
                let (o, s) = if self.filter.primitive_bbox_units {
                    if horizontal { (self.bbox.0, self.bbox.2) } else { (self.bbox.1, self.bbox.3) }
                } else if horizontal {
                    (0.0, w)
                } else {
                    (0.0, h)
                };
                o + pc / 100.0 * s
            }
            Some(SvgLen::Num(v)) => {
                if self.filter.primitive_bbox_units {
                    if horizontal { self.bbox.0 + v * self.bbox.2 } else { self.bbox.1 + v * self.bbox.3 }
                } else {
                    // User space starts at the border box's corner.
                    (if horizontal { self.bbox.0 } else { self.bbox.1 }) + v * self.scale
                }
            }
        };
        let size = |l: Option<SvgLen>, horizontal: bool, default: f32| match l {
            None => default,
            Some(SvgLen::Pct(pc)) => {
                let s = if self.filter.primitive_bbox_units {
                    if horizontal { self.bbox.2 } else { self.bbox.3 }
                } else if horizontal {
                    w
                } else {
                    h
                };
                pc / 100.0 * s
            }
            Some(SvgLen::Num(v)) => self.length(v, horizontal),
        };
        let x0 = pos(p.subregion[0], true, 0.0);
        let y0 = pos(p.subregion[1], false, 0.0);
        let x1 = x0 + size(p.subregion[2], true, w - x0);
        let y1 = y0 + size(p.subregion[3], false, h - y0);
        let (x0, y0, x1, y1) = (x0.round() as i64, y0.round() as i64, x1.round() as i64, y1.round() as i64);
        let bw = buf.width as i64;
        for (i, p) in buf.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as i64 % bw, i as i64 / bw);
            if x < x0 || x >= x1 || y < y0 || y >= y1 {
                *p = [0, 0, 0, 0];
            }
        }
    }

    fn step(&mut self, p: &SvgPrimitive) -> RgbaBuffer {
        let ins: Vec<RgbaBuffer> = p.inputs.iter().map(|i| self.input(i)).collect();
        let first = || ins.first().cloned().unwrap_or_else(|| self.input(&SvgInput::Previous));
        let (w, h) = (self.source.width, self.source.height);
        let linear = p.linear_rgb
            && !matches!(p.kind, SvgPrimitiveKind::Offset { .. } | SvgPrimitiveKind::Morphology { .. } | SvgPrimitiveKind::Passthrough);
        let mut ins = ins.clone();
        if linear {
            for b in &mut ins {
                convert(b, true);
            }
        }
        let first_lin = || ins.first().cloned().unwrap_or_else(&first);
        let mut out = match &p.kind {
            SvgPrimitiveKind::Flood(c) => {
                let mut c = *c;
                if linear {
                    c.r = (srgb_to_linear(c.r) * 255.0 + 0.5) as u8;
                    c.g = (srgb_to_linear(c.g) * 255.0 + 0.5) as u8;
                    c.b = (srgb_to_linear(c.b) * 255.0 + 0.5) as u8;
                }
                RgbaBuffer::filled(w, h, [c.r, c.g, c.b, c.a])
            }
            SvgPrimitiveKind::Offset { dx, dy } => {
                shift(&first_lin(), self.length(*dx, true).round() as i32, self.length(*dy, false).round() as i32)
            }
            SvgPrimitiveKind::GaussianBlur { sx, sy } => {
                let mut b = first_lin();
                let (sx, sy) = (self.length(*sx, true).max(0.0), self.length(*sy, false).max(0.0));
                if sx > 0.0 || sy > 0.0 {
                    apply_gaussian_blur(&mut b, sx, sy);
                }
                b
            }
            SvgPrimitiveKind::ColorMatrix(m) => {
                let mut b = first_lin();
                ColorMatrix5x4 { m: *m }.apply(&mut b);
                b
            }
            SvgPrimitiveKind::ComponentTransfer(funcs) => {
                let mut b = first_lin();
                FeComponentTransfer {
                    r: transfer_func(&funcs[0]),
                    g: transfer_func(&funcs[1]),
                    b: transfer_func(&funcs[2]),
                    a: transfer_func(&funcs[3]),
                }
                .apply(&mut b);
                b
            }
            SvgPrimitiveKind::Composite { op, k } => {
                let src = first_lin();
                let mut dst = ins.get(1).cloned().unwrap_or_else(|| RgbaBuffer::new(w, h));
                let op = match op.as_str() {
                    "in" => CompositeOp::In,
                    "out" => CompositeOp::Out,
                    "atop" => CompositeOp::Atop,
                    "xor" => CompositeOp::Xor,
                    "lighter" => CompositeOp::Lighter,
                    "arithmetic" => CompositeOp::Arithmetic { k1: k[0], k2: k[1], k3: k[2], k4: k[3] },
                    _ => CompositeOp::Over,
                };
                fe_composite(&mut dst, &src, op);
                dst
            }
            SvgPrimitiveKind::Blend(mode) => {
                let src = first_lin();
                let mut dst = ins.get(1).cloned().unwrap_or_else(|| RgbaBuffer::new(w, h));
                fe_blend(&mut dst, &src, blend_mode(mode));
                dst
            }
            SvgPrimitiveKind::Merge => {
                let mut acc = RgbaBuffer::new(w, h);
                for b in &ins {
                    fe_composite(&mut acc, b, CompositeOp::Over);
                }
                acc
            }
            SvgPrimitiveKind::Morphology { dilate, rx, ry } => {
                let mut b = first_lin();
                let (rx, ry) = (self.length(*rx, true).round(), self.length(*ry, false).round());
                // A negative or zero radius disables the effect (Filter Effects 1 §9.17).
                if rx > 0.0 || ry > 0.0 {
                    FeMorphology {
                        op: if *dilate { MorphologyOp::Dilate } else { MorphologyOp::Erode },
                        radius_x: rx.max(0.0) as u32,
                        radius_y: ry.max(0.0) as u32,
                    }
                    .apply(&mut b);
                }
                b
            }
            SvgPrimitiveKind::DropShadow { dx, dy, sx, sy, color } => {
                let src = first_lin();
                let mut c = *color;
                if linear {
                    c.r = (srgb_to_linear(c.r) * 255.0 + 0.5) as u8;
                    c.g = (srgb_to_linear(c.g) * 255.0 + 0.5) as u8;
                    c.b = (srgb_to_linear(c.b) * 255.0 + 0.5) as u8;
                }
                let mut shadow = src.clone();
                for px in shadow.pixels.as_chunks_mut::<4>().0 {
                    let a = (px[3] as f32 * c.a as f32 / 255.0).round() as u8;
                    *px = [c.r, c.g, c.b, a];
                }
                let (bx, by) = (self.length(*sx, true).max(0.0), self.length(*sy, false).max(0.0));
                if bx > 0.0 || by > 0.0 {
                    apply_gaussian_blur(&mut shadow, bx, by);
                }
                let mut out = shift(&shadow, self.length(*dx, true).round() as i32, self.length(*dy, false).round() as i32);
                fe_composite(&mut out, &src, CompositeOp::Over);
                out
            }
            SvgPrimitiveKind::Passthrough => first_lin(),
        };
        if linear {
            convert(&mut out, false);
        }
        self.clip_subregion(p, &mut out);
        out
    }
}

/// Runs `filter` on the layer pixels `px` (`w` x `h`, straight RGBA). `bbox` is the
/// element's border box in the buffer's device px. Everything outside the filter region
/// ends up transparent; returns the area that may now hold paint.
pub fn apply(px: &mut [u8], w: u32, h: u32, filter: &SvgFilter, bbox: (f32, f32, f32, f32), scale: f32) -> PxRect {
    let (rx, ry, rw, rh) = region_rect(filter, bbox, scale);
    let region = PxRect {
        x0: rx.floor() as i32,
        y0: ry.floor() as i32,
        x1: (rx + rw).ceil() as i32,
        y1: (ry + rh).ceil() as i32,
    };
    let clipped = region.intersect(&PxRect::full(w, h));
    let stride = w as usize;
    if clipped.is_empty() || filter.primitives.is_empty() {
        // An empty region, or a filter with no primitives, leaves nothing to show.
        px.fill(0);
        return PxRect::EMPTY;
    }
    // The region's pixels, as the filter's source graphic.
    let (cw, ch) = ((clipped.x1 - clipped.x0) as u32, (clipped.y1 - clipped.y0) as u32);
    let mut source = RgbaBuffer::new(cw, ch);
    for y in 0..ch as usize {
        let from = ((clipped.y0 as usize + y) * stride + clipped.x0 as usize) * 4;
        let to = y * cw as usize * 4;
        source.pixels[to..to + cw as usize * 4].copy_from_slice(&px[from..from + cw as usize * 4]);
    }
    let mut run = Run {
        filter,
        source,
        results: HashMap::new(),
        last: None,
        bbox: (bbox.0 - clipped.x0 as f32, bbox.1 - clipped.y0 as f32, bbox.2, bbox.3),
        scale,
    };
    for p in &filter.primitives {
        let out = run.step(p);
        if let Some(name) = p.result.as_deref() {
            run.results.insert(name, out.clone());
        }
        run.last = Some(out);
    }
    let result = run.last.unwrap_or_else(|| RgbaBuffer::new(cw, ch));
    px.fill(0);
    for y in 0..ch as usize {
        let to = ((clipped.y0 as usize + y) * stride + clipped.x0 as usize) * 4;
        let from = y * cw as usize * 4;
        px[to..to + cw as usize * 4].copy_from_slice(&result.pixels[from..from + cw as usize * 4]);
    }
    clipped
}

/// Replaces every `url(#id)` in a filter list with the `<filter>` it names. `None` when
/// one names no `<filter>`: the whole list is then ignored (Filter Effects 1 §5).
pub fn resolve_urls(
    dom: &DomTree,
    filters: &[nirvana_style::effects::FilterOp],
    bounds: (f32, f32),
) -> Option<Vec<nirvana_style::effects::FilterOp>> {
    use nirvana_style::effects::FilterOp;
    filters
        .iter()
        .map(|f| match f {
            FilterOp::Url(id) => from_dom(dom, id, bounds).map(|s| FilterOp::Svg(Arc::new(s))),
            other => Some(other.clone()),
        })
        .collect()
}
