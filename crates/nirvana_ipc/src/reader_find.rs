//! Reader Mode Article Extractor & Unicode-Aware Find-in-Page Engine.
//!
//! Both subsystems operate directly on [`nirvana_dom::DomTree`] with zero
//! external dependencies and `#![forbid(unsafe_code)]`:
//! - [`ReaderModeExtractor`]: Readability-style DOM tree scoring with positive
//!   and negative structural/class/id signals, link-density weighting, sibling
//!   promotion, safe semantic HTML sanitization, plain-text extraction,
//!   byline/title/excerpt metadata extraction, and reading-time estimation.
//! - [`FindInPageEngine`]: Unicode-aware case-insensitive, match-case,
//!   whole-word, wildcard (`*`, `?`, `\`), and cross-node inline text search
//!   across `DomTree` text nodes, returning ordered [`FindMatch`] spans with
//!   exact `NodeId` byte offsets, contextual snippets, and active-match cycling
//!   with wrap-around and DOM-version staleness tracking.

use std::collections::{HashMap, HashSet};

use nirvana_dom::{DomTree, ElementData, NodeData, NodeId, NodeType};

use crate::protocol::FindMatchSummary;

// ============================================================================
// Reader Mode Extractor
// ============================================================================

/// Configuration parameters for [`ReaderModeExtractor`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderConfig {
    /// Minimum extracted text characters required for a valid article (default 140).
    pub min_char_threshold: usize,
    /// Reading speed used for reading-time estimation (default 225 words/minute).
    pub words_per_minute: u32,
    /// Include sanitized `<img>` tags in reader HTML output.
    pub keep_images: bool,
    /// Include sanitized `<a>` hyperlinks in reader HTML output.
    pub keep_links: bool,
    /// Include semantic `<table>` subtrees in reader HTML output.
    pub keep_tables: bool,
    /// Minimum fraction of the top candidate's score required to include adjacent siblings.
    pub sibling_score_ratio: f64,
    /// Maximum length (in chars) of an automatically generated excerpt.
    pub max_excerpt_chars: usize,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            min_char_threshold: 140,
            words_per_minute: 225,
            keep_images: true,
            keep_links: true,
            keep_tables: true,
            sibling_score_ratio: 0.20,
            max_excerpt_chars: 220,
        }
    }
}

/// Estimated reading time for an extracted article.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingTimeEstimate {
    pub word_count: usize,
    pub char_count: usize,
    pub minutes: u32,
    pub seconds: u32,
    pub label: String,
}

impl ReadingTimeEstimate {
    /// Computes reading time from plain text at `words_per_minute` (clamped >= 60).
    pub fn from_text(text: &str, words_per_minute: u32) -> Self {
        let wpm = words_per_minute.max(60) as f64;
        let word_count = count_words_unicode(text);
        let char_count = text.chars().filter(|c| !c.is_whitespace()).count();
        let total_seconds = if word_count == 0 {
            0u32
        } else {
            ((word_count as f64 / wpm) * 60.0).ceil() as u32
        };
        let minutes = total_seconds / 60;
        let seconds = total_seconds % 60;
        let display_mins = if total_seconds == 0 {
            0
        } else {
            total_seconds.div_ceil(60)
        };
        let label = if display_mins <= 1 {
            "1 min read".to_string()
        } else {
            format!("{} min read", display_mins)
        };
        Self {
            word_count,
            char_count,
            minutes,
            seconds,
            label,
        }
    }
}

/// An image discovered inside the extracted article content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderImage {
    pub src: String,
    pub alt: String,
    pub caption: Option<String>,
}

/// Complete Reader Mode extraction output.
#[derive(Debug, Clone, PartialEq)]
pub struct ReaderDocument {
    pub title: String,
    pub byline: Option<String>,
    pub site_name: Option<String>,
    pub published_time: Option<String>,
    pub excerpt: Option<String>,
    pub content_html: String,
    pub text_content: String,
    pub reading_time: ReadingTimeEstimate,
    pub paragraph_count: usize,
    pub images: Vec<ReaderImage>,
    pub source_root_node: NodeId,
    pub confidence_score: f64,
}

/// Readability-style DOM article extractor.
#[derive(Debug, Clone)]
pub struct ReaderModeExtractor {
    config: ReaderConfig,
}

impl Default for ReaderModeExtractor {
    fn default() -> Self {
        Self::new(ReaderConfig::default())
    }
}

