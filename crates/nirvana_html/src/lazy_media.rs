//! Lazy-loaded media hydration.
//!
//! Most sites ship `<img>` elements whose `src` is empty or a tiny placeholder and keep the
//! real address in `data-src`, `srcset`, a `<picture>` source or similar, expecting a
//! script to swap it in when the image scrolls into view. When that script doesn't run
//! (or runs only partly), the page shows blank boxes. This pass makes the same swap right
//! after parsing, so the rest of the engine only ever has to read `src`.

use nirvana_dom::{DomTree, NodeId, NodeType};

/// Attributes lazy-loading libraries use for the real image address, most common first.
const LAZY_SRC_ATTRS: &[&str] = &[
    "data-src",
    "data-lazy-src",
    "data-original",
    "data-lazy",
    "data-url",
    "data-hi-res-src",
    "data-echo",
    "data-img-src",
    "lazy-src",
];

/// Attributes holding a lazy `srcset`.
const LAZY_SRCSET_ATTRS: &[&str] = &["data-srcset", "data-lazy-srcset"];

/// Attributes holding a lazy CSS background image.
const LAZY_BG_ATTRS: &[&str] = &["data-bg", "data-background-image", "data-bg-src", "data-background"];

/// Image width (in device pixels) a `w`-descriptor candidate should reach on a phone.
const TARGET_WIDTH_PX: f32 = 800.0;

/// Rewrites lazy image markup in place so `src` (and `poster`, `background-image`) hold
/// the real addresses. Returns how many elements were changed.
pub fn hydrate_lazy_media(dom: &mut DomTree) -> usize {
    let ids: Vec<NodeId> = dom
        .nodes()
        .filter(|&id| dom.node_type(id) == Some(NodeType::Element))
        .collect();
    let mut changed = 0;
    for id in ids {
        let Some(tag) = dom.tag_name(id).map(|t| t.to_ascii_lowercase()) else {
            continue;
        };
        let did = match tag.as_str() {
            "img" => hydrate_img(dom, id),
            "video" => hydrate_attr(dom, id, "poster", &["data-poster"]),
            "source" => hydrate_attr(dom, id, "srcset", LAZY_SRCSET_ATTRS),
            "div" | "span" | "i" | "a" | "figure" => hydrate_placeholder_element(dom, id),
            _ => false,
        };
        let bg = hydrate_background(dom, id);
        if did || bg {
            changed += 1;
        }
    }
    changed
}

