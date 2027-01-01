//! Pure-Rust SVG parser and anti-aliased vector rasterizer powered by `tiny-skia`.
//! Supports both standalone SVG byte streams (`<img src="*.svg">`, `data:image/svg+xml`)
//! and inline DOM `<svg>` subtrees, which are converted to the same tree and share one
//! renderer.
//!
//! Styling follows the SVG cascade: presentation attributes, then `<style>` rules,
//! then the `style` attribute. Paint servers (linear and radial gradients), clip
//! paths and `<use>`/`<symbol>` are supported.

use crate::image::{DecodedImage, ImageError, VectorSource, MAX_IMAGE_DIMENSION};
use nirvana_core::color::Rgba;
use nirvana_dom::{DomTree, NodeId, NodeType};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use nirvana_style::effects::{self as fx, TransformOp};
use nirvana_style::values::Length;
use std::cell::Cell;
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint,
    Path, PathBuilder, Pixmap, Point as TsPoint, RadialGradient, Shader, SpreadMode,
    Stroke, Transform,
};

/// Returns `true` if `bytes` looks like an SVG XML document.
pub fn is_svg_bytes(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(4096)];
    // The cut may split a multi-byte character; only the valid start matters.
    let s = match std::str::from_utf8(prefix) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&prefix[..e.valid_up_to()]).unwrap_or(""),
    };
    let mut rest = s.trim_start_matches(['\u{FEFF}', ' ', '\t', '\r', '\n']);
    // Skip an XML declaration, comments, processing instructions and a DOCTYPE: editors
    // and build tools put licence comments or `<!DOCTYPE svg ...>` before the root.
    loop {
        let low = rest.get(..9).unwrap_or(rest).to_ascii_lowercase();
        let end = if low.starts_with("<!--") {
            rest.find("-->").map(|i| i + 3)
        } else if low.starts_with("<?") {
            rest.find("?>").map(|i| i + 2)
        } else if low.starts_with("<!doctype") {
            rest.find('>').map(|i| i + 1)
        } else {
            break;
        };
        match end {
            Some(e) => rest = rest[e..].trim_start_matches([' ', '\t', '\r', '\n']),
            None => return false,
        }
    }
    rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("<svg"))
        || rest.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("<svg:svg"))
}

/// Decodes standalone SVG bytes into an RGBA8 `DecodedImage`.
pub fn decode_svg(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ImageError::DecodeFailed("SVG is not valid UTF-8".to_string()))?;
    let nodes = parse_svg_xml(text);
    let Some(root) = nodes.iter().find(|n| local_name(&n.tag) == "svg") else {
        return Err(ImageError::DecodeFailed("Missing <svg> root".to_string()));
    };

    let view_box = root
        .attr("viewBox")
        .and_then(parse_view_box);
    let attr_w = root.attr("width").and_then(parse_svg_len);
    let attr_h = root.attr("height").and_then(parse_svg_len);

    let (vb_w, vb_h) = view_box.map(|(_, _, w, h)| (w, h)).unwrap_or((
        attr_w.unwrap_or(64.0).max(1.0),
        attr_h.unwrap_or(64.0).max(1.0),
    ));

    let (mut out_w, mut out_h) = match (attr_w, attr_h) {
        (Some(w), Some(h)) => (w, h),
        // No viewBox means no natural ratio: the missing side takes the default
        // object size (300x150), as browsers do for an SVG image.
        (Some(w), None) if view_box.is_none() => (w, 150.0),
        (None, Some(h)) if view_box.is_none() => (300.0, h),
        (Some(w), None) => (w, w * (vb_h / vb_w.max(1.0))),
        (None, Some(h)) => (h * (vb_w / vb_h.max(1.0)), h),
        (None, None) => (vb_w, vb_h),
    };

    // Natural sizing for CSS: a length side is natural, a percent or missing side is
    // not; the ratio comes from two lengths, else from the viewBox.
    let ratio = match (attr_w, attr_h) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(w / h),
        (Some(_), Some(_)) => None,
        _ => view_box.map(|(_, _, w, h)| w / h),
    };
    let (nat_w, nat_h) = match (attr_w, attr_h, ratio) {
        (Some(w), None, Some(r)) => (Some(w), Some(w / r)),
        (None, Some(h), Some(r)) => (Some(h * r), Some(h)),
        other => (other.0, other.1),
    };
    let source = Arc::new(VectorSource {
        id: hash_bytes(bytes),
        bytes: bytes.to_vec(),
        width: nat_w,
        height: nat_h,
        ratio,
    });

    // A viewBox with a zero width or height disables rendering: such an image
    // paints nothing at all, whatever size it is drawn at.
    let zero_view_box = root
        .attr("viewBox")
        .map(|v| {
            let n = parse_number_list(v);
            n.len() >= 4 && (n[2] == 0.0 || n[3] == 0.0)
        })
        .unwrap_or(false);
    if zero_view_box {
        let pixmap = Pixmap::new(1, 1).ok_or(ImageError::InvalidDimensions)?;
        let (w, h) = (attr_w.unwrap_or(0.0), attr_h.unwrap_or(0.0));
        return Ok(pixmap_to_decoded_image(&pixmap).with_natural(w.max(0.001), h.max(0.001)));
    }

    // Kept exact (not rounded) so an extreme ratio like 8 x 0.0000001 keeps its shape.
    let natural = (out_w.max(1e-6), out_h.max(1e-6));
    let (css_w, css_h) = (out_w, out_h);
    // Rasterize small vector icons at crisp minimum resolution, cap huge ones
    let max_dim = out_w.max(out_h).max(1.0);
    if max_dim < 48.0 {
        let up = 48.0 / max_dim;
        out_w *= up;
        out_h *= up;
    } else if max_dim > 1024.0 {
        let down = 1024.0 / max_dim;
        out_w *= down;
        out_h *= down;
    }

    let pw = (out_w.round() as u32).clamp(1, MAX_IMAGE_DIMENSION);
    let ph = (out_h.round() as u32).clamp(1, MAX_IMAGE_DIMENSION);
    let pixmap = render_image_root(root, css_w, css_h, pw, ph).ok_or(ImageError::InvalidDimensions)?;
    let mut img = pixmap_to_decoded_image(&pixmap).with_natural(natural.0, natural.1);
    img.vector = Some(source);
    Ok(img)
}

/// Draws a standalone SVG image's root at `css_w`×`css_h` CSS px into a `pw`×`ph`
/// pixmap. With no viewBox, user units are CSS px of an image of its own natural
/// length size (scaled to the shown size), or of the shown size when it has none.
fn render_image_root(root: &XmlNode, css_w: f32, css_h: f32, pw: u32, ph: u32) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(pw, ph)?;
    // A standalone SVG image paints its root element's CSS background (as browsers do
    // for `<img src="x.svg">`), so `<svg style="background: green">` is a filled square.
    if let Some(bg) = root_style_background(root) {
        pixmap.fill(Color::from_rgba8(bg.r, bg.g, bg.b, bg.a));
    }
    if root.attr("viewBox").is_none() {
        let attr_w = root.attr("width").and_then(parse_svg_len);
        let attr_h = root.attr("height").and_then(parse_svg_len);
        let (uw, uh) = match (attr_w, attr_h) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
            _ => (css_w.max(1e-3), css_h.max(1e-3)),
        };
        let mut root = root.clone();
        root.attrs.push(("viewBox".to_string(), format!("0 0 {uw} {uh}")));
        root.attrs.retain(|(k, _)| k != "preserveAspectRatio");
        root.attrs.push(("preserveAspectRatio".to_string(), "none".to_string()));
        render_root(&root, pw, ph, Rgba::new(0, 0, 0, 255), &mut pixmap);
    } else {
        render_root(root, pw, ph, Rgba::new(0, 0, 0, 255), &mut pixmap);
    }
    Some(pixmap)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Most pixels one cached vector raster may hold (16 MB of RGBA).
const MAX_VECTOR_RASTER_PIXELS: f32 = 4.0 * 1024.0 * 1024.0;
/// Rasters kept per thread before the cache is emptied.
const VECTOR_CACHE_ENTRIES: usize = 256;
/// Bytes of raster kept per thread before the cache is emptied (phones have little memory).
const VECTOR_CACHE_BYTES: usize = 48 * 1024 * 1024;

/// Cached rasters keyed by source hash and raster size, plus the bytes they hold.
type VectorCache = (HashMap<(u64, u32, u32), Arc<DecodedImage>>, usize);

thread_local! {
    static VECTOR_CACHE: std::cell::RefCell<VectorCache> =
        std::cell::RefCell::new((HashMap::new(), 0));
}

/// The image to draw into a `w`×`h` CSS px rect. An SVG is drawn again from its source
/// at that size (twice as many pixels, for sharp edges on dense screens), so a 16px
/// icon shown at 200px is not a blurry stretch of a small raster. Other images, and
/// SVGs whose raster already fits, are returned as they are.
pub fn vector_raster(img: &Arc<DecodedImage>, w: f32, h: f32) -> Arc<DecodedImage> {
    let Some(src) = img.vector.as_ref() else { return img.clone() };
    if !(w >= 0.5 && h >= 0.5) || !w.is_finite() || !h.is_finite() {
        return img.clone();
    }
    let mut scale = 2.0f32;
    scale = scale.min(MAX_IMAGE_DIMENSION as f32 / w.max(h));
    scale = scale.min((MAX_VECTOR_RASTER_PIXELS / (w * h)).sqrt());
    let pw = ((w * scale).round() as u32).clamp(1, MAX_IMAGE_DIMENSION);
    let ph = ((h * scale).round() as u32).clamp(1, MAX_IMAGE_DIMENSION);
    // The decode raster is already as sharp as this would be.
    if img.width >= pw && img.height >= ph && img.width <= pw * 2 && img.height <= ph * 2 {
        let (iw, ih) = (img.width as f32, img.height as f32);
        if ((iw / ih) - (w / h)).abs() < 0.01 * (w / h) {
            return img.clone();
        }
    }
    let key = (src.id, pw, ph);
    if let Some(hit) = VECTOR_CACHE.with(|c| c.borrow().0.get(&key).cloned()) {
        return hit;
    }
    let Ok(text) = std::str::from_utf8(&src.bytes) else { return img.clone() };
    let nodes = parse_svg_xml(text);
    let Some(root) = nodes.iter().find(|n| local_name(&n.tag) == "svg") else { return img.clone() };
    let Some(pixmap) = render_image_root(root, w, h, pw, ph) else { return img.clone() };
    let mut out = pixmap_to_decoded_image(&pixmap);
    out.natural = img.natural.or(Some((img.width as f32, img.height as f32)));
    out.vector = img.vector.clone();
    let out = Arc::new(out);
    VECTOR_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let bytes = out.rgba_pixels.len();
        if c.0.len() >= VECTOR_CACHE_ENTRIES || c.1 + bytes > VECTOR_CACHE_BYTES {
            c.0.clear();
            c.1 = 0;
        }
        c.1 += bytes;
        c.0.insert(key, out.clone());
    });
    out
}

/// Computes intrinsic `(width, height)` for an inline `<svg>` DOM element.
pub fn measure_svg_dom_intrinsic(dom: &DomTree, svg_id: NodeId) -> (f32, f32) {
    let attr_w = dom.get_attribute(svg_id, "width").and_then(parse_svg_len);
    let attr_h = dom.get_attribute(svg_id, "height").and_then(parse_svg_len);
    let view_box = dom
        .get_attribute(svg_id, "viewBox")
        .or_else(|| dom.get_attribute(svg_id, "viewbox"))
        .and_then(parse_view_box);

    match (attr_w, attr_h, view_box) {
        (Some(w), Some(h), _) if w > 0.0 && h > 0.0 => (w, h),
        (Some(w), None, Some((_, _, vb_w, vb_h))) if w > 0.0 && vb_w > 0.0 => {
            (w, (w * (vb_h / vb_w)).max(1.0))
        }
        (None, Some(h), Some((_, _, vb_w, vb_h))) if h > 0.0 && vb_h > 0.0 => {
            ((h * (vb_w / vb_h)).max(1.0), h)
        }
        (_, _, Some((_, _, vb_w, vb_h))) if vb_w > 0.0 && vb_h > 0.0 => {
            (vb_w.min(64.0), vb_h.min(64.0))
        }
        _ => (24.0, 24.0),
    }
}