impl ReaderModeExtractor {
    pub fn new(config: ReaderConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> ReaderConfig {
        self.config
    }

    /// Fast heuristic pre-check indicating whether `dom` is likely to yield a
    /// worthwhile Reader Mode article without performing full HTML serialization.
    pub fn is_probably_readerable(&self, dom: &DomTree) -> bool {
        let mut score = 0.0f64;
        for id in dom.nodes() {
            let Some(tag) = dom.tag_name(id) else {
                continue;
            };
            if !matches!(tag, "p" | "pre" | "article" | "blockquote") {
                continue;
            }
            if is_hidden_or_non_content_ancestor(dom, id) {
                continue;
            }
            let text_len = collect_visible_text_len(dom, id);
            if text_len < 120 {
                continue;
            }
            score += ((text_len - 120) as f64).sqrt();
            if score > 20.0 {
                return true;
            }
        }
        false
    }

    /// Extracts a clean, readable [`ReaderDocument`] from `dom`, or returns `None`
    /// if the document lacks sufficient article-like text content.
    pub fn extract(&self, dom: &DomTree) -> Option<ReaderDocument> {
        let meta = extract_document_metadata(dom);

        // 1. Collect and score candidate container nodes via Readability propagation.
        let mut scores: HashMap<NodeId, f64> = HashMap::new();
        let mut visited_candidates: HashSet<NodeId> = HashSet::new();

        let body_or_root = find_first_element_by_tag(dom, dom.root_id(), "body")
            .unwrap_or_else(|| dom.root_id());

        score_subtree_paragraphs(dom, body_or_root, &mut scores, &mut visited_candidates);

        // 2. Apply link-density scaling to every scored container.
        let mut best_node: Option<NodeId> = None;
        let mut best_score = f64::NEG_INFINITY;

        for (&node_id, raw_score) in scores.iter_mut() {
            let link_density = compute_link_density(dom, node_id);
            let final_score = *raw_score * (1.0 - link_density.min(0.95));
            *raw_score = final_score;
            if final_score > best_score {
                best_score = final_score;
                best_node = Some(node_id);
            }
        }

        let top_node = best_node?;

        // 3. Gather the winning node plus high-scoring adjacent siblings (if top_node is not body).
        let mut selected_nodes = vec![top_node];
        if top_node != body_or_root
            && let Some(parent_id) = dom.parent(top_node)
        {
            let sibling_threshold = (best_score * self.config.sibling_score_ratio).max(10.0);
            let top_class = dom.get_attribute(top_node, "class").unwrap_or("");
            let mut ordered = Vec::new();
            for sib in dom.children(parent_id) {
                if sib == top_node {
                    ordered.push(sib);
                    continue;
                }
                if dom.node_type(sib) != Some(NodeType::Element) {
                    continue;
                }
                if is_excluded_node(dom, sib) {
                    continue;
                }
                let mut sib_score = scores.get(&sib).copied().unwrap_or(0.0);
                if !top_class.is_empty()
                    && dom.get_attribute(sib, "class").unwrap_or("") == top_class
                {
                    sib_score += best_score * 0.2;
                }
                let is_long_p = dom.tag_name(sib) == Some("p")
                    && collect_visible_text_len(dom, sib) >= 80
                    && compute_link_density(dom, sib) < 0.25;
                if sib_score >= sibling_threshold || is_long_p {
                    ordered.push(sib);
                }
            }
            if !ordered.is_empty() {
                selected_nodes = ordered;
            }
        }

        // 4. Serialize clean reader HTML, plain text, paragraph count, and images.
        let mut html_out = String::with_capacity(2048);
        let mut text_out = String::with_capacity(2048);
        let mut images = Vec::new();
        let mut paragraph_count = 0usize;

        html_out.push_str("<article class=\"nirvana-reader-content\">");
        for &node_id in &selected_nodes {
            serialize_reader_node(
                dom,
                node_id,
                &self.config,
                &mut html_out,
                &mut text_out,
                &mut images,
                &mut paragraph_count,
            );
        }
        html_out.push_str("</article>");

        let normalized_text = normalize_article_text(&text_out);
        if normalized_text.chars().count() < self.config.min_char_threshold {
            return None;
        }

        let title = meta
            .title
            .or_else(|| find_heading_in_nodes(dom, &selected_nodes))
            .unwrap_or_else(|| "Untitled Article".to_string());

        let excerpt = meta
            .description
            .or_else(|| build_excerpt(&normalized_text, self.config.max_excerpt_chars));

        let reading_time =
            ReadingTimeEstimate::from_text(&normalized_text, self.config.words_per_minute);

        Some(ReaderDocument {
            title,
            byline: meta.byline,
            site_name: meta.site_name,
            published_time: meta.published_time,
            excerpt,
            content_html: html_out,
            text_content: normalized_text,
            reading_time,
            paragraph_count,
            images,
            source_root_node: top_node,
            confidence_score: best_score.max(0.0),
        })
    }
}

// ----------------------------------------------------------------------------
// Reader Mode Scoring & Metadata Helpers
// ----------------------------------------------------------------------------

#[derive(Default)]
struct ExtractedMetadata {
    title: Option<String>,
    byline: Option<String>,
    site_name: Option<String>,
    published_time: Option<String>,
    description: Option<String>,
}

const POSITIVE_TOKENS: &[&str] = &[
    "article",
    "body",
    "content",
    "entry",
    "hentry",
    "h-entry",
    "main",
    "page",
    "post",
    "text",
    "blog",
    "story",
    "prose",
    "markdown",
    "rich-text",
];

const NEGATIVE_TOKENS: &[&str] = &[
    "banner",
    "combx",
    "comment",
    "comments",
    "community",
    "disqus",
    "extra",
    "foot",
    "footer",
    "header",
    "menu",
    "meta",
    "nav",
    "navbar",
    "navigation",
    "outbrain",
    "pager",
    "pagination",
    "popup",
    "promo",
    "related",
    "remark",
    "share",
    "social",
    "shoutbox",
    "sidebar",
    "skyscraper",
    "sponsor",
    "sponsored",
    "ad",
    "ads",
    "advert",
    "advertisement",
    "cookie",
    "newsletter",
    "modal",
    "breadcrumb",
    "breadcrumbs",
    "toolbar",
    "widget",
];

fn extract_document_metadata(dom: &DomTree) -> ExtractedMetadata {
    let mut meta = ExtractedMetadata::default();
    let mut html_title: Option<String> = None;
    let mut og_title: Option<String> = None;
    let mut h1_title: Option<String> = None;

    for id in dom.nodes() {
        let Some(node) = dom.get_node(id) else {
            continue;
        };
        let NodeData::Element(ref el) = node.data else {
            continue;
        };
        match el.tag_name.as_str() {
            "title" => {
                let txt = normalize_whitespace(&collect_plain_text(dom, id));
                if !txt.is_empty() && html_title.is_none() {
                    html_title = Some(strip_title_site_suffix(&txt));
                }
            }
            "h1" => {
                if h1_title.is_none() && !is_hidden_or_non_content_ancestor(dom, id) {
                    let txt = normalize_whitespace(&collect_plain_text(dom, id));
                    if txt.len() >= 4 {
                        h1_title = Some(txt);
                    }
                }
            }
            "meta" => {
                let name = el
                    .get_attribute("property")
                    .or_else(|| el.get_attribute("name"))
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let content = el.get_attribute("content").unwrap_or("").trim();
                if content.is_empty() {
                    continue;
                }
                match name.as_str() {
                    "og:title" | "twitter:title" => {
                        if og_title.is_none() {
                            og_title = Some(content.to_string());
                        }
                    }
                    "author" | "article:author" | "dc.creator" => {
                        if meta.byline.is_none() {
                            meta.byline = Some(content.to_string());
                        }
                    }
                    "og:site_name" => {
                        if meta.site_name.is_none() {
                            meta.site_name = Some(content.to_string());
                        }
                    }
                    "article:published_time" | "date" | "pubdate" | "dc.date" => {
                        if meta.published_time.is_none() {
                            meta.published_time = Some(content.to_string());
                        }
                    }
                    "description" | "og:description" | "twitter:description"
                        if meta.description.is_none() =>
                    {
                        meta.description = Some(content.to_string());
                    }
                    _ => {}
                }
            }
            "time" => {
                if meta.published_time.is_none()
                    && let Some(dt) = el.get_attribute("datetime")
                    && !dt.trim().is_empty()
                {
                    meta.published_time = Some(dt.trim().to_string());
                }
            }
            _ => {
                if meta.byline.is_none() && looks_like_byline(el) {
                    let txt = normalize_whitespace(&collect_plain_text(dom, id));
                    if !txt.is_empty() && txt.len() <= 120 {
                        meta.byline = Some(txt);
                    }
                }
            }
        }
    }

    meta.title = og_title.or(h1_title).or(html_title);
    meta
}

fn looks_like_byline(el: &ElementData) -> bool {
    if el
        .get_attribute("rel")
        .is_some_and(|r| r.eq_ignore_ascii_case("author"))
    {
        return true;
    }
    if el
        .get_attribute("itemprop")
        .is_some_and(|p| p.eq_ignore_ascii_case("author"))
    {
        return true;
    }
    let class_id = format!(
        "{} {}",
        el.get_attribute("class").unwrap_or(""),
        el.get_attribute("id").unwrap_or("")
    )
    .to_ascii_lowercase();
    class_id.contains("byline") || class_id.contains("author")
}

fn strip_title_site_suffix(raw: &str) -> String {
    for sep in [" | ", " — ", " – ", " - ", " :: "] {
        if let Some((left, _right)) = raw.rsplit_once(sep)
            && left.trim().len() >= 10
        {
            return left.trim().to_string();
        }
    }
    raw.to_string()
}

fn find_first_element_by_tag(dom: &DomTree, root: NodeId, tag: &str) -> Option<NodeId> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if dom.tag_name(id) == Some(tag) {
            return Some(id);
        }
        let children = dom.children(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn is_excluded_node(dom: &DomTree, id: NodeId) -> bool {
    let Some(node) = dom.get_node(id) else {
        return true;
    };
    let NodeData::Element(ref el) = node.data else {
        return false;
    };
    if matches!(
        el.tag_name.as_str(),
        "script"
            | "style"
            | "noscript"
            | "template"
            | "svg"
            | "iframe"
            | "canvas"
            | "nav"
            | "footer"
            | "aside"
            | "form"
            | "button"
            | "input"
            | "select"
            | "textarea"
            | "dialog"
    ) {
        return true;
    }
    if el.get_attribute("hidden").is_some()
        || el
            .get_attribute("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if let Some(style) = el.get_attribute("style") {
        let compact: String = style
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        if compact.contains("display:none") || compact.contains("visibility:hidden") {
            return true;
        }
    }
    false
}

fn is_hidden_or_non_content_ancestor(dom: &DomTree, mut id: NodeId) -> bool {
    let mut depth = 0usize;
    while depth < 128 {
        if is_excluded_node(dom, id) {
            return true;
        }
        match dom.parent(id) {
            Some(p) => {
                id = p;
                depth += 1;
            }
            None => break,
        }
    }
    false
}

fn base_element_score(dom: &DomTree, id: NodeId) -> f64 {
    let Some(NodeData::Element(el)) = dom.get_node(id).map(|n| &n.data) else {
        return 0.0;
    };
    let tag_weight = match el.tag_name.as_str() {
        "article" => 15.0,
        "main" => 12.0,
        "section" => 6.0,
        "div" => 5.0,
        "pre" | "td" | "blockquote" => 3.0,
        "address" | "ol" | "ul" | "dl" | "dd" | "dt" | "li" => -3.0,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th" => -5.0,
        "nav" | "footer" | "aside" | "header" | "form" => -25.0,
        _ => 0.0,
    };
    let class_weight = score_class_and_id(el);
    tag_weight + class_weight
}

fn score_class_and_id(el: &ElementData) -> f64 {
    let mut weight = 0.0f64;
    for attr in ["class", "id", "role"] {
        let Some(val) = el.get_attribute(attr) else {
            continue;
        };
        for token in split_identifier_tokens(val) {
            if POSITIVE_TOKENS.contains(&token.as_str()) {
                weight += 25.0;
            }
            if NEGATIVE_TOKENS.contains(&token.as_str()) {
                weight -= 25.0;
            }
        }
    }
    weight
}

fn split_identifier_tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect()
}

fn score_subtree_paragraphs(
    dom: &DomTree,
    root: NodeId,
    scores: &mut HashMap<NodeId, f64>,
    initialized: &mut HashSet<NodeId>,
) {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if is_excluded_node(dom, id) {
            continue;
        }
        if let Some(tag) = dom.tag_name(id)
            && matches!(tag, "p" | "pre" | "td" | "blockquote" | "li")
        {
            let text = normalize_whitespace(&collect_plain_text(dom, id));
            let char_len = text.chars().count();
            if char_len >= 25 {
                let commas = text
                    .chars()
                    .filter(|&c| matches!(c, ',' | '，' | '、' | ';'))
                    .count();
                let content_score = 1.0 + (commas as f64) + ((char_len / 100).min(3) as f64);

                // Propagate score up 3 ancestor levels: 100%, 50%, 33%.
                let mut ancestor = dom.parent(id);
                for level in 0..3 {
                    let Some(anc_id) = ancestor else {
                        break;
                    };
                    if dom.node_type(anc_id) != Some(NodeType::Element) {
                        break;
                    }
                    if initialized.insert(anc_id) {
                        scores.insert(anc_id, base_element_score(dom, anc_id));
                    }
                    let divider = match level {
                        0 => 1.0,
                        1 => 2.0,
                        _ => 3.0,
                    };
                    *scores.entry(anc_id).or_insert(0.0) += content_score / divider;
                    ancestor = dom.parent(anc_id);
                }
            }
        }
        let children = dom.children(id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
}

fn collect_visible_text_len(dom: &DomTree, root: NodeId) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if is_excluded_node(dom, id) {
            continue;
        }
        if let Some(node) = dom.get_node(id) {
            match &node.data {
                NodeData::Text(t) => total += t.trim().chars().count(),
                NodeData::Element(_) | NodeData::Document => {
                    for child in dom.children(id).into_iter().rev() {
                        stack.push(child);
                    }
                }
                NodeData::Comment(_) => {}
            }
        }
    }
    total
}

