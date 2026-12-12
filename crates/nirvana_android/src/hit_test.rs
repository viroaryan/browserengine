//! Hit test result information describing the tapped DOM target.

use nirvana_core::arena::Id;
use nirvana_dom::node::{Node, NodeData};
use nirvana_dom::{DomTree, NodeType};

/// Result of a hit-test operation identifying the topmost interactive or structural target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitTestResult {
    /// DOM NodeId of the target element.
    pub node_id: Id<Node>,
    /// Tag name of the element (e.g. "a", "div", "button", "p").
    pub tag: String,
    /// Destination URL if the clicked element or any of its ancestors is an anchor link (`<a>`).
    pub href: Option<String>,
    /// Text content inside the hit element, if any.
    pub text: Option<String>,
}

/// Resolves a DOM node ID returned by the layout hit-test into a high-level `HitTestResult`.
/// Walks ancestor elements to discover enclosing `<a>` tags with `href` attributes.
pub fn resolve_hit_target(dom: &DomTree, hit_node_id: Id<Node>) -> HitTestResult {
    let mut current = Some(hit_node_id);
    let mut primary_element_id = None;
    let mut anchor_node_id = None;

    // Traverse ancestors looking for the containing element and any enclosing <a> anchor
    while let Some(curr_id) = current {
        if dom.node_type(curr_id) == Some(NodeType::Element) {
            if primary_element_id.is_none() {
                primary_element_id = Some(curr_id);
            }
            // A tap on a <video> plays it: report the media address so the app can hand it
            // to the platform player (the engine draws only the poster frame).
            if dom
                .tag_name(curr_id)
                .is_some_and(|t| t.eq_ignore_ascii_case("video"))
                && let Some(src) = media_source_of(dom, curr_id)
            {
                return HitTestResult {
                    node_id: curr_id,
                    tag: "video".to_string(),
                    href: Some(src),
                    text: Some(media_info(dom, curr_id, "video")),
                };
            }
            // A tap on a video embed (YouTube/Vimeo/Spotify iframe, or a `lite-youtube`
            // facade) opens the video's own page, or the site's app.
            if let Some(embed) = embed_of(dom, curr_id) {
                return HitTestResult {
                    node_id: curr_id,
                    tag: "embed".to_string(),
                    href: Some(embed.watch_url.clone()),
                    text: Some(embed_info(dom, curr_id, &embed)),
                };
            }
            // A tap on an `<audio controls>` bar plays it the same way.
            if dom
                .tag_name(curr_id)
                .is_some_and(|t| t.eq_ignore_ascii_case("audio"))
                && dom.get_attribute(curr_id, "controls").is_some()
                && let Some(src) = media_source_of(dom, curr_id)
            {
                return HitTestResult {
                    node_id: curr_id,
                    tag: "audio".to_string(),
                    href: Some(src),
                    text: Some(media_info(dom, curr_id, "audio")),
                };
            }
            if dom
                .tag_name(curr_id)
                .map(|t| t.eq_ignore_ascii_case("a"))
                .unwrap_or(false)
            {
                anchor_node_id = Some(curr_id);
                break;
            }
        }
        current = dom.parent(curr_id);
    }

    if let Some(anchor_id) = anchor_node_id {
        let href = dom.get_attribute(anchor_id, "href").map(String::from);
        let text_content = collect_element_text(dom, anchor_id);
        let text = if text_content.is_empty() {
            None
        } else {
            Some(text_content)
        };
        HitTestResult {
            node_id: anchor_id,
            tag: "a".to_string(),
            href,
            text,
        }
    } else if let Some(elem_id) = primary_element_id {
        // Custom HTML5 players (YouTube, Vimeo, Video.js, JWPlayer, Plyr) place play-button
        // or controls overlays as siblings of `<video>` inside a wrapper container. If the user
        // tapped a non-link overlay inside a player container, resolve the sibling `<video>`.
        if let Some((video_id, src)) = find_nearby_video(dom, elem_id) {
            return HitTestResult {
                node_id: video_id,
                tag: "video".to_string(),
                href: Some(src),
                text: Some(media_info(dom, video_id, "video")),
            };
        }
        let tag = dom.tag_name(elem_id).unwrap_or("div").to_string();
        let href = dom.get_attribute(elem_id, "href").map(String::from);
        let text_content = collect_element_text(dom, elem_id);
        let text = if text_content.is_empty() {
            None
        } else {
            Some(text_content)
        };
        HitTestResult {
            node_id: elem_id,
            tag,
            href,
            text,
        }
    } else {
        HitTestResult {
            node_id: hit_node_id,
            tag: "div".to_string(),
            href: None,
            text: None,
        }
    }
}