/// Rasterizes an inline `<svg>` DOM element into a `DecodedImage`.
pub fn rasterize_svg_dom(
    dom: &DomTree,
    svg_id: NodeId,
    target_w: f32,
    target_h: f32,
    current_color: Rgba,
) -> Option<DecodedImage> {
    rasterize_svg_dom_styled(dom, svg_id, target_w, target_h, current_color, &|_| (None, None, None))
}

/// Per-element SVG paint from the CSS cascade: `(fill, stroke, stop-color)` as SVG paint strings.
pub type SvgPaintLookup<'a> = &'a dyn Fn(NodeId) -> (Option<String>, Option<String>, Option<String>);

/// The page cascade's properties for one SVG element, beyond fill and stroke.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SvgCssProps {
    /// `Some` when CSS sets `transform` (or `translate` / `rotate` / `scale`): it replaces
    /// the element's `transform` attribute.
    pub ops: Option<Vec<TransformOp>>,
    /// `transform-origin` when the author set it (SVG elements default to `0 0`).
    pub origin: Option<(Length, Length)>,
    /// `transform-box` (0 = initial, 1 content-box, 2 border-box, 3 fill-box,
    /// 4 stroke-box, 5 view-box).
    pub transform_box: u8,
    /// Other SVG presentation properties set by CSS (`stroke-width`, `opacity`, ...).
    pub decls: Vec<(String, String)>,
}

/// Per-element transform properties from the page's CSS cascade.
pub type SvgTransformLookup<'a> = &'a dyn Fn(NodeId) -> SvgCssProps;

/// Like [`rasterize_svg_dom`], with `fill` / `stroke` set by CSS rules. CSS beats the
/// element's own presentation attributes, so `.logo path { fill: #fff }` recolours
/// a logo drawn with `fill="#000"`.
pub fn rasterize_svg_dom_styled(
    dom: &DomTree,
    svg_id: NodeId,
    target_w: f32,
    target_h: f32,
    current_color: Rgba,
    paint: SvgPaintLookup<'_>,
) -> Option<DecodedImage> {
    rasterize_svg_dom_css(dom, svg_id, target_w, target_h, current_color, paint, &|_| SvgCssProps::default())
}

/// Like [`rasterize_svg_dom_styled`], with the page's `transform`, `transform-origin`
/// and `transform-box` applied to the elements inside the `<svg>` (a CSS-rotated
/// chevron, a spinner turned about its centre with `transform-box: fill-box`).
pub fn rasterize_svg_dom_css(
    dom: &DomTree,
    svg_id: NodeId,
    target_w: f32,
    target_h: f32,
    current_color: Rgba,
    paint: SvgPaintLookup<'_>,
    xform: SvgTransformLookup<'_>,
) -> Option<DecodedImage> {
    if target_w <= 0.5 || target_h <= 0.5 {
        return None;
    }
    let scale_factor = 2.0f32;
    let pw = ((target_w * scale_factor).round() as u32).clamp(1, 1024);
    let ph = ((target_h * scale_factor).round() as u32).clamp(1, 1024);
    let mut root = xml_from_dom(dom, svg_id, 0, paint, xform)?;
    if root.attr("viewBox").is_none() {
        // Without a viewBox, user units are CSS pixels of the laid-out box.
        root.attrs.push(("viewBox".to_string(), format!("0 0 {target_w} {target_h}")));
    }
    let mut pixmap = Pixmap::new(pw, ph)?;
    let externals = collect_external_svg_defs(dom, svg_id, &root, paint, xform);
    render_root_with_externals(&root, &externals, pw, ph, current_color, &mut pixmap);
    Some(pixmap_to_decoded_image(&pixmap))
}

fn extract_fragment_id(raw: &str) -> Option<&str> {
    let trimmed = raw
        .trim()
        .strip_prefix("url(")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw)
        .trim()
        .trim_matches(['"', '\'']);
    trimmed.strip_prefix('#').filter(|s| !s.is_empty())
}

fn collect_refs_in_xml(node: &XmlNode, defined: &mut HashSet<String>, referenced: &mut Vec<String>) {
    if let Some(id) = node.attr("id") {
        defined.insert(id.to_string());
    }
    for (k, v) in &node.attrs {
        if (k.eq_ignore_ascii_case("href") || k.eq_ignore_ascii_case("xlink:href"))
            && let Some(id) = extract_fragment_id(v)
        {
            referenced.push(id.to_string());
        } else if v.contains('#') {
            let mut rest = v.as_str();
            while let Some(pos) = rest.find("url(") {
                rest = &rest[pos + 4..];
                if let Some(end) = rest.find(')') {
                    if let Some(id) = extract_fragment_id(&rest[..end]) {
                        referenced.push(id.to_string());
                    }
                    rest = &rest[end + 1..];
                } else {
                    break;
                }
            }
        }
    }
    for c in &node.children {
        collect_refs_in_xml(c, defined, referenced);
    }
}

/// Resolves document-wide `<symbol>`/`<defs>`/`<g>`/`<linearGradient>` `#id` targets defined
/// in sibling SVG sprites (e.g. YouTube's icon sprite sheet) when missing inside `svg_id`.
fn collect_external_svg_defs(
    dom: &DomTree,
    svg_id: NodeId,
    root: &XmlNode,
    paint: SvgPaintLookup<'_>,
    xform: SvgTransformLookup<'_>,
) -> Vec<XmlNode> {
    let mut defined = HashSet::new();
    let mut referenced = Vec::new();
    collect_refs_in_xml(root, &mut defined, &mut referenced);
    if referenced.iter().all(|id| defined.contains(id)) {
        return Vec::new();
    }

    let mut doc_root = svg_id;
    while let Some(parent) = dom.parent(doc_root) {
        doc_root = parent;
    }

    let mut externals = Vec::new();
    let mut visited = HashSet::new();
    for _ in 0..4 {
        let missing: HashSet<String> = referenced
            .drain(..)
            .filter(|id| !defined.contains(id) && visited.insert(id.clone()))
            .collect();
        if missing.is_empty() {
            break;
        }
        let mut remaining = missing.len();
        let mut stack = vec![doc_root];
        while let Some(nid) = stack.pop() {
            if nid == svg_id {
                continue;
            }
            if dom.node_type(nid) == Some(NodeType::Element)
                && let Some(id_attr) = dom.get_attribute(nid, "id")
                && missing.contains(id_attr)
                && let Some(xml) = xml_from_dom(dom, nid, 0, paint, xform)
            {
                collect_refs_in_xml(&xml, &mut defined, &mut referenced);
                externals.push(xml);
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
                continue;
            }
            for child in dom.children(nid) {
                stack.push(child);
            }
        }
    }
    externals
}

/// Renders an outermost `<svg>` element into a `pw`×`ph` pixmap. `current_color` is
/// also the initial fill: inline icons are routinely coloured with page CSS such as
/// `svg { fill: currentColor }`, which the SVG subtree itself does not carry.
fn render_root(root: &XmlNode, pw: u32, ph: u32, current_color: Rgba, pixmap: &mut Pixmap) {
    render_root_with_externals(root, &[], pw, ph, current_color, pixmap);
}

fn render_root_with_externals(
    root: &XmlNode,
    externals: &[XmlNode],
    pw: u32,
    ph: u32,
    current_color: Rgba,
    pixmap: &mut Pixmap,
) {
    let root_tx = match root.attr("viewBox").and_then(parse_view_box) {
        Some((vx, vy, vw, vh)) => {
            view_box_transform_par(vx, vy, vw, vh, pw as f32, ph as f32, root.attr("preserveAspectRatio"))
        }
        None => Transform::identity(),
    };
    let doc = SvgDoc::with_externals(root, externals, pw, ph);
    let mut state = SvgPaintState::root(current_color, root_tx);
    state.fill = Some(SvgPaint::Color(current_color));
    state.apply_element(root, &doc);
    if let Some(t) = root.attr("transform").and_then(parse_svg_transform) {
        state.transform = state.transform.pre_concat(t);
    }
    if state.hidden {
        return;
    }
    let (vp_w, vp_h) = root
        .attr("viewBox")
        .and_then(parse_view_box)
        .map(|(_, _, vw, vh)| (vw.max(1.0), vh.max(1.0)))
        .unwrap_or((pw as f32, ph as f32));
    for child in &root.children {
        render_node(child, &state, pixmap, &doc, vp_w, vp_h, 1);
    }
}

fn local_name(tag: &str) -> String {
    tag.rsplit(':').next().unwrap_or(tag).to_ascii_lowercase()
}
/// Rasterizes the content of an SVG `<mask>` element for a box of `w`×`h` CSS px
/// (CSS Masking 1 §8): user units are the box's CSS px, or fractions of it with
/// `maskContentUnits="objectBoundingBox"`. Content paints black unless it says
/// otherwise. Returns the image and whether `mask-type: alpha` asks for its alpha
/// rather than its luminance.
pub fn rasterize_svg_mask(dom: &DomTree, mask_id: NodeId, w: f32, h: f32) -> Option<(DecodedImage, bool)> {
    if w <= 0.5 || h <= 0.5 {
        return None;
    }
    let no_paint: SvgPaintLookup<'_> = &|_| (None, None, None);
    let no_css: SvgTransformLookup<'_> = &|_| SvgCssProps::default();
    let mut root = xml_from_dom(dom, mask_id, 0, no_paint, no_css)?;
    let style_alpha = root.attr("style").is_some_and(|st| {
        st.split(';').any(|d| {
            let mut kv = d.splitn(2, ':');
            let k = kv.next().unwrap_or("").trim();
            let v = kv.next().unwrap_or("").trim();
            k.eq_ignore_ascii_case("mask-type") && v.eq_ignore_ascii_case("alpha")
        })
    });
    let alpha = style_alpha || root.attr("mask-type").is_some_and(|v| v.trim().eq_ignore_ascii_case("alpha"));
    let bbox_units = root.attr("maskContentUnits").is_some_and(|v| v.trim() == "objectBoundingBox");
    root.tag = "svg".to_string();
    root.attrs.retain(|(k, _)| {
        !matches!(
            k.to_ascii_lowercase().as_str(),
            "x" | "y" | "width" | "height" | "viewbox" | "transform" | "style" | "mask-type" | "maskunits"
                | "maskcontentunits" | "id" | "preserveaspectratio"
        )
    });
    let view_box = if bbox_units { "0 0 1 1".to_string() } else { format!("0 0 {w} {h}") };
    root.attrs.push(("viewBox".to_string(), view_box));
    root.attrs.push(("preserveAspectRatio".to_string(), "none".to_string()));
    let pw = ((w * 2.0).round() as u32).clamp(1, 2048);
    let ph = ((h * 2.0).round() as u32).clamp(1, 2048);
    let mut pixmap = Pixmap::new(pw, ph)?;
    let externals = collect_external_svg_defs(dom, mask_id, &root, no_paint, no_css);
    render_root_with_externals(&root, &externals, pw, ph, Rgba::BLACK, &mut pixmap);
    Some((pixmap_to_decoded_image(&pixmap), alpha))
}