fn compute_link_density(dom: &DomTree, root: NodeId) -> f64 {
    let mut total_chars = 0usize;
    let mut link_chars = 0usize;
    let mut stack = vec![(root, false)];
    while let Some((id, in_link)) = stack.pop() {
        if is_excluded_node(dom, id) {
            continue;
        }
        let Some(node) = dom.get_node(id) else {
            continue;
        };
        match &node.data {
            NodeData::Text(t) => {
                let len = t.trim().chars().count();
                total_chars += len;
                if in_link {
                    link_chars += len;
                }
            }
            NodeData::Element(el) => {
                let now_in_link = in_link || el.tag_name == "a";
                for child in dom.children(id).into_iter().rev() {
                    stack.push((child, now_in_link));
                }
            }
            NodeData::Document => {
                for child in dom.children(id).into_iter().rev() {
                    stack.push((child, in_link));
                }
            }
            NodeData::Comment(_) => {}
        }
    }
    if total_chars == 0 {
        return 0.0;
    }
    (link_chars as f64) / (total_chars as f64)
}

fn collect_plain_text(dom: &DomTree, root: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = dom.get_node(id) else {
            continue;
        };
        match &node.data {
            NodeData::Text(t) => {
                out.push_str(t);
            }
            NodeData::Element(_) | NodeData::Document => {
                for child in dom.children(id).into_iter().rev() {
                    stack.push(child);
                }
            }
            NodeData::Comment(_) => {}
        }
    }
    out
}