/// The playable address of a `<video>` (or `<audio>`): its `src`, else the first `<source>`
/// whose type the player handles (MP4, WebM, MKV, Ogg, TS, HLS, DASH), else the first
/// `<source>` with a `src`.
///
/// A video fed by Media Source Extensions (its `src` is a `blob:` URL and the page's
/// `MediaSource` marked it with `data-nirvana-mse`) is reported as `mse:<id>`: the app
/// plays the engine's MSE store for that id.
pub fn video_source(dom: &DomTree, video: Id<Node>) -> Option<String> {
    media_source_of(dom, video)
}

/// Address of the media behind a `<video>` or `<audio>` element.
pub fn media_source_of(dom: &DomTree, video: Id<Node>) -> Option<String> {
    if let Some(id) = dom.get_attribute(video, "data-nirvana-mse").and_then(|v| v.trim().parse::<u64>().ok()) {
        return Some(format!("mse:{id}"));
    }
    let attr = |id, name| {
        // `blob:` addresses stay: the player materializes them through the page's blob
        // store (`__nirvanaBlobFor`) before playing.
        dom.get_attribute(id, name)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    if let Some(src) = attr(video, "src")
        .or_else(|| attr(video, "data-src"))
        .or_else(|| attr(video, "data-hls"))
        .or_else(|| attr(video, "data-mp4"))
        .or_else(|| attr(video, "data-video-url"))
    {
        return Some(src);
    }
    let sources: Vec<_> = dom
        .children(video)
        .into_iter()
        .filter(|&c| dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("source")))
        .collect();
    let playable = |id| {
        let ty = dom.get_attribute(id, "type").unwrap_or("").to_ascii_lowercase();
        ty.is_empty()
            || [
                "mp4", "webm", "mpegurl", "m3u8", "3gpp", "dash", "mpd", "matroska", "ogg",
                "mp2t", "quicktime", "flv", "mpeg", "aac", "flac", "wav", "ms-sstr",
            ]
            .iter()
            .any(|k| ty.contains(k))
    };
    sources
        .iter()
        .find(|&&s| playable(s))
        .or(sources.first())
        .and_then(|&s| attr(s, "src").or_else(|| attr(s, "data-src")))
}

/// Finds a playable `<video>` element sharing an immediate player wrapper (up to 2 ancestor
/// levels) with a tapped overlay element (e.g., custom play button or poster cover).
fn find_nearby_video(dom: &DomTree, start: Id<Node>) -> Option<(Id<Node>, String)> {
    // Skip interactive form controls so tapping an input/select never steals focus for a video.
    if let Some(tag) = dom.tag_name(start)
        && matches!(
            tag.to_ascii_lowercase().as_str(),
            "input" | "textarea" | "select" | "option" | "a" | "body" | "html"
        )
    {
        return None;
    }
    let mut container = dom.parent(start);
    for _ in 0..2 {
        let Some(cid) = container else { break };
        if dom
            .tag_name(cid)
            .is_some_and(|t| t.eq_ignore_ascii_case("body") || t.eq_ignore_ascii_case("html") || t.eq_ignore_ascii_case("main"))
        {
            break;
        }
        // Check direct children and grandchildren of `cid` for a `<video>` with a playable source.
        for child in dom.children(cid) {
            if dom.tag_name(child).is_some_and(|t| t.eq_ignore_ascii_case("video"))
                && let Some(src) = media_source_of(dom, child)
            {
                return Some((child, src));
            }
            for grand in dom.children(child) {
                if dom.tag_name(grand).is_some_and(|t| t.eq_ignore_ascii_case("video"))
                    && let Some(src) = media_source_of(dom, grand)
                {
                    return Some((grand, src));
                }
            }
        }
        container = dom.parent(cid);
    }
    None
}