pub(crate) fn pixmap_to_decoded_image(pixmap: &Pixmap) -> DecodedImage {
    let w = pixmap.width();
    let h = pixmap.height();
    let src = pixmap.data();
    let mut straight = Vec::with_capacity(src.len());
    for chunk in src.as_chunks::<4>().0 {
        let a = chunk[3];
        if a == 0 {
            straight.extend_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            straight.extend_from_slice(chunk);
        } else {
            let af = a as f32 / 255.0;
            let r = (chunk[0] as f32 / af).round().clamp(0.0, 255.0) as u8;
            let g = (chunk[1] as f32 / af).round().clamp(0.0, 255.0) as u8;
            let b = (chunk[2] as f32 / af).round().clamp(0.0, 255.0) as u8;
            straight.extend_from_slice(&[r, g, b, a]);
        }
    }
    DecodedImage::new(w, h, straight)
}

/// A fill or stroke paint: a colour, or a reference to a gradient (`url(#id)`).
#[derive(Debug, Clone, PartialEq)]
enum SvgPaint {
    Color(Rgba),
    Url(String, Option<Rgba>),
}

#[derive(Debug, Clone)]
struct SvgPaintState {
    fill: Option<SvgPaint>,
    stroke: Option<SvgPaint>,
    stroke_width: f32,
    opacity: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    even_odd: bool,
    line_cap: LineCap,
    line_join: LineJoin,
    transform: Transform,
    current_color: Rgba,
    hidden: bool,
    clip: Option<Rc<Mask>>,
    /// `stroke-dasharray` (empty = solid) and `stroke-dashoffset`.
    dash: Vec<f32>,
    dash_offset: f32,
    miter_limit: f32,
    /// Text properties, inherited down the tree like the paints.
    font: SvgFont,
}

/// The inherited text properties of an SVG element.
#[derive(Debug, Clone, PartialEq)]
struct SvgFont {
    size: f32,
    families: Rc<[String]>,
    weight: u16,
    italic: bool,
    letter_spacing: f32,
    /// `text-anchor`: 0 start, 1 middle, 2 end.
    anchor: u8,
    /// `dominant-baseline` / `alignment-baseline`: where `y` sits on the glyphs.
    baseline: SvgBaseline,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SvgBaseline {
    Alphabetic,
    Middle,
    Hanging,
    TextTop,
    TextBottom,
}

impl Default for SvgFont {
    fn default() -> Self {
        Self {
            size: 16.0,
            families: Rc::from(vec!["serif".to_string()]),
            weight: 400,
            italic: false,
            letter_spacing: 0.0,
            anchor: 0,
            baseline: SvgBaseline::Alphabetic,
        }
    }
}

impl SvgPaintState {
    fn root(current_color: Rgba, transform: Transform) -> Self {
        Self {
            fill: Some(SvgPaint::Color(Rgba::new(0, 0, 0, 255))),
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            even_odd: false,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            transform,
            current_color,
            hidden: false,
            clip: None,
            dash: Vec::new(),
            dash_offset: 0.0,
            miter_limit: 4.0,
            font: SvgFont::default(),
        }
    }

    /// Applies one presentation property (attribute or CSS declaration).
    fn apply_property(&mut self, key: &str, val: &str) {
        let val = val.trim().trim_end_matches("!important").trim();
        match key.trim() {
            "fill" => self.fill = parse_svg_paint(val, self.current_color),
            "stroke" => self.stroke = parse_svg_paint(val, self.current_color),
            "stroke-width" => {
                if let Some(w) = parse_svg_len(val) {
                    self.stroke_width = w.max(0.0);
                }
            }
            "opacity" => {
                if let Some(o) = parse_opacity(val) {
                    self.opacity = (self.opacity * o).clamp(0.0, 1.0);
                }
            }
            "fill-opacity" => {
                if let Some(o) = parse_opacity(val) {
                    self.fill_opacity = o;
                }
            }
            "stroke-opacity" => {
                if let Some(o) = parse_opacity(val) {
                    self.stroke_opacity = o;
                }
            }
            "fill-rule" => self.even_odd = val.eq_ignore_ascii_case("evenodd"),
            "stroke-dasharray" => {
                if val.eq_ignore_ascii_case("none") {
                    self.dash.clear();
                } else {
                    let parts: Vec<Option<f32>> = val
                        .split(|c: char| c.is_ascii_whitespace() || c == ',')
                        .filter(|t| !t.is_empty())
                        .map(|t| parse_svg_len(t).filter(|v| *v >= 0.0))
                        .collect();
                    // Any bad or negative entry makes the whole list invalid.
                    if !parts.is_empty() && parts.iter().all(Option::is_some) {
                        let mut d: Vec<f32> = parts.into_iter().flatten().collect();
                        if d.len() % 2 == 1 {
                            d.extend_from_within(..);
                        }
                        self.dash = if d.iter().sum::<f32>() > 0.0 { d } else { Vec::new() };
                    }
                }
            }
            "stroke-dashoffset" => {
                if let Some(v) = parse_svg_len(val) {
                    self.dash_offset = v;
                }
            }
            "stroke-miterlimit" => {
                if let Ok(v) = val.parse::<f32>()
                    && v >= 1.0
                {
                    self.miter_limit = v;
                }
            }
            "stroke-linecap" => {
                self.line_cap = match val {
                    "round" => LineCap::Round,
                    "square" => LineCap::Square,
                    _ => LineCap::Butt,
                };
            }
            "stroke-linejoin" => {
                self.line_join = match val {
                    "round" => LineJoin::Round,
                    "bevel" => LineJoin::Bevel,
                    _ => LineJoin::Miter,
                };
            }
            "color" => {
                if let Some(SvgPaint::Color(col)) = parse_svg_paint(val, self.current_color) {
                    self.current_color = col;
                }
            }
            "display" => {
                if val.eq_ignore_ascii_case("none") {
                    self.hidden = true;
                }
            }
            "visibility" => self.hidden = matches!(val, "hidden" | "collapse"),
            "font-size" => {
                let parent = self.font.size;
                let size = match val {
                    "xx-small" => Some(9.0),
                    "x-small" => Some(10.0),
                    "small" => Some(13.0),
                    "medium" => Some(16.0),
                    "large" => Some(18.0),
                    "x-large" => Some(24.0),
                    "xx-large" => Some(32.0),
                    "smaller" => Some(parent / 1.2),
                    "larger" => Some(parent * 1.2),
                    _ => val
                        .strip_suffix('%')
                        .and_then(|p| p.trim().parse::<f32>().ok())
                        .map(|p| parent * p / 100.0)
                        .or_else(|| parse_text_len(val, parent)),
                };
                if let Some(v) = size.filter(|v| v.is_finite() && *v >= 0.0) {
                    self.font.size = v;
                }
            }
            "font-family" => {
                let list: Vec<String> = val
                    .split(',')
                    .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
                    .filter(|f| !f.is_empty())
                    .collect();
                if !list.is_empty() {
                    self.font.families = Rc::from(list);
                }
            }
            "font-weight" => {
                self.font.weight = match val {
                    "normal" => 400,
                    "bold" => 700,
                    "bolder" => (self.font.weight + 300).min(900),
                    "lighter" => self.font.weight.saturating_sub(300).max(100),
                    _ => val.parse::<u16>().ok().filter(|w| (1..=1000).contains(w)).unwrap_or(self.font.weight),
                };
            }
            "font-style" => self.font.italic = matches!(val, "italic" | "oblique"),
            "letter-spacing" => {
                if val == "normal" {
                    self.font.letter_spacing = 0.0;
                } else if let Some(v) = parse_text_len(val, self.font.size) {
                    self.font.letter_spacing = v;
                }
            }
            "text-anchor" => {
                self.font.anchor = match val {
                    "middle" => 1,
                    "end" => 2,
                    _ => 0,
                };
            }
            "dominant-baseline" | "alignment-baseline" => {
                self.font.baseline = match val {
                    "middle" | "central" => SvgBaseline::Middle,
                    "hanging" => SvgBaseline::Hanging,
                    "text-before-edge" | "text-top" | "before-edge" => SvgBaseline::TextTop,
                    "text-after-edge" | "text-bottom" | "after-edge" | "ideographic" => SvgBaseline::TextBottom,
                    _ => SvgBaseline::Alphabetic,
                };
            }
            _ => {}
        }
    }

    /// Applies an element's styling in cascade order: presentation attributes, then
    /// matching `<style>` rules, then the `style` attribute. The element's own
    /// transform is applied separately ([`element_transform`]).
    fn apply_element(&mut self, node: &XmlNode, doc: &SvgDoc) {
        for (k, v) in &node.attrs {
            if k != "style" && k != "transform" {
                self.apply_property(k, v);
            }
        }
        for (k, v) in doc.matching_declarations(node) {
            self.apply_property(k, v);
        }
        if let Some(style) = node.attr("style") {
            for (k, v) in parse_declarations(style) {
                self.apply_property(&k, &v);
            }
        }
    }
}

fn parse_opacity(val: &str) -> Option<f32> {
    let v = val.trim();
    let n = if let Some(p) = v.strip_suffix('%') {
        p.trim().parse::<f32>().ok()? / 100.0
    } else {
        v.parse::<f32>().ok()?
    };
    n.is_finite().then(|| n.clamp(0.0, 1.0))
}

/// Splits `a: b; c: d` into pairs (lower-cased names).
fn parse_declarations(s: &str) -> Vec<(String, String)> {
    s.split(';')
        .filter_map(|d| {
            let (k, v) = d.split_once(':')?;
            let k = k.trim().to_ascii_lowercase();
            (!k.is_empty()).then(|| (k, v.trim().to_string()))
        })
        .collect()
}

/// A simple selector from an SVG `<style>` sheet: `tag`, `.class`, `#id` or a compound
/// of them. Rules with combinators are ignored rather than guessed.
#[derive(Debug, Clone)]
struct SvgSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
}

impl SvgSelector {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() || s.contains([' ', '>', '+', '~', ':', '[', '*']) {
            return None;
        }
        let mut sel = SvgSelector { tag: None, id: None, classes: Vec::new() };
        let mut cur = String::new();
        let mut kind = 't';
        let flush = |kind: char, cur: &mut String, sel: &mut SvgSelector| {
            if !cur.is_empty() {
                match kind {
                    '.' => sel.classes.push(std::mem::take(cur)),
                    '#' => sel.id = Some(std::mem::take(cur)),
                    _ => sel.tag = Some(std::mem::take(cur).to_ascii_lowercase()),
                }
            }
        };
        for ch in s.chars() {
            if ch == '.' || ch == '#' {
                flush(kind, &mut cur, &mut sel);
                kind = ch;
            } else {
                cur.push(ch);
            }
        }
        flush(kind, &mut cur, &mut sel);
        Some(sel)
    }

    fn matches(&self, node: &XmlNode) -> bool {
        if let Some(t) = &self.tag
            && !node.tag.eq_ignore_ascii_case(t)
        {
            return false;
        }
        if let Some(id) = &self.id
            && node.attr("id") != Some(id.as_str())
        {
            return false;
        }
        let classes = node.attr("class").unwrap_or("");
        self.classes
            .iter()
            .all(|c| classes.split_ascii_whitespace().any(|have| have == c))
    }

    fn specificity(&self) -> (u8, u8, u8) {
        (self.id.is_some() as u8, self.classes.len() as u8, self.tag.is_some() as u8)
    }
}

/// Document-wide context: elements by id (for gradients, clip paths and `<use>`),
/// `<style>` rules, and the output raster size.
struct SvgDoc<'a> {
    ids: HashMap<String, &'a XmlNode>,
    rules: Vec<(SvgSelector, Vec<(String, String)>)>,
    width: u32,
    height: u32,
}