fn find_heading_in_nodes(dom: &DomTree, nodes: &[NodeId]) -> Option<String> {
    for &root in nodes {
        for tag in ["h1", "h2"] {
            if let Some(h) = find_first_element_by_tag(dom, root, tag) {
                let txt = normalize_whitespace(&collect_plain_text(dom, h));
                if !txt.is_empty() {
                    return Some(txt);
                }
            }
        }
    }
    None
}

fn serialize_reader_node(
    dom: &DomTree,
    id: NodeId,
    cfg: &ReaderConfig,
    html_out: &mut String,
    text_out: &mut String,
    images: &mut Vec<ReaderImage>,
    paragraph_count: &mut usize,
) {
    if is_excluded_node(dom, id) {
        return;
    }
    let Some(node) = dom.get_node(id) else {
        return;
    };
    match &node.data {
        NodeData::Text(t) => {
            let escaped = escape_html(t);
            html_out.push_str(&escaped);
            text_out.push_str(t);
        }
        NodeData::Comment(_) => {}
        NodeData::Document => {
            for child in dom.children(id) {
                serialize_reader_node(
                    dom,
                    child,
                    cfg,
                    html_out,
                    text_out,
                    images,
                    paragraph_count,
                );
            }
        }
        NodeData::Element(el) => {
            let tag = el.tag_name.as_str();
            if score_class_and_id(el) <= -25.0 && !matches!(tag, "article" | "main") {
                return;
            }
            if tag == "img" {
                if cfg.keep_images
                    && let Some(src) = reader_image_src(el)
                    && is_safe_url(src)
                {
                    let alt = el.get_attribute("alt").unwrap_or("").trim();
                    html_out.push_str("<img src=\"");
                    html_out.push_str(&escape_html_attr(src));
                    html_out.push_str("\" alt=\"");
                    html_out.push_str(&escape_html_attr(alt));
                    html_out.push_str("\">");
                    images.push(ReaderImage {
                        src: src.to_string(),
                        alt: alt.to_string(),
                        caption: None,
                    });
                }
                return;
            }
            if tag == "br" || tag == "hr" {
                html_out.push('<');
                html_out.push_str(tag);
                html_out.push('>');
                text_out.push('\n');
                return;
            }
            if matches!(tag, "table" | "thead" | "tbody" | "tr" | "th" | "td") && !cfg.keep_tables
            {
                return;
            }

            let is_block = matches!(
                tag,
                "p" | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "blockquote"
                    | "pre"
                    | "ul"
                    | "ol"
                    | "li"
                    | "figure"
                    | "figcaption"
                    | "section"
                    | "article"
                    | "div"
                    | "tr"
            );
            if tag == "p" {
                *paragraph_count += 1;
            }

            let allowed_tag = match tag {
                "article" | "section" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p"
                | "blockquote" | "pre" | "code" | "ul" | "ol" | "li" | "figure" | "figcaption"
                | "strong" | "em" | "b" | "i" | "u" | "s" | "sup" | "sub" | "table" | "thead"
                | "tbody" | "tr" | "th" | "td" => Some(tag),
                "a" if cfg.keep_links => Some("a"),
                _ => None,
            };

            if let Some(out_tag) = allowed_tag {
                html_out.push('<');
                html_out.push_str(out_tag);
                if out_tag == "a"
                    && let Some(href) = el.get_attribute("href")
                    && is_safe_url(href)
                {
                    html_out.push_str(" href=\"");
                    html_out.push_str(&escape_html_attr(href));
                    html_out.push('"');
                }
                html_out.push('>');
            }

            for child in dom.children(id) {
                serialize_reader_node(
                    dom,
                    child,
                    cfg,
                    html_out,
                    text_out,
                    images,
                    paragraph_count,
                );
            }

            if let Some(out_tag) = allowed_tag {
                html_out.push_str("</");
                html_out.push_str(out_tag);
                html_out.push('>');
            }
            if is_block && !text_out.ends_with('\n') {
                text_out.push('\n');
            }
        }
    }
}

/// The picture an `<img>` shows once loaded: sites that load pictures lazily keep the
/// real address in `data-src` (or `data-lazy-src`, `data-original`) and a placeholder in
/// `src`; otherwise `src`, else the first `srcset` candidate.
fn reader_image_src(el: &ElementData) -> Option<&str> {
    for lazy in ["data-src", "data-lazy-src", "data-original"] {
        if let Some(v) = el.get_attribute(lazy).map(str::trim).filter(|v| !v.is_empty()) {
            return Some(v);
        }
    }
    if let Some(src) = el.get_attribute("src").map(str::trim).filter(|v| !v.is_empty())
        && !src.to_ascii_lowercase().starts_with("data:image/gif")
    {
        return Some(src);
    }
    el.get_attribute("srcset")
        .or_else(|| el.get_attribute("data-srcset"))
        .and_then(|set| set.split(',').next())
        .and_then(|first| first.split_whitespace().next())
        .filter(|v| !v.is_empty())
}