fn attr(dom: &DomTree, id: NodeId, name: &str) -> Option<String> {
    dom.get_attribute(id, name)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `true` when `src` is missing or obviously a stand-in for the real image.
pub fn is_placeholder_src(src: &str) -> bool {
    let s = src.trim();
    if s.is_empty() || s == "#" || s.starts_with("data:") || s.starts_with("about:") {
        return true;
    }
    let path = s.split(['?', '#']).next().unwrap_or(s);
    let file = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let stem = file.split('.').next().unwrap_or(&file);
    let small_ext = file.ends_with(".gif") || file.ends_with(".png") || file.ends_with(".svg");
    small_ext
        && ["blank", "spacer", "placeholder", "pixel", "transparent", "lazy", "loading", "1x1", "grey", "gray", "empty"]
            .iter()
            .any(|w| stem.contains(w))
}

fn first_lazy_src(dom: &DomTree, id: NodeId) -> Option<String> {
    LAZY_SRC_ATTRS
        .iter()
        .find_map(|a| attr(dom, id, a))
        .filter(|s| !is_placeholder_src(s))
}

fn lazy_srcset(dom: &DomTree, id: NodeId) -> Option<String> {
    LAZY_SRCSET_ATTRS.iter().find_map(|a| attr(dom, id, a))
}

fn hydrate_img(dom: &mut DomTree, id: NodeId) -> bool {
    let src = attr(dom, id, "src").unwrap_or_default();
    let mut changed = false;

    // A lazy srcset is the real one.
    if attr(dom, id, "srcset").is_none()
        && let Some(set) = lazy_srcset(dom, id)
    {
        let _ = dom.set_attribute(id, "srcset", &set);
        changed = true;
    }

    if !is_placeholder_src(&src) {
        return changed;
    }

    let chosen = first_lazy_src(dom, id)
        .or_else(|| attr(dom, id, "srcset").and_then(|s| best_srcset_candidate(&s)))
        .or_else(|| picture_source(dom, id));
    if let Some(real) = chosen
        && real != src
    {
        let _ = dom.set_attribute(id, "src", &real);
        changed = true;
    }
    changed
}

/// The best `<source>` of an enclosing `<picture>`, skipping formats the engine can't decode.
fn picture_source(dom: &DomTree, img: NodeId) -> Option<String> {
    let parent = dom.parent(img)?;
    if !dom.tag_name(parent).is_some_and(|t| t.eq_ignore_ascii_case("picture")) {
        return None;
    }
    dom.children(parent).into_iter().find_map(|sib| {
        if !dom.tag_name(sib).is_some_and(|t| t.eq_ignore_ascii_case("source")) {
            return None;
        }
        let ty = attr(dom, sib, "type").unwrap_or_default().to_ascii_lowercase();
        // HEIC is the one image format here that only a platform decoder can draw.
        if ty.contains("heic") || ty.contains("heif") {
            return None;
        }
        attr(dom, sib, "srcset")
            .or_else(|| lazy_srcset(dom, sib))
            .and_then(|s| best_srcset_candidate(&s))
    })
}

fn hydrate_attr(dom: &mut DomTree, id: NodeId, target: &str, sources: &[&str]) -> bool {
    if attr(dom, id, target).is_some_and(|v| !is_placeholder_src(&v)) {
        return false;
    }
    if let Some(v) = sources.iter().find_map(|a| attr(dom, id, a)) {
        let _ = dom.set_attribute(id, target, &v);
        return true;
    }
    false
}

/// Empty wrapper elements that a script would turn into an `<img>` (for example Bing's
/// `<div class="rms_iac" data-src=...>` site icons). Adds the `<img>` the script would add.
fn hydrate_placeholder_element(dom: &mut DomTree, id: NodeId) -> bool {
    let Some(src) = first_lazy_src(dom, id) else {
        return false;
    };
    let has_element_child = dom
        .children(id)
        .into_iter()
        .any(|c| dom.node_type(c) == Some(NodeType::Element));
    if has_element_child {
        return false;
    }
    let class = attr(dom, id, "class").unwrap_or_default().to_ascii_lowercase();
    let looks_like_image = attr(dom, id, "data-alt").is_some()
        || attr(dom, id, "data-class").is_some()
        || (attr(dom, id, "data-width").is_some() && attr(dom, id, "data-height").is_some())
        || ["lazy", "img", "image", "icon", "thumb", "avatar", "logo"]
            .iter()
            .any(|w| class.contains(w));
    if !looks_like_image || !looks_like_image_url(&src) {
        return false;
    }
    let img = dom.create_element("img");
    let _ = dom.set_attribute(img, "src", &src);
    if let Some(alt) = attr(dom, id, "data-alt") {
        let _ = dom.set_attribute(img, "alt", &alt);
    }
    if let Some(w) = attr(dom, id, "data-width") {
        let _ = dom.set_attribute(img, "width", &w);
    }
    if let Some(h) = attr(dom, id, "data-height") {
        let _ = dom.set_attribute(img, "height", &h);
    }
    if let Some(c) = attr(dom, id, "data-class") {
        let _ = dom.set_attribute(img, "class", &c);
    }
    // The wrapper's sizing should apply to the image it holds.
    let _ = dom.set_attribute(img, "style", "display:block;width:100%;height:100%;object-fit:cover");
    dom.append_child(id, img).is_ok()
}

fn looks_like_image_url(src: &str) -> bool {
    let s = src.trim();
    if s.starts_with("javascript:") || s.starts_with('#') {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or(&lower);
    let html_like = path.ends_with(".html") || path.ends_with(".htm") || path.ends_with(".php");
    !html_like
}

fn hydrate_background(dom: &mut DomTree, id: NodeId) -> bool {
    let Some(bg) = LAZY_BG_ATTRS.iter().find_map(|a| attr(dom, id, a)) else {
        return false;
    };
    let style = attr(dom, id, "style").unwrap_or_default();
    if style.to_ascii_lowercase().contains("background-image") && !style.contains("data:") {
        return false;
    }
    // `data-bg` sometimes already holds `url(...)`.
    let value = if bg.trim_start().starts_with("url(") {
        bg.clone()
    } else {
        format!("url(\"{}\")", bg.replace('"', "%22"))
    };
    let sep = if style.trim().is_empty() || style.trim_end().ends_with(';') { "" } else { ";" };
    let _ = dom.set_attribute(id, "style", &format!("{style}{sep}background-image:{value}"));
    true
}

/// Picks the candidate from a `srcset` that fits a phone screen best.
///
/// Width descriptors: the smallest image at least [`TARGET_WIDTH_PX`] wide, otherwise the
/// widest. Density descriptors: `2x` (or the nearest density at or below 3x). URLs that
/// contain commas (common with image CDNs) are kept whole.
pub fn best_srcset_candidate(srcset: &str) -> Option<String> {
    let cands = parse_srcset(srcset);
    if cands.is_empty() {
        return None;
    }
    let widths: Vec<(&str, f32)> = cands
        .iter()
        .filter_map(|(u, d)| d.strip_suffix('w').and_then(|n| n.parse::<f32>().ok()).map(|w| (u.as_str(), w)))
        .collect();
    if !widths.is_empty() {
        let fit = widths
            .iter()
            .filter(|(_, w)| *w >= TARGET_WIDTH_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .or_else(|| widths.iter().max_by(|a, b| a.1.total_cmp(&b.1)));
        return fit.map(|(u, _)| u.to_string());
    }
    let densities: Vec<(&str, f32)> = cands
        .iter()
        .map(|(u, d)| {
            let x = d.strip_suffix('x').and_then(|n| n.parse::<f32>().ok()).unwrap_or(1.0);
            (u.as_str(), x)
        })
        .collect();
    densities
        .iter()
        .filter(|(_, x)| *x <= 3.0)
        .min_by(|a, b| (a.1 - 2.0).abs().total_cmp(&(b.1 - 2.0).abs()))
        .or_else(|| densities.first())
        .map(|(u, _)| u.to_string())
}

/// Splits a `srcset` into `(url, descriptor)` pairs per the HTML candidate grammar.
fn parse_srcset(srcset: &str) -> Vec<(String, String)> {
    let chars: Vec<char> = srcset.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let mut url: String = chars[start..i].iter().collect();
        let mut descriptor = String::new();
        if url.ends_with(',') {
            // No descriptor: the comma ends the candidate.
            while url.ends_with(',') {
                url.pop();
            }
        } else {
            let dstart = i;
            while i < chars.len() && chars[i] != ',' {
                i += 1;
            }
            descriptor = chars[dstart..i].iter().collect::<String>().trim().to_ascii_lowercase();
            // Keep only the first descriptor token (`800w`, `2x`).
            descriptor = descriptor.split_whitespace().next().unwrap_or("").to_string();
        }
        if !url.is_empty() {
            out.push((url, descriptor));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_phone_sized_width_candidate() {
        let s = "a.jpg 320w, b.jpg 640w, c.jpg 1024w, d.jpg 2048w";
        assert_eq!(best_srcset_candidate(s).as_deref(), Some("c.jpg"));
        assert_eq!(best_srcset_candidate("a.jpg 200w, b.jpg 400w").as_deref(), Some("b.jpg"));
    }

    #[test]
    fn picks_2x_density_and_keeps_cdn_commas() {
        assert_eq!(best_srcset_candidate("a.png, b.png 2x, c.png 3x").as_deref(), Some("b.png"));
        let cdn = "https://img.example/w_400,h_300/x.jpg 400w, https://img.example/w_900,h_600/x.jpg 900w";
        assert_eq!(
            best_srcset_candidate(cdn).as_deref(),
            Some("https://img.example/w_900,h_600/x.jpg")
        );
    }

    #[test]
    fn placeholder_detection() {
        assert!(is_placeholder_src(""));
        assert!(is_placeholder_src("data:image/svg+xml;base64,AAAA"));
        assert!(is_placeholder_src("/static/img/blank.gif"));
        assert!(is_placeholder_src("https://cdn.example/lazy-placeholder.png?v=2"));
        assert!(!is_placeholder_src("https://cdn.example/photos/loading-dock.jpg"));
        assert!(!is_placeholder_src("https://cdn.example/photo.jpg"));
    }

    #[test]
    fn hydrates_lazy_img_and_bing_style_icon() {
        let mut dom = crate::parse_html(
            r#"<img id="a" src="data:image/gif;base64,R0lGOD" data-src="/real.jpg">
               <div id="b" class="rms_iac" data-src="//th.bing.com/icon?w=32" data-width="32" data-height="32" data-alt="icon"></div>
               <div id="c" data-bg="/hero.jpg"></div>"#,
        );
        assert_eq!(hydrate_lazy_media(&mut dom), 3);
        let find = |dom: &DomTree, tag: &str, key: &str, val: &str| {
            dom.nodes().find(|&n| {
                dom.tag_name(n).is_some_and(|t| t == tag) && dom.get_attribute(n, key) == Some(val)
            })
        };
        assert!(find(&dom, "img", "src", "/real.jpg").is_some());
        assert!(find(&dom, "img", "src", "//th.bing.com/icon?w=32").is_some());
        let c = find(&dom, "div", "id", "c").unwrap();
        assert!(dom.get_attribute(c, "style").unwrap().contains("background-image:url(\"/hero.jpg\")"));
    }

    #[test]
    fn leaves_real_src_alone() {
        let mut dom = crate::parse_html(r#"<img src="/photo.jpg" data-src="/other.jpg">"#);
        assert_eq!(hydrate_lazy_media(&mut dom), 0);
    }
}