impl<'a> SvgDoc<'a> {
    fn with_externals(root: &'a XmlNode, externals: &'a [XmlNode], width: u32, height: u32) -> Self {
        let mut doc = SvgDoc { ids: HashMap::new(), rules: Vec::new(), width, height };
        doc.index(root);
        for ext in externals {
            doc.index(ext);
        }
        // Lower specificity first, so later application lets the more specific win.
        doc.rules.sort_by_key(|(sel, _)| sel.specificity());
        doc
    }

    fn index(&mut self, node: &'a XmlNode) {
        if let Some(id) = node.attr("id") {
            self.ids.entry(id.to_string()).or_insert(node);
        }
        if node.tag.eq_ignore_ascii_case("style") {
            self.parse_sheet(&node.text);
        }
        for child in &node.children {
            self.index(child);
        }
    }

    fn parse_sheet(&mut self, css: &str) {
        let mut rest = strip_css_comments(css);
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else { break };
            let selectors = &rest[..open];
            let decls = parse_declarations(&rest[open + 1..open + close]);
            if !selectors.trim_start().starts_with('@') {
                for sel in selectors.split(',').filter_map(SvgSelector::parse) {
                    self.rules.push((sel, decls.clone()));
                }
            }
            rest = rest[open + close + 1..].to_string();
        }
    }

    fn matching_declarations(&self, node: &XmlNode) -> impl Iterator<Item = (&str, &str)> {
        self.rules
            .iter()
            .filter(|(sel, _)| sel.matches(node))
            .flat_map(|(_, decls)| decls.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }

    fn lookup(&self, reference: &str) -> Option<&'a XmlNode> {
        let r = reference.trim();
        let id = r
            .strip_prefix("url(")
            .and_then(|s| s.strip_suffix(')'))
            .unwrap_or(r)
            .trim()
            .trim_matches(['"', '\''])
            .trim_start_matches('#');
        self.ids.get(id).copied()
    }
}

fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Elements that only define resources and never paint where they stand.
fn is_non_rendering(tag: &str) -> bool {
    matches!(
        tag,
        "defs" | "style" | "script" | "title" | "desc" | "metadata" | "clippath" | "mask"
            | "lineargradient" | "radialgradient" | "pattern" | "symbol" | "marker" | "filter"
    )
}

const MAX_SVG_DEPTH: usize = 64;

fn render_node(
    node: &XmlNode,
    parent: &SvgPaintState,
    pixmap: &mut Pixmap,
    doc: &SvgDoc,
    vp_w: f32,
    vp_h: f32,
    depth: usize,
) {
    let tag = local_name(&node.tag);
    if depth > MAX_SVG_DEPTH || is_non_rendering(&tag) {
        return;
    }
    let mut state = parent.clone();
    state.hidden = false;
    state.apply_element(node, doc);
    if state.hidden {
        return;
    }
    let stroke_half = if state.stroke.is_some() { state.stroke_width * 0.5 } else { 0.0 };
    if let Some(t) = element_transform(node, doc, vp_w, vp_h, stroke_half, depth) {
        state.transform = state.transform.pre_concat(t);
    }
    if let Some(reference) = node.attr("clip-path")
        && let Some(clip_node) = doc.lookup(reference)
    {
        match build_clip_mask(clip_node, &state, doc, vp_w, vp_h) {
            Some(mask) => state.clip = Some(Rc::new(mask)),
            None => return,
        }
    }

    match tag.as_str() {
        "g" | "a" | "switch" => {
            for child in &node.children {
                render_node(child, &state, pixmap, doc, vp_w, vp_h, depth + 1);
            }
        }
        "svg" => {
            // A nested viewport: x/y offset and its own viewBox mapping.
            let x = node.attr("x").and_then(|s| parse_svg_len_pct(s, vp_w)).unwrap_or(0.0);
            let y = node.attr("y").and_then(|s| parse_svg_len_pct(s, vp_h)).unwrap_or(0.0);
            state.transform = state.transform.pre_translate(x, y);
            let nested_vb = node.attr("viewBox").and_then(parse_view_box);
            let nw = node.attr("width").and_then(|s| parse_svg_len_pct(s, vp_w));
            let nh = node.attr("height").and_then(|s| parse_svg_len_pct(s, vp_h));
            if let (Some((vx, vy, vw, vh)), Some(w), Some(h)) = (nested_vb, nw, nh) {
                let par = node.attr("preserveAspectRatio");
                state.transform = state.transform.pre_concat(view_box_transform_par(vx, vy, vw, vh, w, h, par));
            }
            let child_vw = nested_vb.map(|(_, _, vw, _)| vw.max(1.0)).or(nw).unwrap_or(vp_w);
            let child_vh = nested_vb.map(|(_, _, _, vh)| vh.max(1.0)).or(nh).unwrap_or(vp_h);
            for child in &node.children {
                render_node(child, &state, pixmap, doc, child_vw, child_vh, depth + 1);
            }
        }
        "use" => {
            let href = node.attr("href").or_else(|| node.attr("xlink:href"));
            let Some(target) = href.and_then(|h| doc.lookup(h)) else { return };
            let x = node.attr("x").and_then(|s| parse_svg_len_pct(s, vp_w)).unwrap_or(0.0);
            let y = node.attr("y").and_then(|s| parse_svg_len_pct(s, vp_h)).unwrap_or(0.0);
            state.transform = state.transform.pre_translate(x, y);
            if target.tag.eq_ignore_ascii_case("symbol") {
                // A symbol is an inline viewport sized by the <use>.
                let mut inner = state.clone();
                inner.apply_element(target, doc);
                let mut sym_vw = vp_w;
                let mut sym_vh = vp_h;
                if let Some((vx, vy, vw, vh)) = target.attr("viewBox").and_then(parse_view_box) {
                    let w = node.attr("width").and_then(|s| parse_svg_len_pct(s, vp_w)).unwrap_or(vw);
                    let h = node.attr("height").and_then(|s| parse_svg_len_pct(s, vp_h)).unwrap_or(vh);
                    let par = target.attr("preserveAspectRatio");
                    inner.transform = inner.transform.pre_concat(view_box_transform_par(vx, vy, vw, vh, w, h, par));
                    sym_vw = vw.max(1.0);
                    sym_vh = vh.max(1.0);
                }
                for child in &target.children {
                    render_node(child, &inner, pixmap, doc, sym_vw, sym_vh, depth + 1);
                }
            } else {
                render_node(target, &state, pixmap, doc, vp_w, vp_h, depth + 1);
            }
        }
        "text" => {
            let mut pen = TextPen::default();
            let mut runs = Vec::new();
            lay_out_text(node, &state, doc, vp_w, vp_h, &mut pen, &mut runs, depth);
            paint_text_runs(&runs, pixmap, doc);
        }
        _ => {
            if let Some(path) = shape_path(node, &tag, vp_w, vp_h) {
                paint_svg_path(&path, &state, pixmap, doc);
            }
        }
    }
}

/// Where the next character of an SVG `<text>` goes, in user units.
#[derive(Debug, Default, Clone, Copy)]
struct TextPen {
    x: f32,
    y: f32,
}

/// One piece of an SVG `<text>`: glyph outlines placed in user units, in the style of the
/// element that holds the characters.
struct TextRunPath {
    path: Path,
    state: SvgPaintState,
    /// Index of the text chunk (a run of text that starts at an absolute `x`), which
    /// `text-anchor` moves as one.
    chunk: usize,
    /// The pen's x range across this run, for the chunk's width.
    x0: f32,
    x1: f32,
    anchor: u8,
}

/// The first number of an SVG coordinate list (`x="10 20 30"` places only the first
/// character here), in user units.
fn first_coord(v: &str, font_size: f32, vp: f32) -> Option<f32> {
    let first = v.split(|c: char| c.is_ascii_whitespace() || c == ',').find(|t| !t.is_empty())?;
    if let Some(p) = first.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|p| p * vp / 100.0);
    }
    parse_text_len(first, font_size)
}

/// A length for text: `em` and `ex` count in the font size at hand.
fn parse_text_len(v: &str, font_size: f32) -> Option<f32> {
    let t = v.trim();
    if let Some(n) = t.strip_suffix("em").filter(|n| !n.ends_with('r')) {
        return n.trim().parse::<f32>().ok().map(|n| n * font_size);
    }
    if let Some(n) = t.strip_suffix("ex") {
        return n.trim().parse::<f32>().ok().map(|n| n * font_size * 0.5);
    }
    parse_svg_len(t)
}

/// Lays out an SVG `<text>` or `<tspan>` and its character data in document order.
#[allow(clippy::too_many_arguments)]
fn lay_out_text(
    node: &XmlNode,
    state: &SvgPaintState,
    doc: &SvgDoc,
    vp_w: f32,
    vp_h: f32,
    pen: &mut TextPen,
    runs: &mut Vec<TextRunPath>,
    depth: usize,
) {
    let fs = state.font.size;
    let mut new_chunk = false;
    if let Some(x) = node.attr("x").and_then(|v| first_coord(v, fs, vp_w)) {
        pen.x = x;
        new_chunk = true;
    }
    if let Some(y) = node.attr("y").and_then(|v| first_coord(v, fs, vp_h)) {
        pen.y = y;
    }
    if let Some(dx) = node.attr("dx").and_then(|v| first_coord(v, fs, vp_w)) {
        pen.x += dx;
    }
    if let Some(dy) = node.attr("dy").and_then(|v| first_coord(v, fs, vp_h)) {
        pen.y += dy;
    }
    let mut chunk = runs.last().map_or(0, |r| r.chunk + usize::from(new_chunk));
    for child in &node.children {
        if child.tag == "#text" {
            let text = collapse_svg_space(&child.text);
            if text.is_empty() {
                continue;
            }
            let font = &state.font;
            let resolved = nirvana_font::resolve_font(&font.families, font.weight, font.italic);
            let tp = nirvana_font::text_path(&resolved, &text, font.size, font.letter_spacing);
            let shift = match font.baseline {
                SvgBaseline::Alphabetic => 0.0,
                SvgBaseline::Middle => (tp.ascent - tp.descent) * 0.5,
                SvgBaseline::Hanging => tp.ascent * 0.8,
                SvgBaseline::TextTop => tp.ascent,
                SvgBaseline::TextBottom => -tp.descent,
            };
            let x0 = pen.x;
            if let Some(path) = tp.path.and_then(|p| p.transform(Transform::from_translate(pen.x, pen.y + shift))) {
                runs.push(TextRunPath { path, state: state.clone(), chunk, x0, x1: x0 + tp.advance, anchor: state.font.anchor });
            } else if let Some(last) = runs.last_mut().filter(|r| r.chunk == chunk) {
                // Spaces draw nothing but still widen their chunk.
                last.x1 = x0 + tp.advance;
            }
            pen.x += tp.advance;
            continue;
        }
        let tag = local_name(&child.tag);
        if depth + 1 > MAX_SVG_DEPTH || !matches!(tag.as_str(), "tspan" | "a" | "textpath") {
            continue;
        }
        let mut inner = state.clone();
        inner.apply_element(child, doc);
        if inner.hidden {
            continue;
        }
        let before = runs.len();
        lay_out_text(child, &inner, doc, vp_w, vp_h, pen, runs, depth + 1);
        if let Some(last) = runs[before..].last() {
            chunk = last.chunk;
        }
    }
}

/// White space in SVG text (`xml:space="default"`): line breaks go, tabs become spaces
/// and runs of spaces become one.
fn collapse_svg_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        match c {
            '\n' | '\r' => {}
            c if c.is_whitespace() => space = true,
            c => {
                if space && !out.is_empty() {
                    out.push(' ');
                }
                space = false;
                out.push(c);
            }
        }
    }
    if space && !out.is_empty() {
        out.push(' ');
    }
    if s.starts_with([' ', '\t']) && !out.is_empty() {
        out.insert(0, ' ');
    }
    out
}