fn is_safe_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    !(lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:text/html"))
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn normalize_article_text(raw: &str) -> String {
    let mut paragraphs = Vec::new();
    for line in raw.lines() {
        let cleaned = normalize_whitespace(line);
        if !cleaned.is_empty() {
            paragraphs.push(cleaned);
        }
    }
    paragraphs.join("\n\n")
}

fn build_excerpt(text: &str, max_chars: usize) -> Option<String> {
    let first = text.split("\n\n").find(|p| p.chars().count() >= 30)?;
    if first.chars().count() <= max_chars {
        return Some(first.to_string());
    }
    let mut out = String::new();
    for ch in first.chars().take(max_chars.saturating_sub(3)) {
        out.push(ch);
    }
    if let Some(last_space) = out.rfind(' ')
        && last_space > max_chars / 2
    {
        out.truncate(last_space);
    }
    out.push_str("...");
    Some(out)
}

fn count_words_unicode(text: &str) -> usize {
    let mut count = 0usize;
    let mut in_word = false;
    for ch in text.chars() {
        if is_cjk_char(ch) {
            if in_word {
                in_word = false;
            }
            count += 1;
        } else if ch.is_alphanumeric() {
            if !in_word {
                count += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    count
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

// ============================================================================
// Unicode-Aware Find-in-Page Engine
// ============================================================================

/// Search query parameters for [`FindInPageEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindQuery {
    pub pattern: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub wildcard: bool,
    pub wrap_around: bool,
    /// When `true`, matches phrases split across adjacent inline elements (e.g. `<b>Hel</b>lo`).
    pub cross_node_inline: bool,
    /// Number of context characters to include on each side of the match in [`FindMatch::snippet`].
    pub snippet_context_chars: usize,
}

impl FindQuery {
    pub fn literal(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            case_sensitive: false,
            whole_word: false,
            wildcard: false,
            wrap_around: true,
            cross_node_inline: true,
            snippet_context_chars: 28,
        }
    }
}

/// Exact byte range within a single DOM text node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextNodeSpan {
    pub node_id: NodeId,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// A single Find-in-Page match located in a [`DomTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    pub match_index: usize,
    /// Primary (starting) DOM text node ID.
    pub node_id: NodeId,
    /// Byte start offset within `node_id`'s text data.
    pub byte_start: usize,
    /// Byte end offset within `node_id`'s text data (for single-node matches).
    pub byte_end: usize,
    /// All DOM text node segments spanned by this match (1 for single-node, 2+ for cross-node inline).
    pub spans: Vec<TextNodeSpan>,
    /// Exact matched substring from the DOM.
    pub matched_text: String,
    /// Surrounding context snippet with `...` ellipsis when truncated.
    pub snippet: String,
}

/// Result returned when cycling active matches (`find_next` / `find_prev`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindStepResult {
    pub active_index: usize,
    pub total_matches: usize,
    pub wrapped: bool,
    pub active_match: Option<FindMatch>,
}

/// Stateful Find-in-Page session supporting `next`/`prev` cycling with wrap-around
/// and DOM mutation staleness detection.
#[derive(Debug, Clone)]
pub struct FindSession {
    pub query: FindQuery,
    pub matches: Vec<FindMatch>,
    pub active_index: Option<usize>,
    pub dom_version: u64,
}

impl FindSession {
    pub fn total_matches(&self) -> usize {
        self.matches.len()
    }

    pub fn active_match(&self) -> Option<&FindMatch> {
        self.active_index.and_then(|i| self.matches.get(i))
    }

    /// Returns `true` if `dom` has been mutated since this search was executed.
    pub fn is_stale(&self, dom: &DomTree) -> bool {
        dom.version() != self.dom_version
    }

    /// Advances to the next match, wrapping around to index 0 if enabled.
    pub fn find_next(&mut self) -> FindStepResult {
        if self.matches.is_empty() {
            self.active_index = None;
            return FindStepResult {
                active_index: 0,
                total_matches: 0,
                wrapped: false,
                active_match: None,
            };
        }
        let total = self.matches.len();
        let (next_idx, wrapped) = match self.active_index {
            None => (0, false),
            Some(cur) if cur + 1 < total => (cur + 1, false),
            Some(_) if self.query.wrap_around => (0, true),
            Some(cur) => (cur, false),
        };
        self.active_index = Some(next_idx);
        FindStepResult {
            active_index: next_idx,
            total_matches: total,
            wrapped,
            active_match: self.matches.get(next_idx).cloned(),
        }
    }

    /// Moves to the previous match, wrapping around to the last match if enabled.
    pub fn find_prev(&mut self) -> FindStepResult {
        if self.matches.is_empty() {
            self.active_index = None;
            return FindStepResult {
                active_index: 0,
                total_matches: 0,
                wrapped: false,
                active_match: None,
            };
        }
        let total = self.matches.len();
        let (prev_idx, wrapped) = match self.active_index {
            None => (total - 1, false),
            Some(cur) if cur > 0 => (cur - 1, false),
            Some(_) if self.query.wrap_around => (total - 1, true),
            Some(cur) => (cur, false),
        };
        self.active_index = Some(prev_idx);
        FindStepResult {
            active_index: prev_idx,
            total_matches: total,
            wrapped,
            active_match: self.matches.get(prev_idx).cloned(),
        }
    }

    /// Jumps directly to `index` (clamped if out of bounds).
    pub fn jump_to(&mut self, index: usize) -> Option<&FindMatch> {
        if self.matches.is_empty() {
            self.active_index = None;
            return None;
        }
        let idx = index.min(self.matches.len() - 1);
        self.active_index = Some(idx);
        self.matches.get(idx)
    }

    /// Converts the current session state into a wire [`FindMatchSummary`] for IPC.
    pub fn to_summary(&self, wrapped: bool) -> FindMatchSummary {
        FindMatchSummary {
            active_index: self.active_index.unwrap_or(0) as u32,
            total_matches: self.matches.len() as u32,
            wrapped,
            active_snippet: self.active_match().map(|m| m.snippet.clone()),
        }
    }
}

/// Stateless Find-in-Page search engine operating over [`DomTree`].
#[derive(Debug, Default, Clone, Copy)]
pub struct FindInPageEngine;

impl FindInPageEngine {
    pub const fn new() -> Self {
        Self
    }

    /// Executes a search across visible text nodes in `dom` and returns an
    /// initialized [`FindSession`] positioned on the first match (if any).
    pub fn search(&self, dom: &DomTree, query: FindQuery) -> FindSession {
        if query.pattern.is_empty() {
            return FindSession {
                query,
                matches: Vec::new(),
                active_index: None,
                dom_version: dom.version(),
            };
        }

        let matches = if query.cross_node_inline {
            self.search_block_segments(dom, &query)
        } else {
            self.search_individual_nodes(dom, &query)
        };

        let active_index = if matches.is_empty() { None } else { Some(0) };
        FindSession {
            query,
            matches,
            active_index,
            dom_version: dom.version(),
        }
    }

    fn search_individual_nodes(&self, dom: &DomTree, query: &FindQuery) -> Vec<FindMatch> {
        let mut results = Vec::new();
        let text_nodes = collect_searchable_text_nodes(dom);
        for node_id in text_nodes {
            let Some(NodeData::Text(text)) = dom.get_node(node_id).map(|n| &n.data) else {
                continue;
            };
            let ranges = find_matches_in_str(text, query);
            for (byte_start, byte_end) in ranges {
                let matched_text = text[byte_start..byte_end].to_string();
                let snippet = build_snippet(text, byte_start, byte_end, query.snippet_context_chars);
                let idx = results.len();
                results.push(FindMatch {
                    match_index: idx,
                    node_id,
                    byte_start,
                    byte_end,
                    spans: vec![TextNodeSpan {
                        node_id,
                        byte_start,
                        byte_end,
                    }],
                    matched_text,
                    snippet,
                });
            }
        }
        results
    }

    fn search_block_segments(&self, dom: &DomTree, query: &FindQuery) -> Vec<FindMatch> {
        let blocks = collect_inline_text_blocks(dom);
        let mut results = Vec::new();

        for block in blocks {
            if block.combined.is_empty() {
                continue;
            }
            let ranges = find_matches_in_str(&block.combined, query);
            for (c_start, c_end) in ranges {
                let mut spans = Vec::new();
                for seg in &block.segments {
                    let seg_end = seg.combined_start + seg.byte_len;
                    if seg_end <= c_start || seg.combined_start >= c_end {
                        continue;
                    }
                    let local_start = c_start.saturating_sub(seg.combined_start);
                    let local_end = c_end.min(seg_end) - seg.combined_start;
                    spans.push(TextNodeSpan {
                        node_id: seg.node_id,
                        byte_start: local_start,
                        byte_end: local_end,
                    });
                }
                let Some(first) = spans.first().copied() else {
                    continue;
                };
                let matched_text = block.combined[c_start..c_end].to_string();
                let snippet = build_snippet(
                    &block.combined,
                    c_start,
                    c_end,
                    query.snippet_context_chars,
                );
                let idx = results.len();
                results.push(FindMatch {
                    match_index: idx,
                    node_id: first.node_id,
                    byte_start: first.byte_start,
                    byte_end: first.byte_end,
                    spans,
                    matched_text,
                    snippet,
                });
            }
        }

        results
    }
}

// ----------------------------------------------------------------------------
// DOM Text Traversal & Block Segmentation Helpers
// ----------------------------------------------------------------------------

fn is_non_searchable_element(el: &ElementData) -> bool {
    if matches!(
        el.tag_name.as_str(),
        "script" | "style" | "noscript" | "template" | "head" | "title" | "meta" | "link"
    ) {
        return true;
    }
    if el.get_attribute("hidden").is_some()
        || el
            .get_attribute("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    false
}

fn is_block_boundary_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "aside"
            | "nav"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "blockquote"
            | "pre"
            | "br"
            | "hr"
            | "figure"
            | "figcaption"
    )
}