fn collect_element_text(dom: &DomTree, node_id: Id<Node>) -> String {
    let mut text = String::new();
    if let Some(node) = dom.get_node(node_id) {
        match &node.data {
            NodeData::Text(t) => text.push_str(t.trim()),
            NodeData::Element(_) => {
                for child in dom.children(node_id) {
                    let child_text = collect_element_text(dom, child);
                    if !child_text.is_empty() {
                        if !text.is_empty() {
                            text.push(' ');
                        }
                        text.push_str(&child_text);
                    }
                }
            }
            _ => {}
        }
    }
    text
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// What the player needs beyond the address, as JSON: the kind of element (video or
/// audio), the poster, a title, and the `<track>` text tracks
/// (`{"tag":..,"poster":..,"title":..,"tracks":[{"src","lang","label","kind","default"}]}`).
pub fn media_info(dom: &DomTree, video: Id<Node>, tag: &str) -> String {
    let get = |id, name| dom.get_attribute(id, name).map(str::trim).filter(|s| !s.is_empty());
    let mut out = String::from("{");
    let mut first = true;
    let mut field = |out: &mut String, k: &str, v: &str| {
        if !first {
            out.push(',');
        }
        first = false;
        json_str(out, k);
        out.push(':');
        json_str(out, v);
    };
    field(&mut out, "tag", tag);
    if let Some(p) = get(video, "poster") {
        field(&mut out, "poster", p);
    }
    if let Some(t) = get(video, "title").or_else(|| get(video, "aria-label")) {
        field(&mut out, "title", t);
    }
    let mut sources = Vec::new();
    if let Some(src) = get(video, "src")
        .or_else(|| get(video, "data-src"))
        .or_else(|| get(video, "data-hls"))
        .or_else(|| get(video, "data-mp4"))
    {
        let mut s = String::from("{\"src\":");
        json_str(&mut s, src);
        s.push_str(",\"type\":\"\"}");
        sources.push(s);
    }
    for c in dom.children(video) {
        if !dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("source")) {
            continue;
        }
        let Some(src) = get(c, "src").or_else(|| get(c, "data-src")) else { continue };
        let mut s = String::from("{\"src\":");
        json_str(&mut s, src);
        s.push_str(",\"type\":");
        json_str(&mut s, get(c, "type").unwrap_or(""));
        s.push('}');
        sources.push(s);
    }
    let mut tracks = Vec::new();
    for c in dom.children(video) {
        if !dom.tag_name(c).is_some_and(|t| t.eq_ignore_ascii_case("track")) {
            continue;
        }
        let kind = get(c, "kind").unwrap_or("subtitles").to_ascii_lowercase();
        if kind != "subtitles" && kind != "captions" {
            continue;
        }
        let Some(src) = get(c, "src") else { continue };
        let mut t = String::from("{");
        t.push_str("\"src\":");
        json_str(&mut t, src);
        t.push_str(",\"lang\":");
        json_str(&mut t, get(c, "srclang").unwrap_or(""));
        t.push_str(",\"label\":");
        json_str(&mut t, get(c, "label").unwrap_or(""));
        t.push_str(",\"kind\":");
        json_str(&mut t, &kind);
        t.push_str(if dom.get_attribute(c, "default").is_some() { ",\"default\":true}" } else { ",\"default\":false}" });
        tracks.push(t);
    }
    if !first {
        out.push(',');
    }
    out.push_str("\"sources\":[");
    out.push_str(&sources.join(","));
    out.push_str("],\"tracks\":[");
    out.push_str(&tracks.join(","));
    out.push_str("]}");
    out
}

/// The video embed an element stands for: an `<iframe>` player of a known site, or a
/// `<lite-youtube videoid>` / `<lite-vimeo videoid>` click-to-load facade.
pub fn embed_of(dom: &DomTree, id: Id<Node>) -> Option<nirvana_core::media_embed::MediaEmbed> {
    let tag = dom.tag_name(id)?.to_ascii_lowercase();
    match tag.as_str() {
        "iframe" => ["src", "data-src", "data-lazy-src"]
            .iter()
            .filter_map(|a| dom.get_attribute(id, a))
            .find_map(nirvana_core::media_embed::media_embed),
        "lite-youtube" | "lite-vimeo" => {
            let vid = dom.get_attribute(id, "videoid")?.trim();
            let src = if tag == "lite-youtube" {
                let mut src = format!("https://www.youtube.com/embed/{vid}");
                if let Some(p) = dom.get_attribute(id, "params") {
                    src.push('?');
                    src.push_str(p.trim());
                }
                src
            } else {
                format!("https://player.vimeo.com/video/{vid}")
            };
            nirvana_core::media_embed::media_embed(&src)
        }
        _ => None,
    }
}

/// `{"tag":"embed","provider":..,"audio":..,"title":..,"thumbnail":..}`
pub fn embed_info(dom: &DomTree, id: Id<Node>, embed: &nirvana_core::media_embed::MediaEmbed) -> String {
    let mut out = String::from("{\"tag\":\"embed\",\"provider\":");
    json_str(&mut out, embed.provider);
    out.push_str(if embed.audio { ",\"audio\":true" } else { ",\"audio\":false" });
    if let Some(t) = dom.get_attribute(id, "title").map(str::trim).filter(|t| !t.is_empty()) {
        out.push_str(",\"title\":");
        json_str(&mut out, t);
    }
    if let Some(t) = &embed.thumbnail_url {
        out.push_str(",\"thumbnail\":");
        json_str(&mut out, t);
    }
    out.push('}');
    out
}