/// Paints laid-out text runs, moving each chunk by its `text-anchor` first.
fn paint_text_runs(runs: &[TextRunPath], pixmap: &mut Pixmap, doc: &SvgDoc) {
    let mut i = 0;
    while i < runs.len() {
        let chunk = runs[i].chunk;
        let end = runs[i..].iter().position(|r| r.chunk != chunk).map_or(runs.len(), |n| i + n);
        let (x0, x1) = runs[i..end].iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), r| (a.min(r.x0), b.max(r.x1)));
        let shift = match runs[i].anchor {
            1 => -(x1 - x0) * 0.5,
            2 => -(x1 - x0),
            _ => 0.0,
        };
        for r in &runs[i..end] {
            let moved;
            let path = if shift != 0.0 {
                match r.path.clone().transform(Transform::from_translate(shift, 0.0)) {
                    Some(p) => {
                        moved = p;
                        &moved
                    }
                    None => continue,
                }
            } else {
                &r.path
            };
            paint_svg_path(path, &r.state, pixmap, doc);
        }
        i = end;
    }
}

/// Maps a viewBox onto a `w`×`h` viewport as `preserveAspectRatio` says: `none`
/// stretches, otherwise `x{Min,Mid,Max}Y{Min,Mid,Max}` aligns with `meet` (fit inside,
/// the default) or `slice` (cover).
fn view_box_transform_par(vx: f32, vy: f32, vw: f32, vh: f32, w: f32, h: f32, par: Option<&str>) -> Transform {
    if vw <= 0.0 || vh <= 0.0 {
        return Transform::identity();
    }
    let mut words = par.unwrap_or("").split_whitespace().filter(|w| *w != "defer");
    let align = words.next().unwrap_or("xMidYMid");
    let slice = words.next() == Some("slice");
    if align == "none" {
        return Transform::from_scale(w / vw, h / vh).pre_translate(-vx, -vy);
    }
    let frac = |part: &str| match part {
        "Min" => 0.0,
        "Max" => 1.0,
        _ => 0.5,
    };
    let (ax, ay) = if align.len() == 8 && align.starts_with('x') && align.as_bytes()[4] == b'Y' {
        (frac(&align[1..4]), frac(&align[5..8]))
    } else {
        (0.5, 0.5)
    };
    let s = if slice { (w / vw).max(h / vh) } else { (w / vw).min(h / vh) };
    let tx = (w - vw * s) * ax;
    let ty = (h - vh * s) * ay;
    Transform::from_translate(tx, ty).pre_scale(s, s).pre_translate(-vx, -vy)
}

/// An element's own transform about its `transform-origin`: the page's CSS transform,
/// else a `transform` declaration in the SVG's own style sheet or `style` attribute,
/// else the `transform` attribute. `None` when there is none.
fn element_transform(node: &XmlNode, doc: &SvgDoc, vp_w: f32, vp_h: f32, stroke_half: f32, depth: usize) -> Option<Transform> {
    let mut css_tf: Option<String> = None;
    let mut css_origin: Option<String> = None;
    let mut css_box: Option<String> = None;
    {
        let mut take = |k: &str, v: &str| {
            let v = v.trim().trim_end_matches("!important").trim().to_ascii_lowercase();
            match k {
                "transform" => css_tf = Some(v),
                "transform-origin" => css_origin = Some(v),
                "transform-box" => css_box = Some(v),
                _ => {}
            }
        };
        for (k, v) in doc.matching_declarations(node) {
            take(k, v);
        }
        if let Some(style) = node.attr("style") {
            for (k, v) in parse_declarations(style) {
                take(&k, &v);
            }
        }
    }
    let page = node.css.as_deref();
    let len = |t: &str| parse_svg_len(t);
    enum Source {
        Ops(Vec<TransformOp>),
        Matrix(Transform),
    }
    let css_ops = css_tf.map(|t| if t == "none" { Some(Vec::new()) } else { Some(fx::parse_transform(&t, &len)).filter(|o| !o.is_empty()) });
    let source = match (page.and_then(|c| c.ops.clone()), css_ops) {
        (Some(ops), _) => Source::Ops(ops),
        (None, Some(Some(ops))) => Source::Ops(ops),
        _ => Source::Matrix(node.attr("transform").and_then(parse_svg_transform)?),
    };
    if let Source::Ops(ops) = &source
        && ops.is_empty()
    {
        return None;
    }
    let origin = page
        .and_then(|c| c.origin)
        .or_else(|| css_origin.as_deref().filter(|o| valid_origin(o)).map(|o| fx::parse_origin(o, &len)))
        .or_else(|| {
            let o = node.attr("transform-origin")?.to_ascii_lowercase();
            valid_origin(&o).then(|| fx::parse_origin(&o, &len))
        })
        .unwrap_or((Length::Px(0.0), Length::Px(0.0)));
    let tbox = match page.map(|c| c.transform_box).filter(|b| *b != 0) {
        Some(b) => b,
        None => match css_box.as_deref().or_else(|| node.attr("transform-box")).map(str::trim) {
            Some("content-box") => 1,
            Some("border-box") => 2,
            Some("fill-box") => 3,
            Some("stroke-box") => 4,
            _ => 5,
        },
    };
    // The reference box: the object's bounding box (fill-box; content-box maps to it),
    // with half the stroke around it (stroke-box; border-box maps to it), or the
    // nearest viewport (view-box), placed at the user-space origin.
    let rbox = match tbox {
        1..=4 => {
            let b = object_bbox(node, doc, vp_w, vp_h, depth + 1).unwrap_or((0.0, 0.0, 0.0, 0.0));
            if tbox == 2 || tbox == 4 {
                (b.0 - stroke_half, b.1 - stroke_half, b.2 + stroke_half * 2.0, b.3 + stroke_half * 2.0)
            } else {
                b
            }
        }
        _ => (0.0, 0.0, vp_w, vp_h),
    };
    let m = match source {
        Source::Matrix(t) => t,
        Source::Ops(ops) => {
            let f = fx::flatten(&fx::compose(&ops, rbox.2, rbox.3));
            Transform::from_row(f[0], f[3], f[1], f[4], f[2], f[5])
        }
    };
    let ox = rbox.0 + fx::resolve(&origin.0, rbox.2);
    let oy = rbox.1 + fx::resolve(&origin.1, rbox.3);
    Some(Transform::from_translate(ox, oy).pre_concat(m).pre_translate(-ox, -oy))
}

/// Whether a `transform-origin` value is valid CSS: one to three parts, keywords on the
/// right axis (`top left` may swap, `top 10px` may not), an optional z length last.
fn valid_origin(v: &str) -> bool {
    let toks: Vec<&str> = v.split_whitespace().collect();
    // SVG presentation attributes take unitless numbers as user units.
    let is_len = |t: &str| match t.strip_suffix('%') {
        Some(p) => p.parse::<f32>().is_ok(),
        None => parse_svg_len(t).is_some(),
    };
    let horiz = |t: &str| matches!(t, "left" | "right");
    let vert = |t: &str| matches!(t, "top" | "bottom");
    let kw = |t: &str| horiz(t) || vert(t) || t == "center";
    let pair_ok = |a: &str, b: &str| -> bool {
        if kw(a) && kw(b) {
            !(horiz(a) && horiz(b)) && !(vert(a) && vert(b))
        } else {
            (horiz(a) || a == "center" || is_len(a)) && (vert(b) || b == "center" || is_len(b))
        }
    };
    match toks.as_slice() {
        [a] => kw(a) || is_len(a),
        [a, b] => pair_ok(a, b),
        [a, b, z] => pair_ok(a, b) && is_len(z) && !z.ends_with('%'),
        _ => false,
    }
}

/// The object bounding box `(x, y, w, h)` of an element in its own user space: a
/// shape's geometry, or the union of a group's children (each through its transform).
fn object_bbox(node: &XmlNode, doc: &SvgDoc, vp_w: f32, vp_h: f32, depth: usize) -> Option<(f32, f32, f32, f32)> {
    let tag = local_name(&node.tag);
    if depth > MAX_SVG_DEPTH || is_non_rendering(&tag) {
        return None;
    }
    match tag.as_str() {
        "g" | "a" | "switch" | "svg" => {
            let mut acc: Option<(f32, f32, f32, f32)> = None;
            for child in &node.children {
                let Some(b) = object_bbox(child, doc, vp_w, vp_h, depth + 1) else { continue };
                let b = match element_transform(child, doc, vp_w, vp_h, 0.0, depth + 1) {
                    Some(t) => map_rect(b, t),
                    None => b,
                };
                acc = Some(match acc {
                    None => b,
                    Some(a) => {
                        let (l, t) = (a.0.min(b.0), a.1.min(b.1));
                        let (r, bt) = ((a.0 + a.2).max(b.0 + b.2), (a.1 + a.3).max(b.1 + b.3));
                        (l, t, r - l, bt - t)
                    }
                });
            }
            acc
        }
        "use" => {
            let target = node.attr("href").or_else(|| node.attr("xlink:href")).and_then(|h| doc.lookup(h))?;
            let b = object_bbox(target, doc, vp_w, vp_h, depth + 1)?;
            let x = node.attr("x").and_then(|s| parse_svg_len_pct(s, vp_w)).unwrap_or(0.0);
            let y = node.attr("y").and_then(|s| parse_svg_len_pct(s, vp_h)).unwrap_or(0.0);
            Some((b.0 + x, b.1 + y, b.2, b.3))
        }
        _ => {
            let r = shape_path(node, &tag, vp_w, vp_h)?.bounds();
            Some((r.left(), r.top(), r.width(), r.height()))
        }
    }
}

/// The axis-aligned bounds of a rectangle mapped through `t`.
fn map_rect(r: (f32, f32, f32, f32), t: Transform) -> (f32, f32, f32, f32) {
    let mut pts = [
        TsPoint::from_xy(r.0, r.1),
        TsPoint::from_xy(r.0 + r.2, r.1),
        TsPoint::from_xy(r.0, r.1 + r.3),
        TsPoint::from_xy(r.0 + r.2, r.1 + r.3),
    ];
    t.map_points(&mut pts);
    let (mut l, mut tp, mut rr, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        l = l.min(p.x);
        tp = tp.min(p.y);
        rr = rr.max(p.x);
        b = b.max(p.y);
    }
    (l, tp, rr - l, b - tp)
}

fn shape_path(node: &XmlNode, tag: &str, vp_w: f32, vp_h: f32) -> Option<Path> {
    let len_x = |name: &str| node.attr(name).and_then(|s| parse_svg_len_pct(s, vp_w)).unwrap_or(0.0);
    let len_y = |name: &str| node.attr(name).and_then(|s| parse_svg_len_pct(s, vp_h)).unwrap_or(0.0);
    let diag = ((vp_w * vp_w + vp_h * vp_h) * 0.5).sqrt().max(1.0);
    let len_r = |name: &str| node.attr(name).and_then(|s| parse_svg_len_pct(s, diag)).unwrap_or(0.0);
    match tag {
        "path" => node.attr("d").and_then(build_svg_path),
        "rect" => {
            let rx = node.attr("rx").and_then(|s| parse_svg_len_pct(s, vp_w));
            let ry = node.attr("ry").and_then(|s| parse_svg_len_pct(s, vp_h));
            build_rect_path(len_x("x"), len_y("y"), len_x("width"), len_y("height"), rx.or(ry).unwrap_or(0.0))
        }
        "circle" => build_ellipse_path(len_x("cx"), len_y("cy"), len_r("r"), len_r("r")),
        "ellipse" => build_ellipse_path(len_x("cx"), len_y("cy"), len_x("rx"), len_y("ry")),
        "line" => build_line_path(len_x("x1"), len_y("y1"), len_x("x2"), len_y("y2")),
        "polygon" => node.attr("points").and_then(|p| build_poly_path(p, true)),
        "polyline" => node.attr("points").and_then(|p| build_poly_path(p, false)),
        _ => None,
    }
}