fn collect_searchable_text_nodes(dom: &DomTree) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![dom.root_id()];
    while let Some(id) = stack.pop() {
        let Some(node) = dom.get_node(id) else {
            continue;
        };
        match &node.data {
            NodeData::Text(_) => out.push(id),
            NodeData::Element(el) => {
                if is_non_searchable_element(el) {
                    continue;
                }
                for child in dom.children(id).into_iter().rev() {
                    stack.push(child);
                }
            }
            NodeData::Document => {
                for child in dom.children(id).into_iter().rev() {
                    stack.push(child);
                }
            }
            NodeData::Comment(_) => {}
        }
    }
    out
}

struct InlineSegment {
    node_id: NodeId,
    combined_start: usize,
    byte_len: usize,
}

struct InlineTextBlock {
    combined: String,
    segments: Vec<InlineSegment>,
}

fn collect_inline_text_blocks(dom: &DomTree) -> Vec<InlineTextBlock> {
    let mut blocks = Vec::new();
    let mut current = InlineTextBlock {
        combined: String::new(),
        segments: Vec::new(),
    };
    collect_blocks_recursive(dom, dom.root_id(), &mut current, &mut blocks);
    if !current.combined.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn collect_blocks_recursive(
    dom: &DomTree,
    id: NodeId,
    current: &mut InlineTextBlock,
    blocks: &mut Vec<InlineTextBlock>,
) {
    let Some(node) = dom.get_node(id) else {
        return;
    };
    match &node.data {
        NodeData::Text(t) => {
            if !t.is_empty() {
                let start = current.combined.len();
                current.combined.push_str(t);
                current.segments.push(InlineSegment {
                    node_id: id,
                    combined_start: start,
                    byte_len: t.len(),
                });
            }
        }
        NodeData::Element(el) => {
            if is_non_searchable_element(el) {
                return;
            }
            let is_block = is_block_boundary_tag(&el.tag_name);
            if is_block && !current.combined.is_empty() {
                blocks.push(std::mem::replace(
                    current,
                    InlineTextBlock {
                        combined: String::new(),
                        segments: Vec::new(),
                    },
                ));
            }
            for child in dom.children(id) {
                collect_blocks_recursive(dom, child, current, blocks);
            }
            if is_block && !current.combined.is_empty() {
                blocks.push(std::mem::replace(
                    current,
                    InlineTextBlock {
                        combined: String::new(),
                        segments: Vec::new(),
                    },
                ));
            }
        }
        NodeData::Document => {
            for child in dom.children(id) {
                collect_blocks_recursive(dom, child, current, blocks);
            }
        }
        NodeData::Comment(_) => {}
    }
}

// ----------------------------------------------------------------------------
// Unicode Case-Folding, Whole-Word & Wildcard Matching
// ----------------------------------------------------------------------------

/// A character in the normalized search string mapped back to its original UTF-8
/// byte range `(orig_start, orig_end)` in the source DOM text.
#[derive(Debug, Clone, Copy)]
struct MappedChar {
    ch: char,
    orig_start: usize,
    orig_end: usize,
}

fn build_mapped_chars(text: &str, case_sensitive: bool) -> Vec<MappedChar> {
    let mut mapped = Vec::with_capacity(text.len());
    for (byte_idx, ch) in text.char_indices() {
        let orig_end = byte_idx + ch.len_utf8();
        if case_sensitive {
            mapped.push(MappedChar {
                ch,
                orig_start: byte_idx,
                orig_end,
            });
        } else {
            for lc in ch.to_lowercase() {
                mapped.push(MappedChar {
                    ch: lc,
                    orig_start: byte_idx,
                    orig_end,
                });
            }
        }
    }
    mapped
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WildcardToken {
    Literal(char),
    AnyOne,
    AnyMany,
}

fn parse_wildcard_tokens(pattern: &str, case_sensitive: bool) -> Vec<WildcardToken> {
    let mut tokens = Vec::new();
    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(escaped) = chars.next() {
                    push_literal_tokens(&mut tokens, escaped, case_sensitive);
                } else {
                    tokens.push(WildcardToken::Literal('\\'));
                }
            }
            '*' => {
                if tokens.last() != Some(&WildcardToken::AnyMany) {
                    tokens.push(WildcardToken::AnyMany);
                }
            }
            '?' => tokens.push(WildcardToken::AnyOne),
            other => push_literal_tokens(&mut tokens, other, case_sensitive),
        }
    }
    tokens
}

fn push_literal_tokens(tokens: &mut Vec<WildcardToken>, ch: char, case_sensitive: bool) {
    if case_sensitive {
        tokens.push(WildcardToken::Literal(ch));
    } else {
        for lc in ch.to_lowercase() {
            tokens.push(WildcardToken::Literal(lc));
        }
    }
}

/// Finds all non-overlapping `(byte_start, byte_end)` matches in `text`.
pub fn find_matches_in_str(text: &str, query: &FindQuery) -> Vec<(usize, usize)> {
    if query.pattern.is_empty() || text.is_empty() {
        return Vec::new();
    }

    let hay = build_mapped_chars(text, query.case_sensitive);
    if hay.is_empty() {
        return Vec::new();
    }

    let mut raw_ranges = if query.wildcard {
        let tokens = parse_wildcard_tokens(&query.pattern, query.case_sensitive);
        find_wildcard_char_ranges(&hay, &tokens)
    } else {
        let needle: Vec<char> = if query.case_sensitive {
            query.pattern.chars().collect()
        } else {
            query
                .pattern
                .chars()
                .flat_map(|c| c.to_lowercase())
                .collect()
        };
        find_literal_char_ranges(&hay, &needle)
    };

    if query.whole_word {
        raw_ranges.retain(|&(start_i, end_i)| is_whole_word_match(&hay, start_i, end_i));
    }

    raw_ranges
        .into_iter()
        .filter_map(|(start_i, end_i)| {
            if start_i >= end_i || end_i > hay.len() {
                return None;
            }
            let b_start = hay[start_i].orig_start;
            let b_end = hay[end_i - 1].orig_end;
            Some((b_start, b_end))
        })
        .collect()
}

fn find_literal_char_ranges(hay: &[MappedChar], needle: &[char]) -> Vec<(usize, usize)> {
    let n = needle.len();
    if n == 0 || n > hay.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i + n <= hay.len() {
        let mut matched = true;
        for j in 0..n {
            if hay[i + j].ch != needle[j] {
                matched = false;
                break;
            }
        }
        if matched {
            out.push((i, i + n));
            i += n;
        } else {
            i += 1;
        }
    }
    out
}