/// Rasterizes a `<clipPath>` into a coverage mask in device space, intersected with
/// any clip already in effect.
fn build_clip_mask(clip: &XmlNode, state: &SvgPaintState, doc: &SvgDoc, vp_w: f32, vp_h: f32) -> Option<Mask> {
    let mut mask = Mask::new(doc.width, doc.height)?;
    let mut base = state.transform;
    if let Some(t) = clip.attr("transform").and_then(parse_svg_transform) {
        base = base.pre_concat(t);
    }
    let mut any = false;
    for child in &clip.children {
        let tag = child.tag.to_ascii_lowercase();
        let mut ts = base;
        if let Some(t) = child.attr("transform").and_then(parse_svg_transform) {
            ts = ts.pre_concat(t);
        }
        let target = if tag == "use" {
            child
                .attr("href")
                .or_else(|| child.attr("xlink:href"))
                .and_then(|h| doc.lookup(h))
        } else {
            Some(child)
        };
        let Some(target) = target else { continue };
        let ttag = target.tag.to_ascii_lowercase();
        if let Some(path) = shape_path(target, &ttag, vp_w, vp_h) {
            let rule = match target.attr("clip-rule") {
                Some(r) if r.trim() == "evenodd" => FillRule::EvenOdd,
                _ => FillRule::Winding,
            };
            mask.fill_path(&path, rule, true, ts);
            any = true;
        }
    }
    if !any {
        // An empty clip path clips everything away.
        return None;
    }
    if let Some(outer) = &state.clip {
        for (m, o) in mask.data_mut().iter_mut().zip(outer.data()) {
            *m = ((*m as u16 * *o as u16) / 255) as u8;
        }
    }
    Some(mask)
}

fn paint_svg_path(path: &Path, state: &SvgPaintState, pixmap: &mut Pixmap, doc: &SvgDoc) {
    let mask = state.clip.as_deref();
    if let Some(fill) = &state.fill {
        let rule = if state.even_odd { FillRule::EvenOdd } else { FillRule::Winding };
        with_paint(fill, state.opacity * state.fill_opacity, path, state, doc, |paint| {
            pixmap.fill_path(path, &paint, rule, state.transform, mask);
        });
    }
    if let Some(stroke) = &state.stroke
        && state.stroke_width > 0.0
    {
        let stroke_style = Stroke {
            width: state.stroke_width,
            line_cap: state.line_cap,
            line_join: state.line_join,
            miter_limit: state.miter_limit,
            dash: if state.dash.is_empty() {
                None
            } else {
                tiny_skia::StrokeDash::new(state.dash.clone(), state.dash_offset)
            },
        };
        with_paint(stroke, state.opacity * state.stroke_opacity, path, state, doc, |paint| {
            pixmap.stroke_path(path, &paint, &stroke_style, state.transform, mask);
        });
    }
}

/// Builds the paint for a fill or stroke and hands it to `draw`: a colour, a gradient,
/// or a `<pattern>` tile repeated across the shape.
fn with_paint(spec: &SvgPaint, opacity: f32, path: &Path, state: &SvgPaintState, doc: &SvgDoc, draw: impl FnOnce(Paint<'_>)) {
    if let SvgPaint::Url(id, fallback) = spec
        && let Some(node) = doc.lookup(id)
        && local_name(&node.tag) == "pattern"
    {
        match pattern_tile(node, path, state, doc) {
            Some(PatternTile::Tile(tile, ts)) => {
                let shader =
                    tiny_skia::Pattern::new(tile.as_ref(), SpreadMode::Repeat, FilterQuality::Bilinear, opacity.clamp(0.0, 1.0), ts);
                draw(Paint { shader, anti_alias: true, ..Paint::default() });
            }
            Some(PatternTile::Empty) => {}
            None => {
                if let Some(mut p) = fallback.and_then(|c| make_paint(&SvgPaint::Color(c), opacity, path, doc)) {
                    p.anti_alias = true;
                    draw(p);
                }
            }
        }
        return;
    }
    if let Some(mut p) = make_paint(spec, opacity, path, doc) {
        p.anti_alias = true;
        draw(p);
    }
}

enum PatternTile {
    /// The tile and the map from its pixels to the shape's user space.
    Tile(Pixmap, Transform),
    /// A zero-sized tile: the shape is not painted.
    Empty,
}

thread_local! {
    static PATTERN_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Renders one tile of a `<pattern>` (following `href` templates) for `path`.
fn pattern_tile(pat: &XmlNode, path: &Path, state: &SvgPaintState, doc: &SvgDoc) -> Option<PatternTile> {
    if PATTERN_DEPTH.with(|d| d.get()) >= 3 {
        return None;
    }
    let attr = |name: &str| gradient_attr(pat, name, doc);
    let bbox = path.bounds();
    let obb_units = attr("patternUnits").map(str::trim) != Some("userSpaceOnUse");
    let coord = |name: &str, basis: f32, offset: f32| -> f32 {
        let Some(v) = attr(name).map(str::trim) else { return 0.0 };
        if obb_units {
            let f = match v.strip_suffix('%') {
                Some(p) => p.trim().parse::<f32>().ok().map(|n| n / 100.0),
                None => v.parse::<f32>().ok(),
            };
            offset + f.unwrap_or(0.0) * basis
        } else {
            parse_svg_len_pct(v, doc.width as f32).unwrap_or(0.0)
        }
    };
    let x = coord("x", bbox.width(), bbox.left());
    let y = coord("y", bbox.height(), bbox.top());
    let w = coord("width", bbox.width(), 0.0);
    let h = coord("height", bbox.height(), 0.0);
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return Some(PatternTile::Empty);
    }
    let pattern_ts = attr("patternTransform").and_then(parse_svg_transform).unwrap_or_default();
    // Draw the tile at the resolution it lands on the screen.
    let total = state.transform.pre_concat(pattern_ts);
    let sx = (total.sx * total.sx + total.ky * total.ky).sqrt().max(0.01);
    let sy = (total.kx * total.kx + total.sy * total.sy).sqrt().max(0.01);
    let pw = (w * sx).ceil().clamp(1.0, 2048.0);
    let ph = (h * sy).ceil().clamp(1.0, 2048.0);
    let (px_x, px_y) = (pw / w, ph / h);
    let mut tile = Pixmap::new(pw as u32, ph as u32)?;
    let mut content = Transform::from_scale(px_x, px_y);
    let (mut vp_w, mut vp_h) = (w, h);
    if let Some((vx, vy, vw, vh)) = attr("viewBox").and_then(parse_view_box) {
        content = content.pre_concat(view_box_transform_par(vx, vy, vw, vh, w, h, attr("preserveAspectRatio")));
        vp_w = vw;
        vp_h = vh;
    } else if attr("patternContentUnits").map(str::trim) == Some("objectBoundingBox") {
        content = content.pre_scale(bbox.width(), bbox.height());
    }
    // The children of the first pattern in the template chain that has any.
    let mut source = pat;
    for _ in 0..8 {
        if source.children.iter().any(|c| !is_non_rendering(&local_name(&c.tag))) {
            break;
        }
        match source.attr("href").or_else(|| source.attr("xlink:href")).and_then(|h| doc.lookup(h)) {
            Some(next) => source = next,
            None => break,
        }
    }
    let mut st = SvgPaintState::root(state.current_color, content);
    st.apply_element(pat, doc);
    PATTERN_DEPTH.with(|d| d.set(d.get() + 1));
    for child in &source.children {
        render_node(child, &st, &mut tile, doc, vp_w, vp_h, 1);
    }
    PATTERN_DEPTH.with(|d| d.set(d.get() - 1));
    let ts = pattern_ts.pre_translate(x, y).pre_scale(1.0 / px_x, 1.0 / px_y);
    Some(PatternTile::Tile(tile, ts))
}

fn make_paint(paint: &SvgPaint, opacity: f32, path: &Path, doc: &SvgDoc) -> Option<Paint<'static>> {
    let opacity = opacity.clamp(0.0, 1.0);
    let solid = |c: Rgba| -> Option<Paint<'static>> {
        let a = (c.a as f32 / 255.0) * opacity;
        if a <= 0.001 {
            return None;
        }
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(c.r, c.g, c.b, (a * 255.0).round() as u8));
        Some(p)
    };
    match paint {
        SvgPaint::Color(c) => solid(*c),
        SvgPaint::Url(id, fallback) => match doc.lookup(id).and_then(|g| gradient_shader(g, opacity, path, doc)) {
            Some(shader) => Some(Paint { shader, ..Paint::default() }),
            None => fallback.and_then(solid),
        },
    }
}

/// Resolves a gradient attribute, following `href` templates (Inkscape stores the
/// stops on one gradient and the geometry on another that references it).
fn gradient_attr<'a>(g: &'a XmlNode, name: &str, doc: &SvgDoc<'a>) -> Option<&'a str> {
    let mut cur = g;
    for _ in 0..8 {
        if let Some(v) = cur.attr(name) {
            return Some(v);
        }
        cur = cur.attr("href").or_else(|| cur.attr("xlink:href")).and_then(|h| doc.lookup(h))?;
    }
    None
}

fn gradient_stops<'a>(g: &'a XmlNode, opacity: f32, doc: &SvgDoc<'a>) -> Vec<GradientStop> {
    let mut cur = g;
    for _ in 0..8 {
        let stops: Vec<GradientStop> = cur
            .children
            .iter()
            .filter(|c| c.tag.eq_ignore_ascii_case("stop"))
            .map(|stop| {
                let mut props: Vec<(String, String)> =
                    stop.attrs.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                props.extend(doc.matching_declarations(stop).map(|(k, v)| (k.to_string(), v.to_string())));
                if let Some(style) = stop.attr("style") {
                    props.extend(parse_declarations(style));
                }
                let get = |n: &str| props.iter().rev().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
                let offset = get("offset")
                    .and_then(|o| match o.trim().strip_suffix('%') {
                        Some(p) => p.trim().parse::<f32>().ok().map(|v| v / 100.0),
                        None => o.trim().parse::<f32>().ok(),
                    })
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                let color = match get("stop-color").and_then(|c| parse_svg_paint(c, Rgba::new(0, 0, 0, 255))) {
                    Some(SvgPaint::Color(c)) => c,
                    _ => Rgba::new(0, 0, 0, 255),
                };
                let a = (color.a as f32 / 255.0)
                    * get("stop-opacity").and_then(parse_opacity).unwrap_or(1.0)
                    * opacity;
                GradientStop::new(offset, Color::from_rgba8(color.r, color.g, color.b, (a * 255.0).round() as u8))
            })
            .collect();
        if !stops.is_empty() {
            return stops;
        }
        match cur.attr("href").or_else(|| cur.attr("xlink:href")).and_then(|h| doc.lookup(h)) {
            Some(next) => cur = next,
            None => break,
        }
    }
    Vec::new()
}