fn find_wildcard_char_ranges(hay: &[MappedChar], tokens: &[WildcardToken]) -> Vec<(usize, usize)> {
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < hay.len() {
        if let Some(end) = match_wildcard_at(hay, i, tokens)
            && end > i
        {
            out.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// Shortest non-empty wildcard match starting at `start_idx` in `hay`, bounded
/// to at most 256 chars per `*` expansion so pathological patterns stay linear.
fn match_wildcard_at(
    hay: &[MappedChar],
    start_idx: usize,
    tokens: &[WildcardToken],
) -> Option<usize> {
    fn dp(
        hay: &[MappedChar],
        hi: usize,
        tokens: &[WildcardToken],
        ti: usize,
        max_end: usize,
    ) -> Option<usize> {
        if ti == tokens.len() {
            return Some(hi);
        }
        match tokens[ti] {
            WildcardToken::Literal(expected) => {
                if hi < max_end && hay[hi].ch == expected {
                    dp(hay, hi + 1, tokens, ti + 1, max_end)
                } else {
                    None
                }
            }
            WildcardToken::AnyOne => {
                if hi < max_end && hay[hi].ch != '\n' {
                    dp(hay, hi + 1, tokens, ti + 1, max_end)
                } else {
                    None
                }
            }
            WildcardToken::AnyMany => {
                // Prefer shortest match to avoid swallowing entire paragraphs.
                let mut cur = hi;
                while cur <= max_end {
                    if let Some(end) = dp(hay, cur, tokens, ti + 1, max_end) {
                        return Some(end);
                    }
                    if cur == max_end || hay[cur].ch == '\n' {
                        break;
                    }
                    cur += 1;
                }
                None
            }
        }
    }

    let max_end = (start_idx + 256).min(hay.len());
    dp(hay, start_idx, tokens, 0, max_end)
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_whole_word_match(hay: &[MappedChar], start_i: usize, end_i: usize) -> bool {
    let left_ok = start_i == 0 || !is_word_char(hay[start_i - 1].ch);
    let right_ok = end_i >= hay.len() || !is_word_char(hay[end_i].ch);
    left_ok && right_ok
}

fn build_snippet(text: &str, byte_start: usize, byte_end: usize, context_chars: usize) -> String {
    let prefix_chars: Vec<(usize, char)> = text[..byte_start].char_indices().collect();
    let suffix_chars: Vec<(usize, char)> = text[byte_end..].char_indices().collect();

    let (snip_start, has_leading_ellipsis) = if prefix_chars.len() > context_chars {
        (prefix_chars[prefix_chars.len() - context_chars].0, true)
    } else {
        (0, false)
    };

    let (snip_end, has_trailing_ellipsis) = if suffix_chars.len() > context_chars {
        (byte_end + suffix_chars[context_chars].0, true)
    } else {
        (text.len(), false)
    };

    let core = normalize_whitespace(&text[snip_start..snip_end]);
    let mut out = String::with_capacity(core.len() + 6);
    if has_leading_ellipsis {
        out.push_str("...");
    }
    out.push_str(&core);
    if has_trailing_ellipsis {
        out.push_str("...");
    }
    out
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn build_article_dom() -> DomTree {
        let mut dom = DomTree::new();
        let html = dom.create_element("html");
        dom.append_child(dom.root_id(), html).unwrap();

        let head = dom.create_element("head");
        dom.append_child(html, head).unwrap();
        let title = dom.create_element("title");
        let title_txt = dom.create_text("Sovereign Browser Architecture | Nirvana Blog");
        dom.append_child(title, title_txt).unwrap();
        dom.append_child(head, title).unwrap();

        let meta_author = dom.create_element("meta");
        dom.set_attribute(meta_author, "name", "author").unwrap();
        dom.set_attribute(meta_author, "content", "Ada Lovelace")
            .unwrap();
        dom.append_child(head, meta_author).unwrap();

        let body = dom.create_element("body");
        dom.append_child(html, body).unwrap();

        // Navigation boilerplate (negative signal).
        let nav = dom.create_element("nav");
        dom.set_attribute(nav, "class", "navbar menu").unwrap();
        let nav_a = dom.create_element("a");
        dom.set_attribute(nav_a, "href", "/home").unwrap();
        let nav_txt = dom.create_text("Home Docs Pricing Login");
        dom.append_child(nav_a, nav_txt).unwrap();
        dom.append_child(nav, nav_a).unwrap();
        dom.append_child(body, nav).unwrap();

        // Main article (positive signal).
        let article = dom.create_element("article");
        dom.set_attribute(article, "class", "post-content").unwrap();
        let h1 = dom.create_element("h1");
        let h1_txt = dom.create_text("Sovereign Browser Architecture");
        dom.append_child(h1, h1_txt).unwrap();
        dom.append_child(article, h1).unwrap();

        for para in [
            "Modern web browsers isolate each site into its own sandboxed renderer process, preventing compromised tabs from reading cross-origin memory, credentials, or private state.",
            "When a renderer process encounters an unrecoverable fault, the browser coordinator snapshots the tab's URL, navigation history, scroll offset, and non-sensitive form drafts so recovery is seamless.",
            "Finally, an integrated Reader Mode removes cluttered sidebars, popups, and navigation chrome to present calm, distraction-free typography.",
        ] {
            let p = dom.create_element("p");
            let t = dom.create_text(para);
            dom.append_child(p, t).unwrap();
            dom.append_child(article, p).unwrap();
        }

        // Inject a malicious script inside article to verify sanitization strips it.
        let script = dom.create_element("script");
        let script_txt = dom.create_text("alert('xss')");
        dom.append_child(script, script_txt).unwrap();
        dom.append_child(article, script).unwrap();

        dom.append_child(body, article).unwrap();

        // Footer boilerplate (negative signal).
        let footer = dom.create_element("footer");
        let f_txt = dom.create_text("Copyright 2026 Cookie Policy Privacy Terms");
        dom.append_child(footer, f_txt).unwrap();
        dom.append_child(body, footer).unwrap();

        dom
    }

    #[test]
    fn reader_mode_extracts_clean_article_and_metadata() {
        let dom = build_article_dom();
        let extractor = ReaderModeExtractor::default();
        assert!(extractor.is_probably_readerable(&dom));

        let doc = extractor.extract(&dom).expect("should extract article");
        assert_eq!(doc.title, "Sovereign Browser Architecture");
        assert_eq!(doc.byline.as_deref(), Some("Ada Lovelace"));
        assert_eq!(doc.paragraph_count, 3);
        assert!(doc.text_content.contains("sandboxed renderer process"));
        assert!(!doc.text_content.contains("Home Docs Pricing Login"));
        assert!(!doc.content_html.contains("alert('xss')"));
        assert!(!doc.content_html.contains("<script"));
        assert!(doc.reading_time.word_count >= 50);
        assert_eq!(doc.reading_time.label, "1 min read");
    }

    #[test]
    fn find_in_page_unicode_whole_word_wildcard_and_cycling() {
        let mut dom = DomTree::new();
        let body = dom.create_element("body");
        dom.append_child(dom.root_id(), body).unwrap();

        let p1 = dom.create_element("p");
        let t1 = dom.create_text("Café au lait and CAFE mocha in a café-bar.");
        dom.append_child(p1, t1).unwrap();
        dom.append_child(body, p1).unwrap();

        let p2 = dom.create_element("p");
        let b = dom.create_element("b");
        let bt = dom.create_text("Sov");
        dom.append_child(b, bt).unwrap();
        let rest = dom.create_text("ereign engine runs fast!");
        dom.append_child(p2, b).unwrap();
        dom.append_child(p2, rest).unwrap();
        dom.append_child(body, p2).unwrap();

        let engine = FindInPageEngine::new();

        // 1. Unicode case-insensitive search ("café" matches "Café" and "café", not "CAFE").
        let mut session = engine.search(&dom, FindQuery::literal("café"));
        assert_eq!(session.total_matches(), 2);
        assert_eq!(session.active_match().unwrap().matched_text, "Café");
        let step1 = session.find_next();
        assert_eq!(step1.active_index, 1);
        assert!(!step1.wrapped);
        assert_eq!(step1.active_match.unwrap().matched_text, "café");
        let step2 = session.find_next();
        assert_eq!(step2.active_index, 0);
        assert!(step2.wrapped);
        let prev = session.find_prev();
        assert_eq!(prev.active_index, 1);
        assert!(prev.wrapped);

        // 2. Cross-node inline match ("sovereign" split across <b>Sov</b>ereign).
        let cross = engine.search(&dom, FindQuery::literal("sovereign"));
        assert_eq!(cross.total_matches(), 1);
        assert_eq!(cross.matches[0].spans.len(), 2);
        assert_eq!(cross.matches[0].matched_text, "Sovereign");

        // 3. Whole-word + wildcard search ("m*a" -> "mocha").
        let mut wq = FindQuery::literal("m*a");
        wq.wildcard = true;
        wq.whole_word = true;
        let wild = engine.search(&dom, wq);
        assert_eq!(wild.total_matches(), 1);
        assert_eq!(wild.matches[0].matched_text, "mocha");

        // 4. DOM mutation marks session stale.
        assert!(!session.is_stale(&dom));
        let extra = dom.create_text("mutated");
        dom.append_child(body, extra).unwrap();
        assert!(session.is_stale(&dom));
    }
}