fn gradient_shader(g: &XmlNode, opacity: f32, path: &Path, doc: &SvgDoc) -> Option<Shader<'static>> {
    let tag = g.tag.to_ascii_lowercase();
    let mut stops = gradient_stops(g, opacity, doc);
    match stops.len() {
        0 => return None,
        1 => {
            // A single stop paints a solid colour.
            let s = stops[0];
            stops.push(s);
        }
        _ => {}
    }
    let user_space = gradient_attr(g, "gradientUnits", doc).is_some_and(|u| u.trim() == "userSpaceOnUse");
    let bounds = path.bounds();
    // In objectBoundingBox units, 0..1 spans the shape's bounding box.
    let units = if user_space {
        Transform::identity()
    } else {
        Transform::from_row(bounds.width(), 0.0, 0.0, bounds.height(), bounds.left(), bounds.top())
    };
    let gradient_ts = gradient_attr(g, "gradientTransform", doc)
        .and_then(parse_svg_transform)
        .unwrap_or_default();
    let ts = units.pre_concat(gradient_ts);
    let coord = |name: &str, default: f32| -> f32 {
        gradient_attr(g, name, doc)
            .and_then(|v| {
                let v = v.trim();
                match v.strip_suffix('%') {
                    Some(p) => p.trim().parse::<f32>().ok().map(|n| n / 100.0),
                    None => parse_svg_len(v),
                }
            })
            .unwrap_or(default)
    };
    let spread = match gradient_attr(g, "spreadMethod", doc).map(str::trim) {
        Some("reflect") => SpreadMode::Reflect,
        Some("repeat") => SpreadMode::Repeat,
        _ => SpreadMode::Pad,
    };
    if tag.ends_with("lineargradient") {
        let (x1, y1, x2, y2) = (coord("x1", 0.0), coord("y1", 0.0), coord("x2", 1.0), coord("y2", 0.0));
        LinearGradient::new(TsPoint::from_xy(x1, y1), TsPoint::from_xy(x2, y2), stops, spread, ts)
    } else if tag.ends_with("radialgradient") {
        let (cx, cy, r) = (coord("cx", 0.5), coord("cy", 0.5), coord("r", 0.5));
        let (fx, fy) = (coord("fx", cx), coord("fy", cy));
        RadialGradient::new(TsPoint::from_xy(fx, fy), 0.0, TsPoint::from_xy(cx, cy), r.max(0.0001), stops, spread, ts)
    } else {
        None
    }
}

/// Builds an [`XmlNode`] tree from an inline `<svg>` DOM subtree, so inline and
/// standalone SVG share one renderer.
fn xml_from_dom(
    dom: &DomTree,
    id: NodeId,
    depth: usize,
    paint: SvgPaintLookup<'_>,
    xform: SvgTransformLookup<'_>,
) -> Option<XmlNode> {
    if depth > MAX_SVG_DEPTH || dom.node_type(id) != Some(NodeType::Element) {
        return None;
    }
    let node = dom.get_node(id)?;
    let nirvana_dom::node::NodeData::Element(ref el) = node.data else { return None };
    let mut out = XmlNode {
        tag: el.tag_name.clone(),
        attrs: el.attributes.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        children: Vec::new(),
        text: String::new(),
        css: None,
    };
    if depth == 0 {
        // The outer <svg> is a CSS box whose transform the page paints; only the font
        // it inherits from the page carries inside.
        for (name, v) in xform(id).decls.into_iter().filter(|(n, _)| n.starts_with("font-")) {
            if !out.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case(&name)) {
                out.attrs.push((name, v));
            }
        }
    } else {
        let mut css = xform(id);
        for (name, v) in std::mem::take(&mut css.decls) {
            out.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
            out.attrs.push((name, v));
        }
        if css != SvgCssProps::default() {
            out.css = Some(Box::new(css));
        }
    }
    let (fill, stroke, stop_color) = paint(id);
    for (name, v) in [("fill", fill), ("stroke", stroke), ("stop-color", stop_color)] {
        if let Some(v) = v {
            out.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
            out.attrs.push((name.to_string(), v));
        }
    }
    let holds_text = matches!(local_name(&out.tag).as_str(), "text" | "tspan" | "textpath" | "a");
    for child in dom.children(id) {
        match dom.get_node(child).map(|n| &n.data) {
            Some(nirvana_dom::node::NodeData::Text(t)) => {
                out.text.push_str(t);
                if holds_text {
                    out.children.push(XmlNode::text_node(t));
                }
            }
            _ => {
                if let Some(c) = xml_from_dom(dom, child, depth + 1, paint, xform) {
                    out.children.push(c);
                }
            }
        }
    }
    Some(out)
}

// --- Geometry Builders ---

fn build_rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pb = PathBuilder::new();
    let r = rx.min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.1 {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
        pb.close();
    } else {
        let k = 0.5522848 * r;
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.close();
    }
    pb.finish()
}

fn build_ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<Path> {
    if rx <= 0.0 || ry <= 0.0 {
        return None;
    }
    let kx = 0.5522848 * rx;
    let ky = 0.5522848 * ry;
    let mut pb = PathBuilder::new();
    pb.move_to(cx, cy - ry);
    pb.cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry);
    pb.close();
    pb.finish()
}

fn build_line_path(x1: f32, y1: f32, x2: f32, y2: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x1, y1);
    pb.line_to(x2, y2);
    pb.finish()
}

fn build_poly_path(points: &str, close: bool) -> Option<Path> {
    let nums = parse_number_list(points);
    if nums.len() < 4 {
        return None;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(nums[0], nums[1]);
    for pair in nums[2..].as_chunks::<2>().0 {
        pb.line_to(pair[0], pair[1]);
    }
    if close {
        pb.close();
    }
    pb.finish()
}

/// Parses SVG `<path d="...">` data supporting M, L, H, V, C, S, Q, T, A, and Z (absolute & relative).
pub fn build_svg_path(d: &str) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let bytes = d.as_bytes();
    let mut i = 0usize;
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut sx = 0.0f32;
    let mut sy = 0.0f32;
    let mut last_ctrl_x = 0.0f32;
    let mut last_ctrl_y = 0.0f32;
    let mut last_cmd = b' ';
    let mut cur_cmd = b' ';

    let skip_ws_comma = |idx: &mut usize| {
        while *idx < bytes.len()
            && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',')
        {
            *idx += 1;
        }
    };

    let read_num = |idx: &mut usize| -> Option<f32> {
        skip_ws_comma(idx);
        if *idx >= bytes.len() {
            return None;
        }
        let start = *idx;
        if bytes[*idx] == b'+' || bytes[*idx] == b'-' {
            *idx += 1;
        }
        let mut seen_dot = false;
        let mut seen_exp = false;
        let mut has_digit = false;
        while *idx < bytes.len() {
            let b = bytes[*idx];
            if b.is_ascii_digit() {
                has_digit = true;
                *idx += 1;
            } else if b == b'.' && !seen_dot && !seen_exp {
                seen_dot = true;
                *idx += 1;
            } else if (b == b'e' || b == b'E') && !seen_exp && has_digit {
                seen_exp = true;
                *idx += 1;
                if *idx < bytes.len() && (bytes[*idx] == b'+' || bytes[*idx] == b'-') {
                    *idx += 1;
                }
            } else {
                break;
            }
        }
        if !has_digit {
            *idx = start;
            return None;
        }
        std::str::from_utf8(&bytes[start..*idx])
            .ok()
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
    };

    let read_flag = |idx: &mut usize| -> Option<bool> {
        skip_ws_comma(idx);
        if *idx < bytes.len() && (bytes[*idx] == b'0' || bytes[*idx] == b'1') {
            let v = bytes[*idx] == b'1';
            *idx += 1;
            Some(v)
        } else {
            None
        }
    };

    while i < bytes.len() {
        skip_ws_comma(&mut i);
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        if b.is_ascii_alphabetic() {
            cur_cmd = b;
            i += 1;
            if cur_cmd == b'z' || cur_cmd == b'Z' {
                pb.close();
                cx = sx;
                cy = sy;
                last_cmd = cur_cmd;
                continue;
            }
        } else if cur_cmd == b' ' {
            i += 1;
            continue;
        }

        let rel = cur_cmd.is_ascii_lowercase();
        match cur_cmd.to_ascii_uppercase() {
            b'M' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                sx = cx;
                sy = cy;
                pb.move_to(cx, cy);
                // Subsequent coordinate pairs after M/m are treated as L/l
                cur_cmd = if rel { b'l' } else { b'L' };
                last_cmd = b'M';
            }
            b'L' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                cy = if rel { cy + y } else { y };
                pb.line_to(cx, cy);
                last_cmd = b'L';
            }
            b'H' => {
                let Some(x) = read_num(&mut i) else {
                    break;
                };
                cx = if rel { cx + x } else { x };
                pb.line_to(cx, cy);
                last_cmd = b'H';
            }
            b'V' => {
                let Some(y) = read_num(&mut i) else {
                    break;
                };
                cy = if rel { cy + y } else { y };
                pb.line_to(cx, cy);
                last_cmd = b'V';
            }
            b'C' => {
                let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let ax1 = if rel { cx + x1 } else { x1 };
                let ay1 = if rel { cy + y1 } else { y1 };
                let ax2 = if rel { cx + x2 } else { x2 };
                let ay2 = if rel { cy + y2 } else { y2 };
                let ax = if rel { cx + x } else { x };
                let ay = if rel { cy + y } else { y };
                pb.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_ctrl_x = ax2;
                last_ctrl_y = ay2;
                cx = ax;
                cy = ay;
                last_cmd = b'C';
            }
            b'S' => {
                let (Some(x2), Some(y2), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let (ax1, ay1) = if last_cmd == b'C' || last_cmd == b'S' {
                    (2.0 * cx - last_ctrl_x, 2.0 * cy - last_ctrl_y)
                } else {
                    (cx, cy)
                };
                let ax2 = if rel { cx + x2 } else { x2 };
                let ay2 = if rel { cy + y2 } else { y2 };
                let ax = if rel { cx + x } else { x };
                let ay = if rel { cy + y } else { y };
                pb.cubic_to(ax1, ay1, ax2, ay2, ax, ay);
                last_ctrl_x = ax2;
                last_ctrl_y = ay2;
                cx = ax;
                cy = ay;
                last_cmd = b'S';
            }
            b'Q' => {
                let (Some(x1), Some(y1), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let ax1 = if rel { cx + x1 } else { x1 };
                let ay1 = if rel { cy + y1 } else { y1 };
                let ax = if rel { cx + x } else { x };
                let ay = if rel { cy + y } else { y };
                pb.quad_to(ax1, ay1, ax, ay);
                last_ctrl_x = ax1;
                last_ctrl_y = ay1;
                cx = ax;
                cy = ay;
                last_cmd = b'Q';
            }
            b'T' => {
                let (Some(x), Some(y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                let (ax1, ay1) = if last_cmd == b'Q' || last_cmd == b'T' {
                    (2.0 * cx - last_ctrl_x, 2.0 * cy - last_ctrl_y)
                } else {
                    (cx, cy)
                };
                let ax = if rel { cx + x } else { x };
                let ay = if rel { cy + y } else { y };
                pb.quad_to(ax1, ay1, ax, ay);
                last_ctrl_x = ax1;
                last_ctrl_y = ay1;
                cx = ax;
                cy = ay;
                last_cmd = b'T';
            }
            b'A' => {
                let (Some(rx), Some(ry), Some(rot), Some(large), Some(sweep), Some(x), Some(y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_flag(&mut i),
                    read_flag(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                let ax = if rel { cx + x } else { x };
                let ay = if rel { cy + y } else { y };
                arc_to_cubic(&mut pb, cx, cy, rx, ry, rot, large, sweep, ax, ay);
                cx = ax;
                cy = ay;
                last_cmd = b'A';
            }
            _ => {
                i += 1;
            }
        }
    }
    pb.finish()
}

#[allow(clippy::too_many_arguments)]
fn arc_to_cubic(
    pb: &mut PathBuilder,
    x0: f32,
    y0: f32,
    rx_in: f32,
    ry_in: f32,
    angle_deg: f32,
    large_arc: bool,
    sweep: bool,
    x: f32,
    y: f32,
) {
    if (x0 - x).abs() < 1e-4 && (y0 - y).abs() < 1e-4 {
        return;
    }
    let mut rx = rx_in.abs();
    let mut ry = ry_in.abs();
    if rx < 1e-4 || ry < 1e-4 {
        pb.line_to(x, y);
        return;
    }
    let phi = angle_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx2 = (x0 - x) * 0.5;
    let dy2 = (y0 - y) * 0.5;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let lambda = x1p2 / rx2 + y1p2 / ry2;
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-6);
    let factor = (num / den).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 };
    let cxp = factor * ((rx * y1p) / ry);
    let cyp = factor * (-(ry * x1p) / rx);

    let cx = cos_p * cxp - sin_p * cyp + (x0 + x) * 0.5;
    let cy = sin_p * cxp + cos_p * cyp + (y0 + y) * 0.5;

    let vec_angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt().max(1e-6);
        let a = (dot / len).clamp(-1.0, 1.0).acos();
        if ux * vy - uy * vx < 0.0 { -a } else { a }
    };

    let theta1 = vec_angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dtheta = vec_angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f32::consts::TAU;
    }

    let segs = (dtheta.abs() / (std::f32::consts::FRAC_PI_2 + 0.01)).ceil().max(1.0) as usize;
    let seg_angle = dtheta / segs as f32;
    let t = (4.0 / 3.0) * (seg_angle * 0.25).tan();

    let mut cur_t = theta1;
    for _ in 0..segs {
        let next_t = cur_t + seg_angle;
        let (s1, c1) = cur_t.sin_cos();
        let (s2, c2) = next_t.sin_cos();

        let p1x = c1 - t * s1;
        let p1y = s1 + t * c1;
        let p2x = c2 + t * s2;
        let p2y = s2 - t * c2;

        let map_pt = |px: f32, py: f32| -> (f32, f32) {
            let ex = rx * px;
            let ey = ry * py;
            (cos_p * ex - sin_p * ey + cx, sin_p * ex + cos_p * ey + cy)
        };
        let (c1x, c1y) = map_pt(p1x, p1y);
        let (c2x, c2y) = map_pt(p2x, p2y);
        let (ex, ey) = map_pt(c2, s2);
        pb.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
        cur_t = next_t;
    }
}

// --- Attribute & XML Helpers ---

#[derive(Debug, Clone)]
struct XmlNode {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    /// Character data directly inside the element (used for `<style>`).
    text: String,
    /// The page cascade's transform properties (inline SVG only).
    css: Option<Box<SvgCssProps>>,
}

impl XmlNode {
    /// Character data inside SVG text, kept in order among the child elements.
    fn text_node(t: &str) -> Self {
        XmlNode { tag: "#text".to_string(), attrs: Vec::new(), children: Vec::new(), text: t.to_string(), css: None }
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_svg_xml(input: &str) -> Vec<XmlNode> {
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut roots: Vec<XmlNode> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            let end = input[i..].find('<').map_or(bytes.len(), |e| i + e);
            if let Some(parent) = stack.last_mut() {
                let t = decode_xml_entities(&input[i..end]);
                parent.text.push_str(&t);
                if matches!(local_name(&parent.tag).as_str(), "text" | "tspan" | "textpath" | "a") {
                    parent.children.push(XmlNode::text_node(&t));
                }
            }
            i = end;
            continue;
        }
        if input[i..].starts_with("<![CDATA[") {
            let start = i + 9;
            let end = input[start..].find("]]>").map_or(bytes.len(), |e| start + e);
            if let Some(parent) = stack.last_mut() {
                parent.text.push_str(&input[start..end]);
            }
            i = (end + 3).min(bytes.len());
            continue;
        }
        if input[i..].starts_with("<!--") {
            if let Some(end) = input[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        if input[i..].starts_with("<?") || input[i..].starts_with("<!") {
            if let Some(end) = input[i..].find('>') {
                i += end + 1;
                continue;
            }
            break;
        }
        let Some(gt_rel) = input[i..].find('>') else {
            break;
        };
        let tag_body = input[i + 1..i + gt_rel].trim();
        i += gt_rel + 1;

        if let Some(close_name) = tag_body.strip_prefix('/') {
            let close_name = close_name.trim();
            if let Some(node) = stack.pop()
                && node.tag.eq_ignore_ascii_case(close_name)
            {
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    roots.push(node);
                }
            }
            continue;
        }

        let self_closing = tag_body.ends_with('/');
        let clean = if self_closing {
            tag_body[..tag_body.len() - 1].trim()
        } else {
            tag_body
        };
        let mut parts = clean.splitn(2, char::is_whitespace);
        let tag_name = parts.next().unwrap_or("").trim().to_string();
        if tag_name.is_empty() {
            continue;
        }
        let attrs = parts.next().map(parse_xml_attrs).unwrap_or_default();
        let node = XmlNode {
            tag: tag_name,
            attrs,
            children: Vec::new(),
            text: String::new(),
            css: None,
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(node);
            } else {
                roots.push(node);
            }
        } else {
            stack.push(node);
        }
    }
    while let Some(node) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent.children.push(node);
        } else {
            roots.push(node);
        }
    }
    roots
}

fn decode_xml_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_xml_attrs(s: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = s[name_start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let v_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let val = &s[v_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                if !name.is_empty() {
                    attrs.push((name.to_string(), decode_xml_entities(val)));
                }
            } else {
                let v_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if !name.is_empty() {
                    attrs.push((name.to_string(), s[v_start..i].to_string()));
                }
            }
        }
    }
    attrs
}

fn parse_view_box(s: &str) -> Option<(f32, f32, f32, f32)> {
    let nums = parse_number_list(s);
    if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

fn parse_number_list(s: &str) -> Vec<f32> {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f32>().ok().filter(|v| v.is_finite()))
        .collect()
}

/// Parses an SVG `transform` attribute (SVG syntax: plain numbers, no units, functions
/// separated by whitespace and/or one comma). Any error makes the whole list invalid,
/// so `None` (no transform), as browsers do.
fn parse_svg_transform(s: &str) -> Option<Transform> {
    let mut tx = Transform::identity();
    let mut any = false;
    let mut rest = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim_end_matches(|c: char| c.is_ascii_whitespace());
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        let close = open + rest[open..].find(')')?;
        let a = parse_svg_number_args(&rest[open + 1..close])?;
        let t = match (name, a.len()) {
            ("translate", 1) => Transform::from_translate(a[0], 0.0),
            ("translate", 2) => Transform::from_translate(a[0], a[1]),
            ("scale", 1) => Transform::from_scale(a[0], a[0]),
            ("scale", 2) => Transform::from_scale(a[0], a[1]),
            ("rotate", 1) => Transform::from_rotate(a[0]),
            ("rotate", 3) => Transform::from_rotate_at(a[0], a[1], a[2]),
            ("skewX", 1) => Transform::from_row(1.0, 0.0, a[0].to_radians().tan(), 1.0, 0.0, 0.0),
            ("skewY", 1) => Transform::from_row(1.0, a[0].to_radians().tan(), 0.0, 1.0, 0.0, 0.0),
            ("matrix", 6) => Transform::from_row(a[0], a[1], a[2], a[3], a[4], a[5]),
            _ => return None,
        };
        tx = tx.pre_concat(t);
        any = true;
        rest = rest[close + 1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        if let Some(r) = rest.strip_prefix(',') {
            rest = r.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if rest.is_empty() {
                return None;
            }
        }
    }
    (any && tx.is_finite()).then_some(tx)
}

/// The numbers inside an SVG transform function: separated by whitespace and/or one
/// comma (`1-2` is two numbers). `None` on a unit, a stray comma or anything else.
fn parse_svg_number_args(s: &str) -> Option<Vec<f32>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    skip_ws(&mut i);
    while i < b.len() {
        let start = i;
        if b[i] == b'+' || b[i] == b'-' {
            i += 1;
        }
        let mut digits = 0;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i < b.len() && b[i] == b'.' {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            return None;
        }
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            let mut j = i + 1;
            if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        let v: f32 = s[start..i].parse().ok().filter(|v: &f32| v.is_finite())?;
        out.push(v);
        skip_ws(&mut i);
        if i < b.len() && b[i] == b',' {
            i += 1;
            skip_ws(&mut i);
            if i >= b.len() {
                return None;
            }
        } else if i < b.len() && !(b[i] == b'+' || b[i] == b'-' || b[i] == b'.' || b[i].is_ascii_digit()) {
            return None;
        }
    }
    Some(out)
}

/// Resolves an SVG length against `basis` when specified as a percentage (`100%` -> `basis`).
fn parse_svg_len_pct(s: &str, basis: f32) -> Option<f32> {
    let t = s.trim();
    if let Some(pct) = t.strip_suffix('%') {
        return pct
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|p| (p * 0.01) * basis);
    }
    parse_svg_len(t)
}

/// Parses an SVG length in user units. Absolute units use the CSS 96dpi ratios;
/// percentages resolve elsewhere and return `None` here.
fn parse_svg_len(s: &str) -> Option<f32> {
    let t = s.trim();
    const UNITS: [(&str, f32); 9] = [
        ("px", 1.0),
        ("rem", 16.0),
        ("em", 16.0),
        ("ex", 8.0),
        ("mm", 96.0 / 25.4),
        ("cm", 96.0 / 2.54),
        ("in", 96.0),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
    ];
    if t.ends_with('%') {
        return None;
    }
    for (suffix, factor) in UNITS {
        if let Some(num) = t.strip_suffix(suffix) {
            return num.trim().parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v * factor);
        }
    }
    t.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// Reads a plain colour from the root `<svg>` element's `style="background[-color]: …"`.
fn root_style_background(root: &XmlNode) -> Option<Rgba> {
    let style = root.attr("style")?;
    let mut found = None;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        let k = k.trim().to_ascii_lowercase();
        if k == "background" || k == "background-color" {
            let v = v.trim().trim_end_matches("!important").trim();
            found = parse_css_color(v);
        }
    }
    found.filter(|c| c.a > 0)
}

/// Parses a `fill`/`stroke` value. `None` means "no paint".
fn parse_svg_paint(s: &str, current_color: Rgba) -> Option<SvgPaint> {
    let t = s.trim();
    let low = t.to_ascii_lowercase();
    if low.is_empty() || low == "none" || low == "transparent" {
        return None;
    }
    if low.starts_with("url(") {
        let close = t.find(')')?;
        let id = t[4..close].trim().trim_matches(['"', '\'']).to_string();
        let fallback = t[close + 1..].trim();
        let fallback = if fallback.is_empty() {
            None
        } else {
            match parse_svg_paint(fallback, current_color) {
                Some(SvgPaint::Color(c)) => Some(c),
                _ => None,
            }
        };
        return Some(SvgPaint::Url(id, fallback));
    }
    if low == "currentcolor" {
        return Some(SvgPaint::Color(current_color));
    }
    if low.starts_with("var(") && t.ends_with(')') {
        let inner = &t[4..t.len() - 1];
        if let Some((_, fb)) = inner.split_once(',') {
            return parse_svg_paint(fb, current_color);
        }
        return None;
    }
    parse_css_color(t).map(SvgPaint::Color)
}

/// Parses any CSS colour (hex, rgb/hsl, named, ...) with the engine's CSS parser.
pub(crate) fn parse_css_color(s: &str) -> Option<Rgba> {
    let decls = nirvana_css::parser::parse_inline_declarations(&format!("color: {s}"));
    decls.into_iter().find_map(|d| match d.value {
        nirvana_css::ast::PropertyValue::Color(c) => Some(c),
        _ => None,
    })
}
