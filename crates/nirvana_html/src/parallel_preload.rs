//! Parallel HTML Streaming, CSS Subresource Discovery, Priority Preload Scheduling,
//! and Responsive Image Selection for Nirvana Browser Engine.
//!
//! Implements the HTML Streaming & Parallel Preload half of Phase 1 (Chrome Parity):
//! - **L-02 / L-03**: `ProgressiveLoadSession` connects chunked HTML network arrival directly
//!   to `StreamingHtmlParser` and `PreloadScanner` so first-paint readiness triggers
//!   immediately after `</head>` + initial body threshold without waiting for full HTML EOF
//!   or subresource completion.
//! - **L-04**: `CssImportScanner` & `CssImportCoordinator` perform incremental, chunk-safe
//!   scanning of `@import` rules and `@font-face` `src: url(...)` declarations as soon as CSS
//!   bytes arrive, eliminating serial stylesheet fetch waves.
//! - **L-05 / L-09**: `PreloadScheduler` prioritizes discovered subresources
//!   (`CriticalCss` \> `PreloadFont` \> `ModulePreload` \> `BlockingScript` \> `AsyncScript`
//!   \> `ViewportImage` \> `LazyImage`), honors `<link rel="preload|preconnect|dns-prefetch|modulepreload">`,
//!   and deduplicates by canonical URL with priority promotion.
//! - **L-13**: `SrcsetSelector` implements HTML `srcset` (`w` and `x` descriptors), `sizes`
//!   media-condition + CSS length/math evaluation, and `<picture><source>` candidate selection
//!   across phone (`2.625` DPR) and desktop (`1.0` / `2.0` DPR) viewports.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

use nirvana_dom::{DomTree, NodeId};

use crate::streaming::{
    CrossOriginMode, DomPatch, FetchPriority, PendingScript, PreloadResource, ResourceKind,
    SrcsetCandidate, StepResult, StreamingHtmlParser, StreamingParserOptions, StreamingParserStats,
    parse_srcset,
};

// ============================================================================
// Section 1: Canonical URL Resolution & Deduplication
// ============================================================================

/// Parsed representation of an HTTP(S) or generic URI for canonical resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub authority: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

/// A resolved URL together with its fragment-stripped canonical deduplication key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalUrl {
    /// Original raw reference string from HTML/CSS.
    pub raw: String,
    /// Full resolved URL (including fragment if any).
    pub resolved: String,
    /// Canonical key used for deduplication (lowercase scheme/host, default port stripped,
    /// dot-segments normalized, fragment removed).
    pub dedup_key: String,
    /// Origin string (`scheme://host[:port]`) for connection hints and per-origin limits.
    pub origin: Option<String>,
}

/// Returns `true` if the URL scheme is non-network (`data:`, `blob:`, `about:`, `javascript:`, `mailto:`).
pub fn is_non_network_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return true;
    }
    let lower_prefix: String = trimmed
        .chars()
        .take(16)
        .collect::<String>()
        .to_ascii_lowercase();
    lower_prefix.starts_with("data:")
        || lower_prefix.starts_with("blob:")
        || lower_prefix.starts_with("about:")
        || lower_prefix.starts_with("javascript:")
        || lower_prefix.starts_with("mailto:")
        || lower_prefix.starts_with("tel:")
}

/// Returns `true` if the URL can be fetched over the network (HTTP/HTTPS or relative).
pub fn is_fetchable_url(url: &str) -> bool {
    let trimmed = url.trim();
    !trimmed.is_empty() && !is_non_network_url(trimmed)
}

/// Extracts the scheme from a URL if it starts with a valid RFC 3986 scheme (`scheme:`).
fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let bytes = url.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        if b == b':' {
            return Some((&url[..idx], &url[idx + 1..]));
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.') {
            return None;
        }
    }
    None
}

/// Parses an absolute URL into its components.
pub fn parse_absolute_url(url: &str) -> Option<ParsedUrl> {
    let trimmed = url.trim();
    let (scheme_raw, rest) = split_scheme(trimmed)?;
    let scheme = scheme_raw.to_ascii_lowercase();

    let (rest_no_frag, fragment) = match rest.find('#') {
        Some(pos) => (&rest[..pos], Some(rest[pos + 1..].to_string())),
        None => (rest, None),
    };
    let (rest_no_query, query) = match rest_no_frag.find('?') {
        Some(pos) => (&rest_no_frag[..pos], Some(rest_no_frag[pos + 1..].to_string())),
        None => (rest_no_frag, None),
    };

    if let Some(after_slashes) = rest_no_query.strip_prefix("//") {
        let (auth_raw, path_raw) = match after_slashes.find('/') {
            Some(pos) => (&after_slashes[..pos], &after_slashes[pos..]),
            None => (after_slashes, "/"),
        };
        let (host, port) = parse_authority_host_port(auth_raw, &scheme);
        let path = normalize_dot_segments(path_raw);
        Some(ParsedUrl {
            scheme,
            authority: Some(auth_raw.to_string()),
            host,
            port,
            path,
            query,
            fragment,
        })
    } else {
        Some(ParsedUrl {
            scheme,
            authority: None,
            host: String::new(),
            port: None,
            path: rest_no_query.to_string(),
            query,
            fragment,
        })
    }
}

fn parse_authority_host_port(authority: &str, scheme: &str) -> (String, Option<u16>) {
    // Strip userinfo if present.
    let host_port = match authority.rsplit_once('@') {
        Some((_, hp)) => hp,
        None => authority,
    };

    if host_port.starts_with('[') {
        // IPv6 literal
        if let Some(end_bracket) = host_port.find(']') {
            let host = host_port[..=end_bracket].to_ascii_lowercase();
            let after = &host_port[end_bracket + 1..];
            let port = after
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .filter(|&p| !is_default_port(scheme, p));
            return (host, port);
        }
    }

    if let Some((h, p_str)) = host_port.rsplit_once(':')
        && !h.contains(':')
        && let Ok(p) = p_str.parse::<u16>()
    {
        let port = if is_default_port(scheme, p) {
            None
        } else {
            Some(p)
        };
        return (h.to_ascii_lowercase(), port);
    }

    (host_port.to_ascii_lowercase(), None)
}

fn is_default_port(scheme: &str, port: u16) -> bool {
    matches!((scheme, port), ("http", 80) | ("https", 443) | ("ws", 80) | ("wss", 443))
}

/// Normalizes `.` and `..` path segments per RFC 3986 §5.2.4.
pub fn normalize_dot_segments(path: &str) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    let leading_slash = path.starts_with('/');
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut segments: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = String::new();
    if leading_slash {
        out.push('/');
    }
    out.push_str(&segments.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    if out.is_empty() && leading_slash {
        out.push('/');
    }
    out
}

/// Resolves a relative or absolute URL against `base_url`.
pub fn resolve_url(base_url: &str, reference: &str) -> String {
    let ref_trimmed = reference.trim();
    if ref_trimmed.is_empty() {
        return base_url.trim().to_string();
    }
    if is_non_network_url(ref_trimmed) {
        if ref_trimmed.starts_with('#')
            && let Some(base_no_frag) = base_url.trim().split('#').next()
        {
            return format!("{base_no_frag}{ref_trimmed}");
        }
        return ref_trimmed.to_string();
    }

    // Already absolute?
    if split_scheme(ref_trimmed).is_some() {
        if let Some(parsed) = parse_absolute_url(ref_trimmed) {
            return format_parsed_url(&parsed, true);
        }
        return ref_trimmed.to_string();
    }

    let Some(base) = parse_absolute_url(base_url) else {
        return ref_trimmed.to_string();
    };

    // Scheme-relative: //cdn.example.com/path
    if let Some(after_slashes) = ref_trimmed.strip_prefix("//") {
        let candidate = format!("{}:{}", base.scheme, ref_trimmed);
        if let Some(parsed) = parse_absolute_url(&candidate) {
            return format_parsed_url(&parsed, true);
        }
        return format!("{}:{}", base.scheme, after_slashes);
    }

    let (ref_no_frag, frag) = match ref_trimmed.find('#') {
        Some(pos) => (&ref_trimmed[..pos], Some(ref_trimmed[pos + 1..].to_string())),
        None => (ref_trimmed, None),
    };
    let (ref_path, query) = match ref_no_frag.find('?') {
        Some(pos) => (&ref_no_frag[..pos], Some(ref_no_frag[pos + 1..].to_string())),
        None => (ref_no_frag, None),
    };

    let resolved_path = if ref_path.is_empty() {
        base.path.clone()
    } else if ref_path.starts_with('/') {
        normalize_dot_segments(ref_path)
    } else {
        let base_dir = match base.path.rfind('/') {
            Some(pos) => &base.path[..=pos],
            None => "/",
        };
        normalize_dot_segments(&format!("{base_dir}{ref_path}"))
    };

    let resolved_query = if ref_path.is_empty() && query.is_none() {
        base.query.clone()
    } else {
        query
    };

    let parsed = ParsedUrl {
        scheme: base.scheme,
        authority: base.authority,
        host: base.host,
        port: base.port,
        path: resolved_path,
        query: resolved_query,
        fragment: frag,
    };
    format_parsed_url(&parsed, true)
}

fn format_parsed_url(parsed: &ParsedUrl, include_fragment: bool) -> String {
    let mut out = String::with_capacity(64);
    out.push_str(&parsed.scheme);
    out.push(':');
    if parsed.authority.is_some() || !parsed.host.is_empty() {
        out.push_str("//");
        out.push_str(&parsed.host);
        if let Some(port) = parsed.port {
            out.push(':');
            out.push_str(&port.to_string());
        }
    }
    out.push_str(&parsed.path);
    if let Some(ref q) = parsed.query {
        out.push('?');
        out.push_str(q);
    }
    if include_fragment && let Some(ref f) = parsed.fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

/// Extracts `scheme://host[:port]` origin from a URL if present.
pub fn extract_origin(url: &str) -> Option<String> {
    let parsed = parse_absolute_url(url)?;
    if parsed.host.is_empty() {
        return None;
    }
    let mut origin = format!("{}://{}", parsed.scheme, parsed.host);
    if let Some(port) = parsed.port {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

/// Canonicalizes a URL relative to `base_url`, producing a fragment-stripped `dedup_key`.
pub fn canonicalize_url(base_url: &str, reference: &str) -> CanonicalUrl {
    let raw = reference.trim().to_string();
    let resolved = resolve_url(base_url, &raw);
    let (dedup_key, origin) = if let Some(parsed) = parse_absolute_url(&resolved) {
        let key = format_parsed_url(&parsed, false);
        let orig = if parsed.host.is_empty() {
            None
        } else {
            let mut o = format!("{}://{}", parsed.scheme, parsed.host);
            if let Some(p) = parsed.port {
                o.push(':');
                o.push_str(&p.to_string());
            }
            Some(o)
        };
        (key, orig)
    } else {
        let no_frag = resolved.split('#').next().unwrap_or(&resolved).to_string();
        (no_frag, None)
    };
    CanonicalUrl {
        raw,
        resolved,
        dedup_key,
        origin,
    }
}

// ============================================================================
// Section 2: Viewport Environment, Media Conditions & `sizes` Evaluator
// ============================================================================

/// Preferred color scheme for `(prefers-color-scheme: ...)` media queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSchemePreference {
    #[default]
    Light,
    Dark,
}

/// Viewport orientation for `(orientation: portrait|landscape)` media queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaOrientation {
    Portrait,
    Landscape,
}

/// Primary pointer accuracy for `(pointer: fine|coarse|none)` media queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerType {
    #[default]
    Fine,
    Coarse,
    None,
}

/// Image MIME formats supported by the decoder when evaluating `<picture><source type="...">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageFormatSupport {
    pub avif: bool,
    pub webp: bool,
    pub png: bool,
    pub jpeg: bool,
    pub gif: bool,
    pub svg: bool,
    pub jxl: bool,
    pub heic: bool,
}

impl Default for ImageFormatSupport {
    fn default() -> Self {
        Self {
            avif: true,
            webp: true,
            png: true,
            jpeg: true,
            gif: true,
            svg: true,
            jxl: false,
            heic: false,
        }
    }
}

impl ImageFormatSupport {
    /// Returns `true` if the given MIME type (e.g. `"image/webp"`, `"image/avif"`) is supported.
    pub fn supports_mime(&self, mime: &str) -> bool {
        let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if base.is_empty() {
            return true;
        }
        match base.as_str() {
            "image/avif" => self.avif,
            "image/webp" => self.webp,
            "image/png" | "image/apng" => self.png,
            "image/jpeg" | "image/jpg" | "image/pjpeg" => self.jpeg,
            "image/gif" => self.gif,
            "image/svg+xml" => self.svg,
            "image/jxl" => self.jxl,
            "image/heic" | "image/heif" => self.heic,
            other => !other.starts_with("image/heic") && !other.starts_with("image/heif"),
        }
    }
}

/// Viewport and device environment used for media-query, `sizes`, and `srcset` evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewportEnvironment {
    /// Viewport width in CSS pixels.
    pub viewport_width_px: f32,
    /// Viewport height in CSS pixels.
    pub viewport_height_px: f32,
    /// Device pixel ratio (e.g., `2.625` on Pixel phones, `1.0` or `2.0` on desktop).
    pub device_pixel_ratio: f32,
    /// Root `html` font size in CSS pixels (used for `rem`/`em` in `sizes` and media queries).
    pub root_font_size_px: f32,
    /// Preferred color scheme.
    pub prefers_color_scheme: ColorSchemePreference,
    /// Reduced motion preference.
    pub prefers_reduced_motion: bool,
    /// Primary pointer type.
    pub pointer: PointerType,
    /// Supported image formats.
    pub supported_formats: ImageFormatSupport,
    /// Data-saver mode (`Save-Data: on`).
    pub save_data: bool,
}

impl Default for ViewportEnvironment {
    fn default() -> Self {
        Self::desktop_1x()
    }
}

impl ViewportEnvironment {
    /// Standard mobile phone viewport at DPR `2.625` (412 x 915 CSS px, 1081.5 x 2401.9 device px).
    pub fn phone_2_625() -> Self {
        Self {
            viewport_width_px: 412.0,
            viewport_height_px: 915.0,
            device_pixel_ratio: 2.625,
            root_font_size_px: 16.0,
            prefers_color_scheme: ColorSchemePreference::Light,
            prefers_reduced_motion: false,
            pointer: PointerType::Coarse,
            supported_formats: ImageFormatSupport::default(),
            save_data: false,
        }
    }

    /// Standard desktop viewport at DPR `1.0` (1440 x 900 CSS px).
    pub fn desktop_1x() -> Self {
        Self {
            viewport_width_px: 1440.0,
            viewport_height_px: 900.0,
            device_pixel_ratio: 1.0,
            root_font_size_px: 16.0,
            prefers_color_scheme: ColorSchemePreference::Light,
            prefers_reduced_motion: false,
            pointer: PointerType::Fine,
            supported_formats: ImageFormatSupport::default(),
            save_data: false,
        }
    }

    /// HiDPI / Retina desktop viewport at DPR `2.0` (1440 x 900 CSS px).
    pub fn desktop_2x() -> Self {
        Self {
            device_pixel_ratio: 2.0,
            ..Self::desktop_1x()
        }
    }

    /// Current viewport orientation derived from width vs height.
    pub fn orientation(&self) -> MediaOrientation {
        if self.viewport_height_px >= self.viewport_width_px {
            MediaOrientation::Portrait
        } else {
            MediaOrientation::Landscape
        }
    }
}

/// Evaluates a CSS Media Queries Level 4 expression against `ViewportEnvironment`.
///
/// Supports:
/// - Media types: `all`, `screen`, `print` (returns `false` for `print`)
/// - Combinators: `and`, `or`, `not`, `only`, comma-separated media query lists
/// - Features: `width`, `min-width`, `max-width`, `height`, `min-height`, `max-height`,
///   `orientation`, `resolution`, `min-resolution`, `max-resolution`, `-webkit-min-device-pixel-ratio`,
///   `prefers-color-scheme`, `prefers-reduced-motion`, `pointer`, `any-pointer`, `hover`
/// - Range syntax: `(width >= 768px)`, `(400px <= width <= 1200px)`, `(width < 600px)`
pub fn evaluate_media_query_list(query_list: &str, env: &ViewportEnvironment) -> bool {
    let trimmed = query_list.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Comma-separated list: true if ANY query in the list matches.
    for query in split_top_level_commas(trimmed) {
        if evaluate_single_media_query(query.trim(), env) {
            return true;
        }
    }
    false
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn evaluate_single_media_query(query: &str, env: &ViewportEnvironment) -> bool {
    if query.is_empty() {
        return true;
    }
    let tokens = tokenize_media_expr(query);
    if tokens.is_empty() {
        return true;
    }
    let mut idx = 0usize;
    let mut negate_all = false;
    if tokens[idx].eq_ignore_ascii_case("not") {
        // Check if `not` is followed by a media type or a parenthesized condition.
        negate_all = true;
        idx += 1;
    } else if tokens[idx].eq_ignore_ascii_case("only") {
        idx += 1;
    }

    if idx < tokens.len() && !tokens[idx].starts_with('(') {
        let media_type = tokens[idx].to_ascii_lowercase();
        let type_matches = matches!(media_type.as_str(), "all" | "screen");
        idx += 1;
        if idx >= tokens.len() {
            return if negate_all { !type_matches } else { type_matches };
        }
        if tokens[idx].eq_ignore_ascii_case("and") {
            idx += 1;
        }
        let rest_ok = type_matches && evaluate_media_tokens(&tokens[idx..], env);
        return if negate_all { !rest_ok } else { rest_ok };
    }

    let res = evaluate_media_tokens(&tokens[idx..], env);
    if negate_all { !res } else { res }
}

fn tokenize_media_expr(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'(' {
            let start = i;
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'(' {
                    depth += 1;
                } else if bytes[i] == b')' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            out.push(input[start..i].to_string());
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'(' {
                i += 1;
            }
            out.push(input[start..i].to_string());
        }
    }
    out
}

fn evaluate_media_tokens(tokens: &[String], env: &ViewportEnvironment) -> bool {
    if tokens.is_empty() {
        return true;
    }
    // Split on top-level `or` first (lower precedence than `and`).
    let mut or_groups: Vec<&[String]> = Vec::new();
    let mut start = 0;
    for (i, tok) in tokens.iter().enumerate() {
        if tok.eq_ignore_ascii_case("or") {
            or_groups.push(&tokens[start..i]);
            start = i + 1;
        }
    }
    or_groups.push(&tokens[start..]);

    for group in or_groups {
        if evaluate_media_and_group(group, env) {
            return true;
        }
    }
    false
}

fn evaluate_media_and_group(tokens: &[String], env: &ViewportEnvironment) -> bool {
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].eq_ignore_ascii_case("and") {
            i += 1;
            continue;
        }
        let mut negate = false;
        if tokens[i].eq_ignore_ascii_case("not") {
            negate = true;
            i += 1;
            if i >= tokens.len() {
                return false;
            }
        }
        let val = evaluate_media_atom(&tokens[i], env);
        let effective = if negate { !val } else { val };
        if !effective {
            return false;
        }
        i += 1;
    }
    true
}

fn evaluate_media_atom(atom: &str, env: &ViewportEnvironment) -> bool {
    let trimmed = atom.trim();
    if let Some(inner) = trimmed.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        let inner_trimmed = inner.trim();
        // Nested boolean expression inside parentheses?
        if inner_trimmed.starts_with('(')
            || inner_trimmed
                .split_whitespace()
                .any(|w| w.eq_ignore_ascii_case("and") || w.eq_ignore_ascii_case("or"))
        {
            let sub_tokens = tokenize_media_expr(inner_trimmed);
            if sub_tokens.len() > 1 {
                return evaluate_media_tokens(&sub_tokens, env);
            }
        }
        return evaluate_media_feature(inner_trimmed, env);
    }
    false
}

fn evaluate_media_feature(feature: &str, env: &ViewportEnvironment) -> bool {
    // Check range syntax: e.g. `width >= 768px`, `400px <= width <= 1200px`
    if let Some((lhs, op, rhs)) = split_media_comparison(feature) {
        return evaluate_media_range(lhs, op, rhs, env);
    }

    let Some((name_raw, val_raw)) = feature.split_once(':') else {
        // Boolean media feature without value: e.g. `(hover)`, `(color)`
        let name = feature.trim().to_ascii_lowercase();
        return match name.as_str() {
            "color" | "grid" => true,
            "hover" => env.pointer == PointerType::Fine,
            _ => false,
        };
    };

    let name = name_raw.trim().to_ascii_lowercase();
    let val = val_raw.trim();

    match name.as_str() {
        "min-width" => parse_css_length_px(val, env).is_some_and(|px| env.viewport_width_px >= px),
        "max-width" => parse_css_length_px(val, env).is_some_and(|px| env.viewport_width_px <= px),
        "width" => parse_css_length_px(val, env)
            .is_some_and(|px| (env.viewport_width_px - px).abs() < 0.5),
        "min-height" => {
            parse_css_length_px(val, env).is_some_and(|px| env.viewport_height_px >= px)
        }
        "max-height" => {
            parse_css_length_px(val, env).is_some_and(|px| env.viewport_height_px <= px)
        }
        "height" => parse_css_length_px(val, env)
            .is_some_and(|px| (env.viewport_height_px - px).abs() < 0.5),
        "orientation" => {
            let want = val.to_ascii_lowercase();
            match want.as_str() {
                "portrait" => env.orientation() == MediaOrientation::Portrait,
                "landscape" => env.orientation() == MediaOrientation::Landscape,
                _ => false,
            }
        }
        "min-resolution" | "-webkit-min-device-pixel-ratio" => {
            parse_resolution_dppx(val).is_some_and(|r| env.device_pixel_ratio >= r)
        }
        "max-resolution" | "-webkit-max-device-pixel-ratio" => {
            parse_resolution_dppx(val).is_some_and(|r| env.device_pixel_ratio <= r)
        }
        "resolution" => parse_resolution_dppx(val)
            .is_some_and(|r| (env.device_pixel_ratio - r).abs() < 0.01),
        "prefers-color-scheme" => match val.to_ascii_lowercase().as_str() {
            "dark" => env.prefers_color_scheme == ColorSchemePreference::Dark,
            "light" => env.prefers_color_scheme == ColorSchemePreference::Light,
            _ => false,
        },
        "prefers-reduced-motion" => match val.to_ascii_lowercase().as_str() {
            "reduce" => env.prefers_reduced_motion,
            "no-preference" => !env.prefers_reduced_motion,
            _ => false,
        },
        "pointer" | "any-pointer" => match val.to_ascii_lowercase().as_str() {
            "fine" => env.pointer == PointerType::Fine,
            "coarse" => env.pointer == PointerType::Coarse,
            "none" => env.pointer == PointerType::None,
            _ => false,
        },
        "hover" => match val.to_ascii_lowercase().as_str() {
            "hover" => env.pointer == PointerType::Fine,
            "none" => env.pointer != PointerType::Fine,
            _ => false,
        },
        _ => false,
    }
}

fn split_media_comparison(expr: &str) -> Option<(&str, &str, &str)> {
    for op in [">=", "<=", "=", ">", "<"] {
        if let Some(pos) = expr.find(op) {
            let lhs = expr[..pos].trim();
            let rhs = expr[pos + op.len()..].trim();
            if !lhs.is_empty() && !rhs.is_empty() {
                return Some((lhs, op, rhs));
            }
        }
    }
    None
}

fn evaluate_media_range(lhs: &str, op: &str, rhs: &str, env: &ViewportEnvironment) -> bool {
    // Handle chained comparisons like `400px <= width <= 1200px`
    if let Some((mid, op2, rhs2)) = split_media_comparison(rhs) {
        return evaluate_media_range(lhs, op, mid, env)
            && evaluate_media_range(mid, op2, rhs2, env);
    }

    let lhs_lower = lhs.to_ascii_lowercase();
    let rhs_lower = rhs.to_ascii_lowercase();

    let (actual, target, cmp_op) = if let Some(val) = feature_numeric_value(&lhs_lower, env) {
        let Some(t) = parse_feature_threshold(&lhs_lower, rhs, env) else {
            return false;
        };
        (val, t, op)
    } else if let Some(val) = feature_numeric_value(&rhs_lower, env) {
        let Some(t) = parse_feature_threshold(&rhs_lower, lhs, env) else {
            return false;
        };
        let flipped = match op {
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            "=" => "=",
            _ => return false,
        };
        (val, t, flipped)
    } else {
        return false;
    };

    match cmp_op {
        "<" => actual < target,
        "<=" => actual <= target,
        ">" => actual > target,
        ">=" => actual >= target,
        "=" => (actual - target).abs() < 0.01,
        _ => false,
    }
}

fn feature_numeric_value(name: &str, env: &ViewportEnvironment) -> Option<f32> {
    match name {
        "width" => Some(env.viewport_width_px),
        "height" => Some(env.viewport_height_px),
        "resolution" => Some(env.device_pixel_ratio),
        _ => None,
    }
}

fn parse_feature_threshold(feature: &str, val: &str, env: &ViewportEnvironment) -> Option<f32> {
    match feature {
        "width" | "height" => parse_css_length_px(val, env),
        "resolution" => parse_resolution_dppx(val),
        _ => None,
    }
}

fn parse_resolution_dppx(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(num) = s.strip_suffix("dppx") {
        num.trim().parse::<f32>().ok()
    } else if let Some(num) = s.strip_suffix("dpi") {
        num.trim().parse::<f32>().ok().map(|dpi| dpi / 96.0)
    } else if let Some(num) = s.strip_suffix("dpcm") {
        num.trim().parse::<f32>().ok().map(|dpcm| dpcm * 2.54 / 96.0)
    } else if let Some(num) = s.strip_suffix('x') {
        num.trim().parse::<f32>().ok()
    } else {
        s.parse::<f32>().ok()
    }
}

/// Parses a CSS length or `calc(...)` / `min(...)` / `max(...)` / `clamp(...)` expression
/// into CSS pixels relative to `env`.
pub fn parse_css_length_px(raw: &str, env: &ViewportEnvironment) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("0") {
        return Some(0.0);
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(inner) = strip_css_fn(&lower, "calc(") {
        return eval_calc_expr(inner, env);
    }
    if let Some(inner) = strip_css_fn(&lower, "min(") {
        let mut best: Option<f32> = None;
        for arg in split_top_level_commas(inner) {
            let v = eval_calc_expr(arg, env)?;
            best = Some(match best {
                Some(b) => b.min(v),
                None => v,
            });
        }
        return best;
    }
    if let Some(inner) = strip_css_fn(&lower, "max(") {
        let mut best: Option<f32> = None;
        for arg in split_top_level_commas(inner) {
            let v = eval_calc_expr(arg, env)?;
            best = Some(match best {
                Some(b) => b.max(v),
                None => v,
            });
        }
        return best;
    }
    if let Some(inner) = strip_css_fn(&lower, "clamp(") {
        let args = split_top_level_commas(inner);
        if args.len() != 3 {
            return None;
        }
        let min_v = eval_calc_expr(args[0], env)?;
        let val_v = eval_calc_expr(args[1], env)?;
        let max_v = eval_calc_expr(args[2], env)?;
        return Some(val_v.clamp(min_v, max_v));
    }

    parse_single_css_length(&lower, env)
}

fn strip_css_fn<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.strip_prefix(prefix)?.strip_suffix(')')
}

fn parse_single_css_length(s: &str, env: &ViewportEnvironment) -> Option<f32> {
    let s = s.trim();
    if s == "0" {
        return Some(0.0);
    }
    let units: &[(&str, f32)] = &[
        ("px", 1.0),
        ("vw", env.viewport_width_px / 100.0),
        ("vi", env.viewport_width_px / 100.0),
        ("vh", env.viewport_height_px / 100.0),
        ("vb", env.viewport_height_px / 100.0),
        (
            "vmin",
            env.viewport_width_px.min(env.viewport_height_px) / 100.0,
        ),
        (
            "vmax",
            env.viewport_width_px.max(env.viewport_height_px) / 100.0,
        ),
        ("rem", env.root_font_size_px),
        ("em", env.root_font_size_px),
        ("ch", env.root_font_size_px * 0.5),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("q", 96.0 / 101.6),
        ("%", env.viewport_width_px / 100.0),
    ];
    for (unit, factor) in units {
        if let Some(num_str) = s.strip_suffix(unit) {
            let val = num_str.trim().parse::<f32>().ok()?;
            return Some(val * factor);
        }
    }
    None
}

fn eval_calc_expr(expr: &str, env: &ViewportEnvironment) -> Option<f32> {
    let mut parser = CalcParser {
        input: expr.trim(),
        pos: 0,
        env,
    };
    let val = parser.parse_add_sub()?;
    parser.skip_ws();
    if parser.pos < parser.input.len() {
        return None;
    }
    Some(val)
}

struct CalcParser<'a> {
    input: &'a str,
    pos: usize,
    env: &'a ViewportEnvironment,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn parse_add_sub(&mut self) -> Option<f32> {
        let mut lhs = self.parse_mul_div()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    lhs += self.parse_mul_div()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    lhs -= self.parse_mul_div()?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_mul_div(&mut self) -> Option<f32> {
        let mut lhs = self.parse_primary()?;
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    lhs *= self.parse_primary()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_primary()?;
                    if rhs.abs() < f32::EPSILON {
                        return None;
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_primary(&mut self) -> Option<f32> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let val = self.parse_add_sub()?;
            self.skip_ws();
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return Some(val);
        }

        let start = self.pos;
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while self.pos < self.input.len() {
            let b = self.input.as_bytes()[self.pos];
            if b.is_ascii_alphanumeric() || b == b'.' || b == b'%' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let token = &self.input[start..self.pos];
        if token.is_empty() {
            return None;
        }
        if let Ok(plain_num) = token.parse::<f32>() {
            return Some(plain_num);
        }
        parse_single_css_length(token, self.env)
    }
}

/// Evaluates an HTML `sizes` attribute against `env`, returning the effective source size in CSS px.
///
/// Per HTML Living Standard §4.8.4.3.2, defaults to `100vw` when `sizes` is absent or no
/// media condition matches.
pub fn evaluate_sizes_attr(sizes_attr: Option<&str>, env: &ViewportEnvironment) -> f32 {
    let Some(raw) = sizes_attr.map(str::trim).filter(|s| !s.is_empty()) else {
        return env.viewport_width_px.max(1.0);
    };

    for entry in split_top_level_commas(raw) {
        let item = entry.trim();
        if item.is_empty() {
            continue;
        }
        if let Some((cond, len_str)) = split_size_condition_and_length(item) {
            if evaluate_media_query_list(cond, env)
                && let Some(px) = parse_css_length_px(len_str, env)
                && px >= 0.0
            {
                return px.max(1.0);
            }
        } else if let Some(px) = parse_css_length_px(item, env)
            && px >= 0.0
        {
            return px.max(1.0);
        }
    }

    env.viewport_width_px.max(1.0)
}

fn split_size_condition_and_length(item: &str) -> Option<(&str, &str)> {
    // A <source-size> has a media condition ending with ')' (or 'not (...)' / 'screen and (...)'),
    // followed by whitespace and a <source-size-value>.
    let mut depth = 0usize;
    let mut last_close_paren: Option<usize> = None;
    for (i, ch) in item.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    last_close_paren = Some(i);
                }
            }
            _ => {}
        }
    }

    // If the entire item starts with `calc(`, `min(`, `max(`, `clamp(`, it is a length, not a condition.
    let lower = item.to_ascii_lowercase();
    if lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp(")
    {
        return None;
    }

    let close_idx = last_close_paren?;
    let after = item[close_idx + 1..].trim();
    if after.is_empty() {
        return None;
    }
    let cond = item[..=close_idx].trim();
    Some((cond, after))
}

// ============================================================================
// Section 3: `SrcsetSelector` (L-13)
// ============================================================================

/// Candidate selection policy for `SrcsetSelector`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionPolicy {
    /// Chromium/Blink-compatible geometric-mean density matching.
    #[default]
    BestFitGeometricMean,
    /// Smallest candidate whose effective density is `>= dpr` (or largest available).
    SmallestAtLeastDpr,
    /// Closest candidate by absolute density difference.
    ClosestDensity,
    /// Low-bandwidth mode: prefer the smallest readable candidate (`>= 1.0x` when available).
    SaveDataLowRes,
}

/// A `<source>` element inside a `<picture>` container.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PictureSource {
    pub srcset: Option<String>,
    pub sizes: Option<String>,
    pub media: Option<String>,
    pub mime_type: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Input descriptor for selecting the best image candidate for an `<img>` or `<picture>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImgCandidateInput {
    pub src: Option<String>,
    pub srcset: Option<String>,
    pub sizes: Option<String>,
    pub sources: Vec<PictureSource>,
    pub width_attr: Option<u32>,
    pub height_attr: Option<u32>,
}

/// Explains why a particular candidate URL was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    PictureSourceSrcset,
    ImgSrcset,
    ImgFallbackSrc,
}

/// Result of `SrcsetSelector` candidate selection.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedImageCandidate {
    pub url: String,
    pub effective_density: f32,
    pub intrinsic_width: Option<u32>,
    pub matched_source_index: Option<usize>,
    pub matched_mime_type: Option<String>,
    pub source_size_px: f32,
    pub reason: SelectionReason,
}

/// HTML `srcset` (`w` & `x` descriptors) + `sizes` + `<picture><source>` selector (L-13).
#[derive(Debug, Clone)]
pub struct SrcsetSelector {
    pub policy: SelectionPolicy,
    pub base_url: Option<String>,
}

impl Default for SrcsetSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl SrcsetSelector {
    /// Creates a `SrcsetSelector` with Blink-compatible `BestFitGeometricMean` policy.
    pub fn new() -> Self {
        Self {
            policy: SelectionPolicy::BestFitGeometricMean,
            base_url: None,
        }
    }

    /// Creates a `SrcsetSelector` with an explicit policy and optional base URL for resolution.
    pub fn with_policy(policy: SelectionPolicy, base_url: Option<String>) -> Self {
        Self { policy, base_url }
    }

    /// Selects the optimal image candidate for `input` under `env`.
    pub fn select_for_img(
        &self,
        input: &ImgCandidateInput,
        env: &ViewportEnvironment,
    ) -> Option<SelectedImageCandidate> {
        let effective_policy = if env.save_data {
            SelectionPolicy::SaveDataLowRes
        } else {
            self.policy
        };

        // 1. Evaluate `<picture><source>` elements in document order.
        for (idx, source) in input.sources.iter().enumerate() {
            if let Some(ref mime) = source.mime_type
                && !env.supported_formats.supports_mime(mime)
            {
                continue;
            }
            if let Some(ref media) = source.media
                && !evaluate_media_query_list(media, env)
            {
                continue;
            }
            if let Some(ref srcset) = source.srcset {
                let effective_sizes = source.sizes.as_deref().or(input.sizes.as_deref());
                let source_size_px = evaluate_sizes_attr(effective_sizes, env);
                let candidates = parse_srcset(srcset);
                if let Some((cand, density)) =
                    select_candidate_from_parsed(&candidates, source_size_px, env.device_pixel_ratio, effective_policy)
                {
                    return Some(SelectedImageCandidate {
                        url: self.maybe_resolve(&cand.url),
                        effective_density: density,
                        intrinsic_width: cand.width.or(source.width),
                        matched_source_index: Some(idx),
                        matched_mime_type: source.mime_type.clone(),
                        source_size_px,
                        reason: SelectionReason::PictureSourceSrcset,
                    });
                }
            }
        }

        // 2. Evaluate `<img>` `srcset` + `sizes` + `src`.
        let source_size_px = evaluate_sizes_attr(input.sizes.as_deref(), env);
        if let Some(ref srcset) = input.srcset {
            let mut candidates = parse_srcset(srcset);
            // If `src` is present and no 1x / w candidate duplicates it, HTML allows `src` as 1x fallback
            // only when `srcset` has no `w` descriptors and no `1x` descriptor; otherwise `src` is fallback.
            let has_width_descriptors = candidates.iter().any(|c| c.width.is_some());
            if !has_width_descriptors
                && let Some(ref src) = input.src
                && !src.trim().is_empty()
                && !candidates.iter().any(|c| c.density == Some(1.0) || (c.density.is_none() && c.width.is_none()))
            {
                candidates.push(SrcsetCandidate {
                    url: src.trim().to_string(),
                    width: None,
                    density: Some(1.0),
                });
            }
            if let Some((cand, density)) =
                select_candidate_from_parsed(&candidates, source_size_px, env.device_pixel_ratio, effective_policy)
            {
                return Some(SelectedImageCandidate {
                    url: self.maybe_resolve(&cand.url),
                    effective_density: density,
                    intrinsic_width: cand.width.or(input.width_attr),
                    matched_source_index: None,
                    matched_mime_type: None,
                    source_size_px,
                    reason: SelectionReason::ImgSrcset,
                });
            }
        }

        // 3. Fallback to `<img>` `src`.
        input
            .src
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SelectedImageCandidate {
                url: self.maybe_resolve(s),
                effective_density: 1.0,
                intrinsic_width: input.width_attr,
                matched_source_index: None,
                matched_mime_type: None,
                source_size_px,
                reason: SelectionReason::ImgFallbackSrc,
            })
    }

    /// Convenience helper for selecting from raw `srcset`, `sizes`, and `src` strings.
    pub fn select_from_srcset(
        &self,
        srcset: &str,
        sizes: Option<&str>,
        fallback_src: Option<&str>,
        env: &ViewportEnvironment,
    ) -> Option<SelectedImageCandidate> {
        let input = ImgCandidateInput {
            src: fallback_src.map(str::to_string),
            srcset: Some(srcset.to_string()),
            sizes: sizes.map(str::to_string),
            ..Default::default()
        };
        self.select_for_img(&input, env)
    }

    /// Selects from a parsed `DomTree` `<img>` element, including enclosing `<picture><source>` siblings.
    pub fn select_from_dom_img(
        &self,
        dom: &DomTree,
        img_id: NodeId,
        env: &ViewportEnvironment,
    ) -> Option<SelectedImageCandidate> {
        let mut sources = Vec::new();
        if let Some(parent) = dom.parent(img_id)
            && dom
                .tag_name(parent)
                .is_some_and(|t| t.eq_ignore_ascii_case("picture"))
        {
            for child in dom.children(parent) {
                if child == img_id {
                    break;
                }
                if dom
                    .tag_name(child)
                    .is_some_and(|t| t.eq_ignore_ascii_case("source"))
                {
                    sources.push(PictureSource {
                        srcset: dom.get_attribute(child, "srcset").map(str::to_string),
                        sizes: dom.get_attribute(child, "sizes").map(str::to_string),
                        media: dom.get_attribute(child, "media").map(str::to_string),
                        mime_type: dom.get_attribute(child, "type").map(str::to_string),
                        width: dom
                            .get_attribute(child, "width")
                            .and_then(|v| v.trim().parse().ok()),
                        height: dom
                            .get_attribute(child, "height")
                            .and_then(|v| v.trim().parse().ok()),
                    });
                }
            }
        }

        let input = ImgCandidateInput {
            src: dom.get_attribute(img_id, "src").map(str::to_string),
            srcset: dom.get_attribute(img_id, "srcset").map(str::to_string),
            sizes: dom.get_attribute(img_id, "sizes").map(str::to_string),
            sources,
            width_attr: dom
                .get_attribute(img_id, "width")
                .and_then(|v| v.trim().parse().ok()),
            height_attr: dom
                .get_attribute(img_id, "height")
                .and_then(|v| v.trim().parse().ok()),
        };
        self.select_for_img(&input, env)
    }

    /// Selects the best candidate URL for a `PreloadResource` that carries `srcset` candidates.
    pub fn select_for_preload_resource(
        &self,
        res: &PreloadResource,
        sizes: Option<&str>,
        env: &ViewportEnvironment,
    ) -> Option<SelectedImageCandidate> {
        if res.srcset.is_empty() {
            return Some(SelectedImageCandidate {
                url: self.maybe_resolve(&res.url),
                effective_density: 1.0,
                intrinsic_width: None,
                matched_source_index: None,
                matched_mime_type: None,
                source_size_px: evaluate_sizes_attr(sizes, env),
                reason: SelectionReason::ImgFallbackSrc,
            });
        }
        let source_size_px = evaluate_sizes_attr(sizes, env);
        let policy = if env.save_data {
            SelectionPolicy::SaveDataLowRes
        } else {
            self.policy
        };
        if let Some((cand, density)) =
            select_candidate_from_parsed(&res.srcset, source_size_px, env.device_pixel_ratio, policy)
        {
            return Some(SelectedImageCandidate {
                url: self.maybe_resolve(&cand.url),
                effective_density: density,
                intrinsic_width: cand.width,
                matched_source_index: None,
                matched_mime_type: None,
                source_size_px,
                reason: SelectionReason::ImgSrcset,
            });
        }
        None
    }

    fn maybe_resolve(&self, url: &str) -> String {
        match self.base_url {
            Some(ref base) => resolve_url(base, url),
            None => url.to_string(),
        }
    }
}

fn select_candidate_from_parsed(
    candidates: &[SrcsetCandidate],
    source_size_px: f32,
    dpr: f32,
    policy: SelectionPolicy,
) -> Option<(SrcsetCandidate, f32)> {
    let target_dpr = if dpr.is_finite() && dpr > 0.0 {
        dpr
    } else {
        1.0
    };
    let size_px = if source_size_px.is_finite() && source_size_px > 0.0 {
        source_size_px
    } else {
        1.0
    };

    let mut scored: Vec<(usize, f32)> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| !c.url.trim().is_empty())
        .map(|(idx, c)| {
            let density = if let Some(w) = c.width {
                (w as f32) / size_px
            } else if let Some(d) = c.density {
                if d.is_finite() && d > 0.0 { d } else { 1.0 }
            } else {
                1.0
            };
            (idx, density)
        })
        .collect();

    if scored.is_empty() {
        return None;
    }

    // Sort ascending by effective density (preserving document order on ties).
    scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal));

    let chosen_pos = match policy {
        SelectionPolicy::SaveDataLowRes => {
            scored
                .iter()
                .position(|(_, d)| *d >= 1.0)
                .unwrap_or(0)
        }
        SelectionPolicy::SmallestAtLeastDpr => {
            scored
                .iter()
                .position(|(_, d)| *d >= target_dpr)
                .unwrap_or(scored.len() - 1)
        }
        SelectionPolicy::ClosestDensity => {
            let mut best_pos = 0;
            let mut best_diff = f32::INFINITY;
            for (pos, (_, d)) in scored.iter().enumerate() {
                let diff = (*d - target_dpr).abs();
                if diff < best_diff {
                    best_diff = diff;
                    best_pos = pos;
                }
            }
            best_pos
        }
        SelectionPolicy::BestFitGeometricMean => {
            // Blink's `BestFit` algorithm:
            // Find the first candidate with density >= target_dpr.
            // Compare it with the candidate immediately below it using geometric mean:
            // if target_dpr <= sqrt(low * high), pick low; otherwise pick high.
            match scored.iter().position(|(_, d)| *d >= target_dpr) {
                Some(0) => 0,
                Some(high_pos) => {
                    let low_d = scored[high_pos - 1].1;
                    let high_d = scored[high_pos].1;
                    let geom_mean = (low_d * high_d).sqrt();
                    if target_dpr <= geom_mean {
                        high_pos - 1
                    } else {
                        high_pos
                    }
                }
                None => scored.len() - 1,
            }
        }
    };

    let (orig_idx, density) = scored[chosen_pos];
    Some((candidates[orig_idx].clone(), density))
}

// ============================================================================
// Section 4: `CssImportScanner` & `CssImportCoordinator` (L-04)
// ============================================================================

/// Kind of subresource discovered inside a CSS stylesheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssDiscoveredKind {
    /// `@import url(...)` or `@import "..."` nested stylesheet.
    ImportStylesheet,
    /// `@font-face { src: url(...) }` web font asset.
    FontFace,
    /// `url(...)` inside a style rule (e.g., `background-image`, `mask-image`).
    BackgroundImage,
}

/// Recognized web font format hint from `format("woff2")` or file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FontFormat {
    Woff2,
    Woff,
    TrueType,
    OpenType,
    EmbeddedOpenType,
    Svg,
    Unknown,
}

impl FontFormat {
    /// Infers font format from CSS `format(...)` token or URL extension.
    pub fn detect(format_hint: Option<&str>, url: &str) -> Self {
        if let Some(hint) = format_hint {
            let h = hint.trim().trim_matches(|c| c == '\'' || c == '"').to_ascii_lowercase();
            match h.as_str() {
                "woff2" => return Self::Woff2,
                "woff" => return Self::Woff,
                "truetype" | "ttf" => return Self::TrueType,
                "opentype" | "otf" => return Self::OpenType,
                "embedded-opentype" | "eot" => return Self::EmbeddedOpenType,
                "svg" => return Self::Svg,
                _ => {}
            }
        }
        let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
        if path.ends_with(".woff2") {
            Self::Woff2
        } else if path.ends_with(".woff") {
            Self::Woff
        } else if path.ends_with(".ttf") {
            Self::TrueType
        } else if path.ends_with(".otf") {
            Self::OpenType
        } else if path.ends_with(".eot") {
            Self::EmbeddedOpenType
        } else if path.ends_with(".svg") {
            Self::Svg
        } else {
            Self::Unknown
        }
    }

    /// Preference score (higher = better; `woff2` is preferred over `woff`, `ttf`, `eot`).
    pub fn preference_score(self) -> u8 {
        match self {
            Self::Woff2 => 6,
            Self::Woff => 5,
            Self::OpenType => 4,
            Self::TrueType => 3,
            Self::Unknown => 2,
            Self::Svg => 1,
            Self::EmbeddedOpenType => 0,
        }
    }
}

/// Metadata extracted from a `@font-face` rule for smarter font preloading.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FontFaceMetadata {
    pub font_family: Option<String>,
    pub font_weight: Option<String>,
    pub font_style: Option<String>,
    pub font_display: Option<String>,
    pub unicode_range: Option<String>,
    pub format: Option<FontFormat>,
}

/// A subresource discovered by `CssImportScanner`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CssDiscoveredResource {
    pub kind: CssDiscoveredKind,
    pub url: CanonicalUrl,
    pub parent_stylesheet: String,
    pub depth: usize,
    pub media: Option<String>,
    pub layer: Option<String>,
    pub font_metadata: Option<FontFaceMetadata>,
}

/// Configuration for `CssImportScanner`.
#[derive(Debug, Clone, Copy)]
pub struct CssScannerConfig {
    /// Emit `BackgroundImage` discoveries for `url(...)` inside regular CSS rules.
    pub scan_background_urls: bool,
    /// Maximum `@import` nesting depth to guard against recursive `@import` loops.
    pub max_import_depth: usize,
    /// Only emit the highest-preference font URL per `@font-face` rule (e.g. `woff2` over `ttf`).
    pub select_best_font_per_face: bool,
}

impl Default for CssScannerConfig {
    fn default() -> Self {
        Self {
            scan_background_urls: true,
            max_import_depth: 16,
            select_best_font_per_face: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CssLexState {
    Normal,
    InComment,
    InCommentMaybeEnd,
    InString { quote: char, escaped: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CssRuleCapture {
    None,
    AtImport,
    AtFontFacePrelude,
    AtFontFaceBody,
}

/// Incremental, chunk-safe CSS `@import` and `@font-face` `src: url(...)` scanner (L-04).
///
/// Discovers nested stylesheets and web font URLs as soon as CSS response chunks arrive,
/// eliminating serial stylesheet fetch waterfalls.
#[derive(Debug, Clone)]
pub struct CssImportScanner {
    stylesheet_url: String,
    depth: usize,
    config: CssScannerConfig,
    lex_state: CssLexState,
    rule_capture: CssRuleCapture,
    brace_depth: usize,
    seen_qualified_rule: bool,
    at_keyword_buf: String,
    reading_at_keyword: bool,
    capture_buf: String,
    url_fn_buf: String,
    in_url_fn: bool,
    url_fn_paren_depth: usize,
    seen_keys: HashSet<String>,
    pending_at_prefix: bool,
    finished: bool,
}

impl CssImportScanner {
    /// Creates a new incremental CSS scanner for a stylesheet at `stylesheet_url`.
    pub fn new(stylesheet_url: impl Into<String>, depth: usize, config: CssScannerConfig) -> Self {
        Self {
            stylesheet_url: stylesheet_url.into(),
            depth,
            config,
            lex_state: CssLexState::Normal,
            rule_capture: CssRuleCapture::None,
            brace_depth: 0,
            seen_qualified_rule: false,
            at_keyword_buf: String::new(),
            reading_at_keyword: false,
            capture_buf: String::new(),
            url_fn_buf: String::new(),
            in_url_fn: false,
            url_fn_paren_depth: 0,
            seen_keys: HashSet::new(),
            pending_at_prefix: false,
            finished: false,
        }
    }

    /// Returns the base URL of the stylesheet being scanned.
    pub fn stylesheet_url(&self) -> &str {
        &self.stylesheet_url
    }

    /// Returns the `@import` nesting depth of this stylesheet.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Feeds an incremental CSS text chunk and returns all newly discovered resources.
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<CssDiscoveredResource> {
        let mut discovered = Vec::new();
        if self.finished || chunk.is_empty() {
            return discovered;
        }

        for ch in chunk.chars() {
            match self.lex_state {
                CssLexState::InComment => {
                    if ch == '*' {
                        self.lex_state = CssLexState::InCommentMaybeEnd;
                    }
                    continue;
                }
                CssLexState::InCommentMaybeEnd => {
                    if ch == '/' {
                        self.lex_state = CssLexState::Normal;
                    } else if ch != '*' {
                        self.lex_state = CssLexState::InComment;
                    }
                    continue;
                }
                CssLexState::InString { quote, escaped } => {
                    if escaped {
                        self.push_active_char(ch);
                        self.lex_state = CssLexState::InString {
                            quote,
                            escaped: false,
                        };
                    } else if ch == '\\' {
                        self.push_active_char(ch);
                        self.lex_state = CssLexState::InString {
                            quote,
                            escaped: true,
                        };
                    } else if ch == quote {
                        self.push_active_char(ch);
                        self.lex_state = CssLexState::Normal;
                    } else {
                        self.push_active_char(ch);
                    }
                    continue;
                }
                CssLexState::Normal => {}
            }

            // Detect comment start (`/*`) when not in string.
            if self.pending_at_prefix {
                self.pending_at_prefix = false;
                if ch == '*' {
                    // Remove the tentative `/` pushed earlier if any.
                    self.pop_active_slash();
                    self.lex_state = CssLexState::InComment;
                    continue;
                }
            }

            if ch == '/' {
                self.pending_at_prefix = true;
                self.push_active_char(ch);
                continue;
            }

            if ch == '\'' || ch == '"' {
                self.push_active_char(ch);
                self.lex_state = CssLexState::InString {
                    quote: ch,
                    escaped: false,
                };
                continue;
            }

            self.process_normal_char(ch, &mut discovered);
        }

        discovered
    }

    /// Marks the end of the CSS stream and flushes any trailing unterminated rule.
    pub fn finish(&mut self) -> Vec<CssDiscoveredResource> {
        let mut discovered = Vec::new();
        if self.finished {
            return discovered;
        }
        self.finished = true;
        if self.rule_capture == CssRuleCapture::AtImport && !self.capture_buf.trim().is_empty() {
            let stmt = std::mem::take(&mut self.capture_buf);
            self.emit_import_rule(&stmt, &mut discovered);
        } else if self.rule_capture == CssRuleCapture::AtFontFaceBody
            && !self.capture_buf.trim().is_empty()
        {
            let body = std::mem::take(&mut self.capture_buf);
            self.emit_font_face_rule(&body, &mut discovered);
        }
        self.rule_capture = CssRuleCapture::None;
        discovered
    }

    fn push_active_char(&mut self, ch: char) {
        if self.rule_capture != CssRuleCapture::None {
            self.capture_buf.push(ch);
        } else if self.in_url_fn {
            self.url_fn_buf.push(ch);
        }
    }

    fn pop_active_slash(&mut self) {
        if self.rule_capture != CssRuleCapture::None {
            if self.capture_buf.ends_with('/') {
                self.capture_buf.pop();
            }
        } else if self.in_url_fn && self.url_fn_buf.ends_with('/') {
            self.url_fn_buf.pop();
        }
    }

    fn process_normal_char(&mut self, ch: char, discovered: &mut Vec<CssDiscoveredResource>) {
        // Track `@keyword` at top-level or nested at-rules.
        if self.rule_capture == CssRuleCapture::None {
            if self.reading_at_keyword {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    self.at_keyword_buf.push(ch);
                    return;
                }
                self.reading_at_keyword = false;
                let kw = self.at_keyword_buf.to_ascii_lowercase();
                self.at_keyword_buf.clear();
                match kw.as_str() {
                    "import" => {
                        self.rule_capture = CssRuleCapture::AtImport;
                        self.capture_buf.clear();
                        self.capture_buf.push(ch);
                        if ch == ';' {
                            let stmt = std::mem::take(&mut self.capture_buf);
                            self.rule_capture = CssRuleCapture::None;
                            self.emit_import_rule(&stmt, discovered);
                        }
                        return;
                    }
                    "font-face" => {
                        self.rule_capture = CssRuleCapture::AtFontFacePrelude;
                        self.capture_buf.clear();
                        if ch == '{' {
                            self.brace_depth += 1;
                            self.rule_capture = CssRuleCapture::AtFontFaceBody;
                        }
                        return;
                    }
                    _ => {}
                }
            }

            if ch == '@' {
                self.reading_at_keyword = true;
                self.at_keyword_buf.clear();
                return;
            }

            if ch == '{' {
                self.brace_depth += 1;
                self.seen_qualified_rule = true;
            } else if ch == '}' {
                self.brace_depth = self.brace_depth.saturating_sub(1);
            }

            // Optional background `url(...)` scanning inside style rules.
            if self.config.scan_background_urls && self.brace_depth > 0 {
                self.track_inline_url_fn(ch, discovered);
            }
            return;
        }

        match self.rule_capture {
            CssRuleCapture::AtImport => {
                if ch == ';' || ch == '{' {
                    let stmt = std::mem::take(&mut self.capture_buf);
                    self.rule_capture = CssRuleCapture::None;
                    if ch == '{' {
                        self.brace_depth += 1;
                    }
                    self.emit_import_rule(&stmt, discovered);
                } else {
                    self.capture_buf.push(ch);
                }
            }
            CssRuleCapture::AtFontFacePrelude => {
                if ch == '{' {
                    self.brace_depth += 1;
                    self.capture_buf.clear();
                    self.rule_capture = CssRuleCapture::AtFontFaceBody;
                } else if ch == ';' {
                    self.capture_buf.clear();
                    self.rule_capture = CssRuleCapture::None;
                }
            }
            CssRuleCapture::AtFontFaceBody => {
                if ch == '{' {
                    self.brace_depth += 1;
                    self.capture_buf.push(ch);
                } else if ch == '}' {
                    self.brace_depth = self.brace_depth.saturating_sub(1);
                    let body = std::mem::take(&mut self.capture_buf);
                    self.rule_capture = CssRuleCapture::None;
                    self.emit_font_face_rule(&body, discovered);
                } else {
                    self.capture_buf.push(ch);
                }
            }
            CssRuleCapture::None => {}
        }
    }

    fn track_inline_url_fn(&mut self, ch: char, discovered: &mut Vec<CssDiscoveredResource>) {
        if self.in_url_fn {
            if ch == '(' {
                self.url_fn_paren_depth += 1;
                self.url_fn_buf.push(ch);
            } else if ch == ')' {
                self.url_fn_paren_depth = self.url_fn_paren_depth.saturating_sub(1);
                if self.url_fn_paren_depth == 0 {
                    let raw = std::mem::take(&mut self.url_fn_buf);
                    self.in_url_fn = false;
                    let cleaned = unquote_css_url(&raw);
                    if is_fetchable_url(&cleaned) {
                        self.push_unique_resource(
                            CssDiscoveredKind::BackgroundImage,
                            &cleaned,
                            None,
                            None,
                            None,
                            discovered,
                        );
                    }
                } else {
                    self.url_fn_buf.push(ch);
                }
            } else {
                self.url_fn_buf.push(ch);
            }
            return;
        }

        self.url_fn_buf.push(ch);
        if self.url_fn_buf.len() > 8 {
            let drain_to = self.url_fn_buf.len() - 8;
            if self.url_fn_buf.is_char_boundary(drain_to) {
                self.url_fn_buf.drain(..drain_to);
            }
        }
        let lower = self.url_fn_buf.to_ascii_lowercase();
        if lower.ends_with("url(") {
            let prefix_len = lower.len() - 4;
            let prev_ok = prefix_len == 0
                || !lower.as_bytes()[prefix_len - 1].is_ascii_alphanumeric()
                    && lower.as_bytes()[prefix_len - 1] != b'-';
            if prev_ok {
                self.in_url_fn = true;
                self.url_fn_paren_depth = 1;
                self.url_fn_buf.clear();
            }
        }
    }

    fn emit_import_rule(&mut self, stmt: &str, discovered: &mut Vec<CssDiscoveredResource>) {
        if self.depth >= self.config.max_import_depth {
            return;
        }
        let trimmed = stmt.trim().trim_end_matches(';').trim();
        if trimmed.is_empty() {
            return;
        }

        let (raw_url, rest) = if let Some(after_url) = strip_ascii_prefix_ci(trimmed, "url(") {
            let Some(close) = find_matching_paren(after_url) else {
                return;
            };
            (unquote_css_url(&after_url[..close]), after_url[close + 1..].trim())
        } else if trimmed.starts_with('"') || trimmed.starts_with('\'') {
            let quote = trimmed.chars().next().unwrap_or('"');
            let Some((inside, after)) = extract_quoted_string(trimmed, quote) else {
                return;
            };
            (inside, after.trim())
        } else {
            return;
        };

        if !is_fetchable_url(&raw_url) {
            return;
        }

        let (layer, media) = parse_import_modifiers(rest);
        self.push_unique_resource(
            CssDiscoveredKind::ImportStylesheet,
            &raw_url,
            media,
            layer,
            None,
            discovered,
        );
    }

    fn emit_font_face_rule(&mut self, body: &str, discovered: &mut Vec<CssDiscoveredResource>) {
        let mut meta = FontFaceMetadata::default();
        let mut src_candidates: Vec<(String, FontFormat)> = Vec::new();

        for decl in split_css_declarations(body) {
            let Some((prop_raw, val_raw)) = decl.split_once(':') else {
                continue;
            };
            let prop = prop_raw.trim().to_ascii_lowercase();
            let val = val_raw.trim();
            match prop.as_str() {
                "font-family" => meta.font_family = Some(unquote_css_url(val)),
                "font-weight" => meta.font_weight = Some(val.to_string()),
                "font-style" => meta.font_style = Some(val.to_string()),
                "font-display" => meta.font_display = Some(val.to_string()),
                "unicode-range" => meta.unicode_range = Some(val.to_string()),
                "src" => {
                    for entry in split_top_level_commas(val) {
                        if let Some((url, fmt)) = parse_font_src_entry(entry) {
                            src_candidates.push((url, fmt));
                        }
                    }
                }
                _ => {}
            }
        }

        if src_candidates.is_empty() {
            return;
        }

        if self.config.select_best_font_per_face {
            // Pick highest-preference format (e.g. woff2 > woff > otf > ttf), preserving order on ties.
            let mut best_idx = 0usize;
            let mut best_score = src_candidates[0].1.preference_score();
            for (idx, (_, fmt)) in src_candidates.iter().enumerate().skip(1) {
                let score = fmt.preference_score();
                if score > best_score {
                    best_score = score;
                    best_idx = idx;
                }
            }
            let (url, fmt) = &src_candidates[best_idx];
            let mut face_meta = meta;
            face_meta.format = Some(*fmt);
            self.push_unique_resource(
                CssDiscoveredKind::FontFace,
                url,
                None,
                None,
                Some(face_meta),
                discovered,
            );
        } else {
            for (url, fmt) in src_candidates {
                let mut face_meta = meta.clone();
                face_meta.format = Some(fmt);
                self.push_unique_resource(
                    CssDiscoveredKind::FontFace,
                    &url,
                    None,
                    None,
                    Some(face_meta),
                    discovered,
                );
            }
        }
    }

    fn push_unique_resource(
        &mut self,
        kind: CssDiscoveredKind,
        raw_url: &str,
        media: Option<String>,
        layer: Option<String>,
        font_metadata: Option<FontFaceMetadata>,
        discovered: &mut Vec<CssDiscoveredResource>,
    ) {
        let canonical = canonicalize_url(&self.stylesheet_url, raw_url);
        if !self.seen_keys.insert(canonical.dedup_key.clone()) {
            return;
        }
        discovered.push(CssDiscoveredResource {
            kind,
            url: canonical,
            parent_stylesheet: self.stylesheet_url.clone(),
            depth: if kind == CssDiscoveredKind::ImportStylesheet {
                self.depth + 1
            } else {
                self.depth
            },
            media,
            layer,
            font_metadata,
        });
    }
}

fn strip_ascii_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    let (head, tail) = s.split_at(prefix.len());
    if head.eq_ignore_ascii_case(prefix) {
        Some(tail)
    } else {
        None
    }
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
        } else if ch == '\'' || ch == '"' {
            in_quote = Some(ch);
        } else if ch == ')' {
            return Some(idx);
        }
    }
    None
}

fn extract_quoted_string(s: &str, quote: char) -> Option<(String, &str)> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if first != quote {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return Some((out, &s[idx + ch.len_utf8()..]));
        } else {
            out.push(ch);
        }
    }
    None
}

fn unquote_css_url(raw: &str) -> String {
    let t = raw.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].trim().to_string()
    } else {
        t.to_string()
    }
}

fn parse_import_modifiers(rest: &str) -> (Option<String>, Option<String>) {
    let mut s = rest.trim();
    if s.is_empty() {
        return (None, None);
    }
    let mut layer = None;
    if let Some(after) = strip_ascii_prefix_ci(s, "layer(")
        && let Some(close) = find_matching_paren(after)
    {
        layer = Some(after[..close].trim().to_string());
        s = after[close + 1..].trim();
    } else if let Some(after) = strip_ascii_prefix_ci(s, "layer")
        && (after.is_empty() || after.starts_with(char::is_whitespace))
    {
        layer = Some(String::new());
        s = after.trim();
    }
    // Skip `supports(...)` if present before media query.
    if let Some(after) = strip_ascii_prefix_ci(s, "supports(")
        && let Some(close) = find_matching_paren(after)
    {
        s = after[close + 1..].trim();
    }
    let media = if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    };
    (layer, media)
}

fn split_css_declarations(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in body.char_indices() {
        if let Some(q) = in_quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => in_quote = Some(ch),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            ';' if paren_depth == 0 => {
                out.push(&body[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < body.len() {
        out.push(&body[start..]);
    }
    out
}

fn parse_font_src_entry(entry: &str) -> Option<(String, FontFormat)> {
    let trimmed = entry.trim();
    // Skip `local(...)` entries; they don't require network fetches.
    if strip_ascii_prefix_ci(trimmed, "local(").is_some() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let url_idx = lower.find("url(")?;
    let after_url = &trimmed[url_idx + 4..];
    let close = find_matching_paren(after_url)?;
    let url = unquote_css_url(&after_url[..close]);
    if !is_fetchable_url(&url) {
        return None;
    }

    let rest = &after_url[close + 1..];
    let format_hint = if let Some(fmt_idx) = rest.to_ascii_lowercase().find("format(") {
        let after_fmt = &rest[fmt_idx + 7..];
        find_matching_paren(after_fmt).map(|c| after_fmt[..c].trim())
    } else {
        None
    };
    let fmt = FontFormat::detect(format_hint, &url);
    Some((url, fmt))
}

/// Manages concurrent incremental `CssImportScanner` instances across stylesheet responses.
#[derive(Debug, Clone)]
pub struct CssImportCoordinator {
    config: CssScannerConfig,
    scanners: HashMap<String, CssImportScanner>,
    known_stylesheets: HashSet<String>,
}

impl Default for CssImportCoordinator {
    fn default() -> Self {
        Self::new(CssScannerConfig::default())
    }
}

impl CssImportCoordinator {
    /// Creates a new coordinator with the given scanner configuration.
    pub fn new(config: CssScannerConfig) -> Self {
        Self {
            config,
            scanners: HashMap::new(),
            known_stylesheets: HashSet::new(),
        }
    }

    /// Registers a stylesheet URL at `depth` (returning `false` if already known or over depth).
    pub fn register_stylesheet(&mut self, stylesheet_url: &str, depth: usize) -> bool {
        if depth > self.config.max_import_depth {
            return false;
        }
        let canon = canonicalize_url(stylesheet_url, stylesheet_url);
        if !self.known_stylesheets.insert(canon.dedup_key.clone()) {
            return false;
        }
        self.scanners
            .entry(canon.dedup_key)
            .or_insert_with(|| CssImportScanner::new(canon.resolved, depth, self.config));
        true
    }

    /// Feeds an incremental CSS chunk for `stylesheet_url`, creating a scanner on demand
    /// if not previously registered, and returns newly discovered `@import` / `@font-face` / URLs.
    pub fn push_css_chunk(
        &mut self,
        stylesheet_url: &str,
        css_chunk: &str,
    ) -> Vec<CssDiscoveredResource> {
        let canon = canonicalize_url(stylesheet_url, stylesheet_url);
        self.known_stylesheets.insert(canon.dedup_key.clone());
        let scanner = self
            .scanners
            .entry(canon.dedup_key)
            .or_insert_with(|| CssImportScanner::new(canon.resolved, 0, self.config));
        let discovered = scanner.push_chunk(css_chunk);
        self.register_discovered_imports(&discovered);
        discovered
    }

    /// Marks `stylesheet_url` as finished and flushes any remaining discoveries.
    pub fn finish_stylesheet(&mut self, stylesheet_url: &str) -> Vec<CssDiscoveredResource> {
        let canon = canonicalize_url(stylesheet_url, stylesheet_url);
        let Some(scanner) = self.scanners.get_mut(&canon.dedup_key) else {
            return Vec::new();
        };
        let discovered = scanner.finish();
        self.register_discovered_imports(&discovered);
        discovered
    }

    fn register_discovered_imports(&mut self, discovered: &[CssDiscoveredResource]) {
        for item in discovered {
            if item.kind == CssDiscoveredKind::ImportStylesheet
                && item.depth <= self.config.max_import_depth
                && self.known_stylesheets.insert(item.url.dedup_key.clone())
            {
                self.scanners.insert(
                    item.url.dedup_key.clone(),
                    CssImportScanner::new(item.url.resolved.clone(), item.depth, self.config),
                );
            }
        }
    }

    /// Number of active/tracked stylesheet scanners.
    pub fn tracked_stylesheet_count(&self) -> usize {
        self.scanners.len()
    }
}

// ============================================================================
// Section 5: `PreloadScheduler` (L-09)
// ============================================================================

/// Priority tier for scheduled subresource fetches (`CriticalCss` highest -> `LazyImage` lowest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PreloadPriority {
    LazyImage = 100,
    ViewportImage = 200,
    AsyncScript = 300,
    BlockingScript = 400,
    ModulePreload = 500,
    PreloadFont = 600,
    CriticalCss = 700,
}

impl PreloadPriority {
    /// Human-readable priority label.
    pub fn label(self) -> &'static str {
        match self {
            Self::CriticalCss => "CriticalCss",
            Self::PreloadFont => "PreloadFont",
            Self::ModulePreload => "ModulePreload",
            Self::BlockingScript => "BlockingScript",
            Self::AsyncScript => "AsyncScript",
            Self::ViewportImage => "ViewportImage",
            Self::LazyImage => "LazyImage",
        }
    }
}

/// Connection warm-up hint from `<link rel="preconnect">` or `<link rel="dns-prefetch">`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionHintKind {
    Preconnect,
    DnsPrefetch,
}

/// A deduplicated connection warm-up hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionHint {
    pub kind: ConnectionHintKind,
    pub origin: String,
    pub raw_url: String,
    pub crossorigin: Option<CrossOriginMode>,
}

/// Origin/discovery source of a scheduled preload request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverySource {
    HtmlPreloadScanner,
    CssImportScanner,
    CssFontFace,
    DomElement,
    LinkPreloadHint,
}

/// Lifecycle state of a deduplicated resource in `PreloadScheduler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceLifecycleState {
    Queued,
    InFlight,
    Completed,
    Failed,
    Cancelled,
}

/// Request descriptor submitted to `PreloadScheduler`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreloadRequest {
    pub kind: ResourceKind,
    pub priority: PreloadPriority,
    pub url: CanonicalUrl,
    pub discovery_source: DiscoverySource,
    pub fetch_priority: FetchPriority,
    pub crossorigin: Option<CrossOriginMode>,
    pub integrity: Option<String>,
    pub media: Option<String>,
    pub as_type: Option<String>,
    pub import_depth: usize,
}

/// Scheduled resource item popped from `PreloadScheduler`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledResource {
    pub id: u64,
    pub kind: ResourceKind,
    pub priority: PreloadPriority,
    pub url: CanonicalUrl,
    pub discovery_source: DiscoverySource,
    pub fetch_priority: FetchPriority,
    pub crossorigin: Option<CrossOriginMode>,
    pub integrity: Option<String>,
    pub media: Option<String>,
    pub as_type: Option<String>,
    pub import_depth: usize,
}

#[derive(Debug, Clone)]
struct QueueEntry {
    priority: PreloadPriority,
    fetch_boost: i8,
    seq: u64,
    id: u64,
    dedup_key: String,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
            && self.fetch_boost == other.fetch_boost
            && self.seq == other.seq
            && self.id == other.id
    }
}

impl Eq for QueueEntry {}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority
            .cmp(&other.priority)
            .then_with(|| self.fetch_boost.cmp(&other.fetch_boost))
            // Lower `seq` = discovered earlier -> higher priority in BinaryHeap (max-heap).
            .then_with(|| other.seq.cmp(&self.seq))
            .then_with(|| other.id.cmp(&self.id))
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone)]
struct TrackedEntry {
    id: u64,
    request: PreloadRequest,
    state: ResourceLifecycleState,
    seq: u64,
}

/// Configuration for `PreloadScheduler`.
#[derive(Debug, Clone, Copy)]
pub struct PreloadSchedulerConfig {
    /// Maximum total concurrent in-flight fetches.
    pub max_in_flight: usize,
    /// Maximum concurrent in-flight fetches per origin.
    pub max_in_flight_per_origin: usize,
}

impl Default for PreloadSchedulerConfig {
    fn default() -> Self {
        Self {
            max_in_flight: 24,
            max_in_flight_per_origin: 6,
        }
    }
}

/// Telemetry counters for `PreloadScheduler`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreloadSchedulerStats {
    pub total_submitted: usize,
    pub enqueued_unique: usize,
    pub deduplicated: usize,
    pub priority_upgrades: usize,
    pub dispatched: usize,
    pub completed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub connection_hints: usize,
}

/// Outcome of submitting a request to `PreloadScheduler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Enqueued(u64),
    Upgraded(u64),
    Deduplicated(u64),
    IgnoredNonNetwork,
}

/// Priority queue + canonical URL deduplicator for browser subresources (L-09).
///
/// Enforces `CriticalCss > PreloadFont > ModulePreload > BlockingScript > AsyncScript
/// > ViewportImage > LazyImage` and honors `<link rel="preload|preconnect|dns-prefetch|modulepreload">`.
#[derive(Debug, Clone)]
pub struct PreloadScheduler {
    config: PreloadSchedulerConfig,
    heap: BinaryHeap<QueueEntry>,
    entries_by_key: HashMap<String, TrackedEntry>,
    key_by_id: HashMap<u64, String>,
    in_flight_by_origin: HashMap<String, usize>,
    total_in_flight: usize,
    next_seq: u64,
    next_id: u64,
    connection_hints: VecDeque<ConnectionHint>,
    seen_connection_hints: HashSet<(ConnectionHintKind, String)>,
    stats: PreloadSchedulerStats,
}

impl Default for PreloadScheduler {
    fn default() -> Self {
        Self::new(PreloadSchedulerConfig::default())
    }
}

impl PreloadScheduler {
    /// Creates a new `PreloadScheduler`.
    pub fn new(config: PreloadSchedulerConfig) -> Self {
        Self {
            config,
            heap: BinaryHeap::new(),
            entries_by_key: HashMap::new(),
            key_by_id: HashMap::new(),
            in_flight_by_origin: HashMap::new(),
            total_in_flight: 0,
            next_seq: 0,
            next_id: 1,
            connection_hints: VecDeque::new(),
            seen_connection_hints: HashSet::new(),
            stats: PreloadSchedulerStats::default(),
        }
    }

    /// Returns scheduler statistics.
    pub fn stats(&self) -> &PreloadSchedulerStats {
        &self.stats
    }

    /// Number of currently queued (not yet dispatched) unique resources.
    pub fn queued_count(&self) -> usize {
        self.entries_by_key
            .values()
            .filter(|e| e.state == ResourceLifecycleState::Queued)
            .count()
    }

    /// Number of currently in-flight resources.
    pub fn in_flight_count(&self) -> usize {
        self.total_in_flight
    }

    /// Returns `true` if `url` (resolved against `base_url`) has already been scheduled.
    pub fn contains_url(&self, base_url: &str, url: &str) -> bool {
        let canon = canonicalize_url(base_url, url);
        self.entries_by_key.contains_key(&canon.dedup_key)
    }

    /// Enqueues a connection warm-up hint (`preconnect` or `dns-prefetch`), deduplicated by `(kind, origin)`.
    pub fn enqueue_connection_hint(
        &mut self,
        kind: ConnectionHintKind,
        base_url: &str,
        raw_url: &str,
        crossorigin: Option<CrossOriginMode>,
    ) -> bool {
        let canon = canonicalize_url(base_url, raw_url);
        let Some(origin) = canon.origin.clone() else {
            return false;
        };
        if !self.seen_connection_hints.insert((kind, origin.clone())) {
            return false;
        }
        self.connection_hints.push_back(ConnectionHint {
            kind,
            origin,
            raw_url: canon.resolved,
            crossorigin,
        });
        self.stats.connection_hints += 1;
        true
    }

    /// Drains all pending `<link rel="preconnect|dns-prefetch">` connection hints.
    pub fn drain_connection_hints(&mut self) -> Vec<ConnectionHint> {
        self.connection_hints.drain(..).collect()
    }

    /// Enqueues a `PreloadRequest` with canonical URL deduplication and priority promotion.
    pub fn enqueue(&mut self, req: PreloadRequest) -> EnqueueOutcome {
        self.stats.total_submitted += 1;
        if !is_fetchable_url(&req.url.resolved) {
            return EnqueueOutcome::IgnoredNonNetwork;
        }

        let key = req.url.dedup_key.clone();
        if let Some(existing) = self.entries_by_key.get_mut(&key) {
            let id = existing.id;
            if existing.state == ResourceLifecycleState::Queued
                && req.priority > existing.request.priority
            {
                existing.request.priority = req.priority;
                existing.request.fetch_priority = req.fetch_priority;
                if existing.request.crossorigin.is_none() {
                    existing.request.crossorigin = req.crossorigin;
                }
                if existing.request.integrity.is_none() {
                    existing.request.integrity = req.integrity.clone();
                }
                let seq = existing.seq;
                let fetch_boost = fetch_priority_boost(req.fetch_priority);
                self.heap.push(QueueEntry {
                    priority: req.priority,
                    fetch_boost,
                    seq,
                    id,
                    dedup_key: key,
                });
                self.stats.priority_upgrades += 1;
                return EnqueueOutcome::Upgraded(id);
            }
            self.stats.deduplicated += 1;
            return EnqueueOutcome::Deduplicated(id);
        }

        let id = self.next_id;
        self.next_id += 1;
        let seq = self.next_seq;
        self.next_seq += 1;
        let fetch_boost = fetch_priority_boost(req.fetch_priority);

        self.heap.push(QueueEntry {
            priority: req.priority,
            fetch_boost,
            seq,
            id,
            dedup_key: key.clone(),
        });
        self.entries_by_key.insert(
            key.clone(),
            TrackedEntry {
                id,
                request: req,
                state: ResourceLifecycleState::Queued,
                seq,
            },
        );
        self.key_by_id.insert(id, key);
        self.stats.enqueued_unique += 1;
        EnqueueOutcome::Enqueued(id)
    }

    /// Classifies and enqueues a `PreloadResource` from `PreloadScanner`, respecting
    /// `base_url`, `viewport` media queries, and `SrcsetSelector`.
    pub fn enqueue_preload_resource(
        &mut self,
        res: &PreloadResource,
        base_url: &str,
        env: &ViewportEnvironment,
        srcset_selector: &SrcsetSelector,
    ) -> Option<EnqueueOutcome> {
        // Respect media queries on `<link rel="stylesheet" media="...">` / `<link rel="preload" media="...">`
        if let Some(ref media) = res.media
            && !evaluate_media_query_list(media, env)
        {
            return None;
        }

        match res.kind {
            ResourceKind::Preconnect => {
                self.enqueue_connection_hint(
                    ConnectionHintKind::Preconnect,
                    base_url,
                    &res.url,
                    res.crossorigin,
                );
                return None;
            }
            ResourceKind::DnsPrefetch => {
                self.enqueue_connection_hint(
                    ConnectionHintKind::DnsPrefetch,
                    base_url,
                    &res.url,
                    res.crossorigin,
                );
                return None;
            }
            ResourceKind::BaseHref => return None,
            _ => {}
        }

        let chosen_url = if res.kind == ResourceKind::Image && !res.srcset.is_empty() {
            srcset_selector
                .select_for_preload_resource(res, None, env)
                .map(|c| c.url)
                .unwrap_or_else(|| res.url.clone())
        } else {
            res.url.clone()
        };

        let priority = classify_preload_resource_priority(res);
        let source = match res.kind {
            ResourceKind::Preload | ResourceKind::ModulePreload => DiscoverySource::LinkPreloadHint,
            _ => DiscoverySource::HtmlPreloadScanner,
        };

        let canon = canonicalize_url(base_url, &chosen_url);
        Some(self.enqueue(PreloadRequest {
            kind: res.kind,
            priority,
            url: canon,
            discovery_source: source,
            fetch_priority: res.fetch_priority,
            crossorigin: res.crossorigin,
            integrity: res.integrity.clone(),
            media: res.media.clone(),
            as_type: res.as_type.clone(),
            import_depth: 0,
        }))
    }

    /// Enqueues a resource discovered by `CssImportScanner`.
    pub fn enqueue_css_discovery(
        &mut self,
        item: &CssDiscoveredResource,
        env: &ViewportEnvironment,
    ) -> Option<EnqueueOutcome> {
        if let Some(ref media) = item.media
            && !evaluate_media_query_list(media, env)
        {
            return None;
        }

        let (kind, priority, source, fetch_priority) = match item.kind {
            CssDiscoveredKind::ImportStylesheet => (
                ResourceKind::Stylesheet,
                PreloadPriority::CriticalCss,
                DiscoverySource::CssImportScanner,
                FetchPriority::High,
            ),
            CssDiscoveredKind::FontFace => (
                ResourceKind::Font,
                PreloadPriority::PreloadFont,
                DiscoverySource::CssFontFace,
                FetchPriority::High,
            ),
            CssDiscoveredKind::BackgroundImage => (
                ResourceKind::Image,
                PreloadPriority::LazyImage,
                DiscoverySource::CssImportScanner,
                FetchPriority::Low,
            ),
        };

        Some(self.enqueue(PreloadRequest {
            kind,
            priority,
            url: item.url.clone(),
            discovery_source: source,
            fetch_priority,
            crossorigin: if kind == ResourceKind::Font {
                Some(CrossOriginMode::Anonymous)
            } else {
                None
            },
            integrity: None,
            media: item.media.clone(),
            as_type: None,
            import_depth: item.depth,
        }))
    }

    /// Pops the highest-priority queued resource (ignoring concurrency limits; use `pop_ready_batch`
    /// when enforcing per-origin/global in-flight limits).
    pub fn pop_next(&mut self) -> Option<ScheduledResource> {
        while let Some(top) = self.heap.pop() {
            let Some(entry) = self.entries_by_key.get_mut(&top.dedup_key) else {
                continue;
            };
            // Skip stale heap entries from priority upgrades or already-dispatched items.
            if entry.state != ResourceLifecycleState::Queued || entry.request.priority != top.priority
            {
                continue;
            }
            entry.state = ResourceLifecycleState::InFlight;
            self.total_in_flight += 1;
            if let Some(ref origin) = entry.request.url.origin {
                *self.in_flight_by_origin.entry(origin.clone()).or_insert(0) += 1;
            }
            self.stats.dispatched += 1;
            return Some(to_scheduled_resource(entry));
        }
        None
    }

    /// Pops up to `max_count` highest-priority queued resources that respect `max_in_flight`
    /// and `max_in_flight_per_origin` concurrency limits.
    pub fn pop_ready_batch(&mut self, max_count: usize) -> Vec<ScheduledResource> {
        let mut batch = Vec::new();
        let mut deferred: Vec<QueueEntry> = Vec::new();

        while batch.len() < max_count && self.total_in_flight < self.config.max_in_flight {
            let Some(top) = self.heap.pop() else {
                break;
            };
            let Some(entry) = self.entries_by_key.get_mut(&top.dedup_key) else {
                continue;
            };
            if entry.state != ResourceLifecycleState::Queued || entry.request.priority != top.priority
            {
                continue;
            }

            let origin_busy = entry
                .request
                .url
                .origin
                .as_ref()
                .and_then(|o| self.in_flight_by_origin.get(o))
                .copied()
                .unwrap_or(0)
                >= self.config.max_in_flight_per_origin;

            if origin_busy {
                deferred.push(top);
                continue;
            }

            entry.state = ResourceLifecycleState::InFlight;
            self.total_in_flight += 1;
            if let Some(ref origin) = entry.request.url.origin {
                *self.in_flight_by_origin.entry(origin.clone()).or_insert(0) += 1;
            }
            self.stats.dispatched += 1;
            batch.push(to_scheduled_resource(entry));
        }

        for item in deferred {
            self.heap.push(item);
        }
        batch
    }

    /// Drains all currently queued resources in strict priority order without concurrency blocking.
    pub fn drain_all_ordered(&mut self) -> Vec<ScheduledResource> {
        let mut out = Vec::new();
        while let Some(item) = self.pop_next() {
            out.push(item);
        }
        out
    }

    /// Marks an in-flight resource as completed, freeing its origin and global concurrency slot.
    pub fn mark_completed(&mut self, id: u64) -> bool {
        self.finish_in_flight(id, ResourceLifecycleState::Completed)
    }

    /// Marks an in-flight resource as failed, freeing its origin and global concurrency slot.
    pub fn mark_failed(&mut self, id: u64) -> bool {
        self.finish_in_flight(id, ResourceLifecycleState::Failed)
    }

    /// Cancels a queued or in-flight resource.
    pub fn cancel(&mut self, id: u64) -> bool {
        let Some(key) = self.key_by_id.get(&id).cloned() else {
            return false;
        };
        let Some(entry) = self.entries_by_key.get_mut(&key) else {
            return false;
        };
        match entry.state {
            ResourceLifecycleState::Queued => {
                entry.state = ResourceLifecycleState::Cancelled;
                self.stats.cancelled += 1;
                true
            }
            ResourceLifecycleState::InFlight => {
                self.finish_in_flight(id, ResourceLifecycleState::Cancelled)
            }
            _ => false,
        }
    }

    fn finish_in_flight(&mut self, id: u64, new_state: ResourceLifecycleState) -> bool {
        let Some(key) = self.key_by_id.get(&id).cloned() else {
            return false;
        };
        let Some(entry) = self.entries_by_key.get_mut(&key) else {
            return false;
        };
        if entry.state != ResourceLifecycleState::InFlight {
            return false;
        }
        entry.state = new_state;
        self.total_in_flight = self.total_in_flight.saturating_sub(1);
        if let Some(ref origin) = entry.request.url.origin
            && let Some(count) = self.in_flight_by_origin.get_mut(origin)
        {
            *count = count.saturating_sub(1);
        }
        match new_state {
            ResourceLifecycleState::Completed => self.stats.completed += 1,
            ResourceLifecycleState::Failed => self.stats.failed += 1,
            ResourceLifecycleState::Cancelled => self.stats.cancelled += 1,
            _ => {}
        }
        true
    }
}

fn to_scheduled_resource(entry: &TrackedEntry) -> ScheduledResource {
    ScheduledResource {
        id: entry.id,
        kind: entry.request.kind,
        priority: entry.request.priority,
        url: entry.request.url.clone(),
        discovery_source: entry.request.discovery_source,
        fetch_priority: entry.request.fetch_priority,
        crossorigin: entry.request.crossorigin,
        integrity: entry.request.integrity.clone(),
        media: entry.request.media.clone(),
        as_type: entry.request.as_type.clone(),
        import_depth: entry.request.import_depth,
    }
}

fn fetch_priority_boost(fp: FetchPriority) -> i8 {
    match fp {
        FetchPriority::High => 1,
        FetchPriority::Auto => 0,
        FetchPriority::Low => -1,
    }
}

fn classify_preload_resource_priority(res: &PreloadResource) -> PreloadPriority {
    match res.kind {
        ResourceKind::Stylesheet => PreloadPriority::CriticalCss,
        ResourceKind::Font => PreloadPriority::PreloadFont,
        ResourceKind::ModulePreload | ResourceKind::ModuleScript => PreloadPriority::ModulePreload,
        ResourceKind::Script => {
            if res.is_async || res.is_defer {
                PreloadPriority::AsyncScript
            } else {
                PreloadPriority::BlockingScript
            }
        }
        ResourceKind::Preload => {
            let as_lower = res
                .as_type
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match as_lower.as_str() {
                "style" => PreloadPriority::CriticalCss,
                "font" => PreloadPriority::PreloadFont,
                "script" => {
                    if res.is_async || res.is_defer {
                        PreloadPriority::AsyncScript
                    } else {
                        PreloadPriority::BlockingScript
                    }
                }
                "image" => PreloadPriority::ViewportImage,
                _ => PreloadPriority::AsyncScript,
            }
        }
        ResourceKind::Image => {
            if res.fetch_priority == FetchPriority::Low {
                PreloadPriority::LazyImage
            } else {
                PreloadPriority::ViewportImage
            }
        }
        ResourceKind::Iframe | ResourceKind::Media => PreloadPriority::LazyImage,
        ResourceKind::Preconnect | ResourceKind::DnsPrefetch | ResourceKind::BaseHref => {
            PreloadPriority::LazyImage
        }
    }
}

// ============================================================================
// Section 6: `ProgressiveLoadSession` (L-02, L-03, L-05)
// ============================================================================

/// Configuration for `ProgressiveLoadSession`.
#[derive(Debug, Clone)]
pub struct ProgressiveLoadConfig {
    /// Document URL used to resolve relative subresource and CSS URLs.
    pub document_url: String,
    /// Viewport environment for media queries, `sizes`, and `srcset` selection.
    pub viewport: ViewportEnvironment,
    /// Underlying `StreamingHtmlParser` options.
    pub parser_options: StreamingParserOptions,
    /// CSS `@import` / `@font-face` scanner configuration.
    pub css_scanner_config: CssScannerConfig,
    /// `PreloadScheduler` concurrency configuration.
    pub scheduler_config: PreloadSchedulerConfig,
    /// Candidate selection policy for `SrcsetSelector`.
    pub selection_policy: SelectionPolicy,
    /// Minimum visible body elements required after `</head>` to trigger first paint.
    pub first_paint_min_body_elements: usize,
    /// Minimum non-whitespace body text characters required after `</head>` to trigger first paint.
    pub first_paint_min_body_text_chars: usize,
    /// Minimum HTML bytes fed after `<body>` opens to trigger first paint (0 = element/text threshold only).
    pub first_paint_min_body_bytes: usize,
}

impl Default for ProgressiveLoadConfig {
    fn default() -> Self {
        Self {
            document_url: "https://example.com/".to_string(),
            viewport: ViewportEnvironment::default(),
            parser_options: StreamingParserOptions::default(),
            css_scanner_config: CssScannerConfig::default(),
            scheduler_config: PreloadSchedulerConfig::default(),
            selection_policy: SelectionPolicy::BestFitGeometricMean,
            first_paint_min_body_elements: 1,
            first_paint_min_body_text_chars: 1,
            first_paint_min_body_bytes: 0,
        }
    }
}

/// First-paint readiness state during progressive HTML streaming (L-02, L-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstPaintStatus {
    /// Still before `</head>` / `<body>`.
    PendingHead,
    /// `</head>` / `<body>` has been reached; waiting for initial body content threshold.
    HeadClosedWaitingBody,
    /// First-paint threshold reached; layout & paint can begin immediately before HTML EOF.
    Ready {
        trigger_bytes_fed: usize,
        body_elements_at_trigger: usize,
        body_text_chars_at_trigger: usize,
    },
}

/// Event emitted once when `ProgressiveLoadSession` transitions to `FirstPaintStatus::Ready`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirstPaintEvent {
    pub bytes_fed_at_trigger: usize,
    pub body_elements_at_trigger: usize,
    pub body_text_chars_at_trigger: usize,
    pub html_eof_reached: bool,
}

/// Result returned by `push_html_bytes`, `push_html_str`, `finish_html`, and `resume_after_script`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressiveStep {
    pub parser_step: StepResult,
    pub first_paint_ready: bool,
    pub first_paint_triggered_now: bool,
    pub newly_scheduled_preloads: usize,
    pub newly_discovered_connection_hints: usize,
    pub patches_produced: usize,
}

/// Combined diagnostic counters for `ProgressiveLoadSession`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProgressiveLoadStats {
    pub html_bytes_fed: usize,
    pub html_eof_reached: bool,
    pub head_closed: bool,
    pub first_paint_ready: bool,
    pub body_elements_seen: usize,
    pub body_text_chars_seen: usize,
    pub css_chunks_scanned: usize,
    pub css_imports_discovered: usize,
    pub css_fonts_discovered: usize,
    pub picture_images_selected: usize,
    pub parser_stats: StreamingParserStats,
    pub scheduler_stats: PreloadSchedulerStats,
}

/// Connects chunked HTML network arrival directly to `StreamingHtmlParser`, `PreloadScanner`,
/// `CssImportCoordinator`, `PreloadScheduler`, and `SrcsetSelector` (L-02, L-03, L-04, L-05, L-09, L-13).
pub struct ProgressiveLoadSession {
    config: ProgressiveLoadConfig,
    effective_base_url: String,
    parser: StreamingHtmlParser,
    css_coordinator: CssImportCoordinator,
    scheduler: PreloadScheduler,
    srcset_selector: SrcsetSelector,
    pending_patches: Vec<DomPatch>,
    first_paint_status: FirstPaintStatus,
    pending_first_paint_event: Option<FirstPaintEvent>,
    head_closed: bool,
    body_node: Option<NodeId>,
    body_descendants: HashSet<NodeId>,
    hidden_subtree_roots: HashSet<NodeId>,
    body_elements_seen: usize,
    body_text_chars_seen: usize,
    bytes_at_body_open: usize,
    html_eof_reached: bool,
    css_chunks_scanned: usize,
    css_imports_discovered: usize,
    css_fonts_discovered: usize,
    picture_images_selected: usize,
    base_href_locked: bool,
    lazy_image_keys: HashSet<String>,
}

impl ProgressiveLoadSession {
    /// Creates a new progressive HTML/CSS loading session.
    pub fn new(mut config: ProgressiveLoadConfig) -> Self {
        config.parser_options.enable_preload_scanner = true;
        config.parser_options.emit_patches = true;
        let base_url = config.document_url.clone();
        let parser = StreamingHtmlParser::new(config.parser_options);
        let css_coordinator = CssImportCoordinator::new(config.css_scanner_config);
        let scheduler = PreloadScheduler::new(config.scheduler_config);
        let srcset_selector =
            SrcsetSelector::with_policy(config.selection_policy, Some(base_url.clone()));

        Self {
            config,
            effective_base_url: base_url,
            parser,
            css_coordinator,
            scheduler,
            srcset_selector,
            pending_patches: Vec::new(),
            first_paint_status: FirstPaintStatus::PendingHead,
            pending_first_paint_event: None,
            head_closed: false,
            body_node: None,
            body_descendants: HashSet::new(),
            hidden_subtree_roots: HashSet::new(),
            body_elements_seen: 0,
            body_text_chars_seen: 0,
            bytes_at_body_open: 0,
            html_eof_reached: false,
            css_chunks_scanned: 0,
            css_imports_discovered: 0,
            css_fonts_discovered: 0,
            picture_images_selected: 0,
            base_href_locked: false,
            lazy_image_keys: HashSet::new(),
        }
    }

    /// Feeds raw HTML network bytes into the session, advancing DOM construction,
    /// speculative preload discovery, and first-paint readiness.
    pub fn push_html_bytes(&mut self, bytes: &[u8]) -> ProgressiveStep {
        let step = self.parser.push_bytes(bytes);
        self.after_parser_progress(step)
    }

    /// Feeds a UTF-8 HTML chunk into the session.
    pub fn push_html_str(&mut self, chunk: &str) -> ProgressiveStep {
        let step = self.parser.push_str(chunk);
        self.after_parser_progress(step)
    }

    /// Signals HTML network EOF and flushes remaining tokens and preloads.
    pub fn finish_html(&mut self) -> ProgressiveStep {
        self.html_eof_reached = true;
        let step = self.parser.finish();
        self.after_parser_progress(step)
    }

    /// Resumes HTML parsing after a parser-blocking `<script>` finishes executing.
    pub fn resume_after_script(&mut self) -> ProgressiveStep {
        let step = self.parser.resume_after_script();
        self.after_parser_progress(step)
    }

    /// Injects HTML via `document.write()` while a script is paused.
    pub fn document_write(&mut self, html: &str) -> Result<(), &'static str> {
        self.parser.document_write(html)
    }

    /// Feeds an incremental CSS response chunk for `stylesheet_url`, immediately discovering
    /// `@import` stylesheets and `@font-face` fonts and scheduling them in `PreloadScheduler`.
    pub fn push_css_chunk(
        &mut self,
        stylesheet_url: &str,
        css_chunk: &str,
    ) -> Vec<ScheduledResource> {
        self.css_chunks_scanned += 1;
        let resolved_sheet = resolve_url(&self.effective_base_url, stylesheet_url);
        let discovered = self
            .css_coordinator
            .push_css_chunk(&resolved_sheet, css_chunk);
        self.ingest_css_discoveries(&discovered)
    }

    /// Signals EOF for a CSS stylesheet response and schedules any trailing discoveries.
    pub fn finish_css(&mut self, stylesheet_url: &str) -> Vec<ScheduledResource> {
        let resolved_sheet = resolve_url(&self.effective_base_url, stylesheet_url);
        let discovered = self.css_coordinator.finish_stylesheet(&resolved_sheet);
        self.ingest_css_discoveries(&discovered)
    }

    fn ingest_css_discoveries(
        &mut self,
        discovered: &[CssDiscoveredResource],
    ) -> Vec<ScheduledResource> {
        let mut newly_enqueued_ids = HashSet::new();
        for item in discovered {
            match item.kind {
                CssDiscoveredKind::ImportStylesheet => self.css_imports_discovered += 1,
                CssDiscoveredKind::FontFace => self.css_fonts_discovered += 1,
                CssDiscoveredKind::BackgroundImage => {}
            }
            if let Some(EnqueueOutcome::Enqueued(id) | EnqueueOutcome::Upgraded(id)) =
                self.scheduler
                    .enqueue_css_discovery(item, &self.config.viewport)
            {
                newly_enqueued_ids.insert(id);
            }
        }
        // Return a snapshot of newly queued resources sorted by priority (without dispatching them,
        // so the caller can still use `next_preload()` / `pop_ready_batch()`).
        let mut out = Vec::new();
        for id in newly_enqueued_ids {
            if let Some(key) = self.scheduler.key_by_id.get(&id)
                && let Some(entry) = self.scheduler.entries_by_key.get(key)
            {
                out.push(to_scheduled_resource(entry));
            }
        }
        out.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
        out
    }

    fn after_parser_progress(&mut self, parser_step: StepResult) -> ProgressiveStep {
        let patches = self.parser.drain_patches();
        let patches_produced = patches.len();
        self.inspect_patches_for_first_paint_and_media(&patches);
        self.pending_patches.extend(patches);

        let preloads = self.parser.drain_preload_resources();
        let prev_enqueued = self.scheduler.stats().enqueued_unique;
        let prev_hints = self.scheduler.stats().connection_hints;

        for res in &preloads {
            if res.kind == ResourceKind::BaseHref && !self.base_href_locked {
                self.base_href_locked = true;
                self.effective_base_url = resolve_url(&self.config.document_url, &res.url);
                self.srcset_selector.base_url = Some(self.effective_base_url.clone());
                continue;
            }
            let canon = canonicalize_url(&self.effective_base_url, &res.url);
            let mut effective_res = res.clone();
            if effective_res.kind == ResourceKind::Image
                && self.lazy_image_keys.contains(&canon.dedup_key)
                && effective_res.fetch_priority != FetchPriority::High
            {
                effective_res.fetch_priority = FetchPriority::Low;
            }
            self.scheduler.enqueue_preload_resource(
                &effective_res,
                &self.effective_base_url,
                &self.config.viewport,
                &self.srcset_selector,
            );
        }

        let newly_scheduled_preloads = self
            .scheduler
            .stats()
            .enqueued_unique
            .saturating_sub(prev_enqueued);
        let newly_discovered_connection_hints = self
            .scheduler
            .stats()
            .connection_hints
            .saturating_sub(prev_hints);

        let first_paint_triggered_now = self.evaluate_first_paint_transition();

        ProgressiveStep {
            parser_step,
            first_paint_ready: self.is_first_paint_ready(),
            first_paint_triggered_now,
            newly_scheduled_preloads,
            newly_discovered_connection_hints,
            patches_produced,
        }
    }

    fn inspect_patches_for_first_paint_and_media(&mut self, patches: &[DomPatch]) {
        for patch in patches {
            match patch {
                DomPatch::CreateElement {
                    node,
                    tag_name,
                    attributes,
                    ..
                } => {
                    let lower = tag_name.to_ascii_lowercase();
                    if lower == "base"
                        && !self.base_href_locked
                        && let Some((_, href)) = attributes
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("href"))
                        && !href.trim().is_empty()
                    {
                        self.base_href_locked = true;
                        self.effective_base_url = resolve_url(&self.config.document_url, href);
                        self.srcset_selector.base_url = Some(self.effective_base_url.clone());
                    } else if lower == "body" && self.body_node.is_none() {
                        self.body_node = Some(*node);
                        self.head_closed = true;
                        self.bytes_at_body_open = self.parser.stats().bytes_fed;
                        if self.first_paint_status == FirstPaintStatus::PendingHead {
                            self.first_paint_status = FirstPaintStatus::HeadClosedWaitingBody;
                        }
                    } else if matches!(
                        lower.as_str(),
                        "script" | "style" | "template" | "noscript" | "head"
                    ) {
                        self.hidden_subtree_roots.insert(*node);
                    }
                }
                DomPatch::AppendChild { parent, child } => {
                    self.record_body_attachment(*parent, *child);
                }
                DomPatch::InsertBefore { parent, child, .. } => {
                    self.record_body_attachment(*parent, *child);
                }
                DomPatch::AppendText { node, delta }
                    if self.body_descendants.contains(node)
                        && !self.hidden_subtree_roots.contains(node) =>
                {
                    self.body_text_chars_seen +=
                        delta.chars().filter(|c| !c.is_whitespace()).count();
                }
                _ => {}
            }
        }
    }

    fn record_body_attachment(&mut self, parent: NodeId, child: NodeId) {
        if self.hidden_subtree_roots.contains(&parent) {
            self.hidden_subtree_roots.insert(child);
            return;
        }
        let in_body = self.body_node == Some(parent) || self.body_descendants.contains(&parent);
        if !in_body {
            return;
        }
        self.body_descendants.insert(child);

        let dom = self.parser.dom();
        if let Some(tag) = dom.tag_name(child) {
            let lower = tag.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "script" | "style" | "template" | "noscript"
            ) {
                self.hidden_subtree_roots.insert(child);
                return;
            }
            self.body_elements_seen += 1;

            // If an `<img>` in DOM has `<picture>` or `sizes` or `loading="lazy"`, refine its schedule!
            if lower == "img" {
                self.schedule_dom_img_refinement(child);
            }
        } else if let Some(node) = dom.get_node(child)
            && let nirvana_dom::node::NodeData::Text(ref text) = node.data
        {
            self.body_text_chars_seen += text.chars().filter(|c| !c.is_whitespace()).count();
        }
    }

    fn schedule_dom_img_refinement(&mut self, img_id: NodeId) {
        let dom = self.parser.dom();
        let is_lazy = dom
            .get_attribute(img_id, "loading")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"));
        let is_high = dom
            .get_attribute(img_id, "fetchpriority")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("high"));

        if let Some(selected) =
            self.srcset_selector
                .select_from_dom_img(dom, img_id, &self.config.viewport)
        {
            if selected.reason == SelectionReason::PictureSourceSrcset {
                self.picture_images_selected += 1;
            }
            let priority = if is_lazy && !is_high {
                PreloadPriority::LazyImage
            } else {
                PreloadPriority::ViewportImage
            };
            let canon = canonicalize_url(&self.effective_base_url, &selected.url);
            if is_lazy && !is_high {
                self.lazy_image_keys.insert(canon.dedup_key.clone());
            }
            self.scheduler.enqueue(PreloadRequest {
                kind: ResourceKind::Image,
                priority,
                url: canon,
                discovery_source: DiscoverySource::DomElement,
                fetch_priority: if is_high {
                    FetchPriority::High
                } else if is_lazy {
                    FetchPriority::Low
                } else {
                    FetchPriority::Auto
                },
                crossorigin: None,
                integrity: None,
                media: None,
                as_type: None,
                import_depth: 0,
            });
        }
    }

    fn evaluate_first_paint_transition(&mut self) -> bool {
        if matches!(self.first_paint_status, FirstPaintStatus::Ready { .. }) {
            return false;
        }
        if !self.head_closed {
            return false;
        }
        let bytes_fed = self.parser.stats().bytes_fed;
        let body_bytes = bytes_fed.saturating_sub(self.bytes_at_body_open);
        let threshold_met = (self.config.first_paint_min_body_elements > 0
            && self.body_elements_seen >= self.config.first_paint_min_body_elements)
            || (self.config.first_paint_min_body_text_chars > 0
                && self.body_text_chars_seen >= self.config.first_paint_min_body_text_chars)
            || (self.config.first_paint_min_body_bytes > 0
                && body_bytes >= self.config.first_paint_min_body_bytes)
            || (self.html_eof_reached && self.body_node.is_some());

        if !threshold_met {
            return false;
        }

        self.first_paint_status = FirstPaintStatus::Ready {
            trigger_bytes_fed: bytes_fed,
            body_elements_at_trigger: self.body_elements_seen,
            body_text_chars_at_trigger: self.body_text_chars_seen,
        };
        self.pending_first_paint_event = Some(FirstPaintEvent {
            bytes_fed_at_trigger: bytes_fed,
            body_elements_at_trigger: self.body_elements_seen,
            body_text_chars_at_trigger: self.body_text_chars_seen,
            html_eof_reached: self.html_eof_reached,
        });
        true
    }

    /// Returns `true` once `</head>` and the initial body threshold have been reached.
    pub fn is_first_paint_ready(&self) -> bool {
        matches!(self.first_paint_status, FirstPaintStatus::Ready { .. })
    }

    /// Returns the detailed first-paint readiness status.
    pub fn first_paint_status(&self) -> FirstPaintStatus {
        self.first_paint_status
    }

    /// Consumes the one-shot `FirstPaintEvent` if first-paint became ready.
    pub fn take_first_paint_trigger(&mut self) -> Option<FirstPaintEvent> {
        self.pending_first_paint_event.take()
    }

    /// Pops the next highest-priority subresource from `PreloadScheduler`.
    pub fn next_preload(&mut self) -> Option<ScheduledResource> {
        self.scheduler.pop_next()
    }

    /// Pops up to `max_count` ready subresources respecting per-origin concurrency limits.
    pub fn pop_ready_preloads(&mut self, max_count: usize) -> Vec<ScheduledResource> {
        self.scheduler.pop_ready_batch(max_count)
    }

    /// Drains all queued preloads in strict priority order.
    pub fn drain_all_preloads_ordered(&mut self) -> Vec<ScheduledResource> {
        self.scheduler.drain_all_ordered()
    }

    /// Drains pending `<link rel="preconnect|dns-prefetch">` connection hints.
    pub fn drain_connection_hints(&mut self) -> Vec<ConnectionHint> {
        self.scheduler.drain_connection_hints()
    }

    /// Drains incremental `DomPatch` records for the rendering pipeline.
    pub fn drain_dom_patches(&mut self) -> Vec<DomPatch> {
        std::mem::take(&mut self.pending_patches)
    }

    /// Returns the currently active base URL (updated if `<base href>` was parsed).
    pub fn effective_base_url(&self) -> &str {
        &self.effective_base_url
    }

    /// Returns the current `DomTree` (valid for immediate first-paint before EOF).
    pub fn dom(&self) -> &DomTree {
        self.parser.dom()
    }

    /// Returns the paused blocking `<script>` if the parser is currently waiting on script execution.
    pub fn paused_script(&self) -> Option<&PendingScript> {
        self.parser.paused_script()
    }

    /// Returns a reference to the underlying `PreloadScheduler`.
    pub fn scheduler(&self) -> &PreloadScheduler {
        &self.scheduler
    }

    /// Returns a mutable reference to the underlying `PreloadScheduler`.
    pub fn scheduler_mut(&mut self) -> &mut PreloadScheduler {
        &mut self.scheduler
    }

    /// Returns a reference to the `SrcsetSelector`.
    pub fn srcset_selector(&self) -> &SrcsetSelector {
        &self.srcset_selector
    }

    /// Selects the optimal image candidate for an `ImgCandidateInput` under the session viewport.
    pub fn select_image_candidate(
        &self,
        input: &ImgCandidateInput,
    ) -> Option<SelectedImageCandidate> {
        self.srcset_selector
            .select_for_img(input, &self.config.viewport)
    }

    /// Returns combined session statistics.
    pub fn stats(&self) -> ProgressiveLoadStats {
        ProgressiveLoadStats {
            html_bytes_fed: self.parser.stats().bytes_fed,
            html_eof_reached: self.html_eof_reached,
            head_closed: self.head_closed,
            first_paint_ready: self.is_first_paint_ready(),
            body_elements_seen: self.body_elements_seen,
            body_text_chars_seen: self.body_text_chars_seen,
            css_chunks_scanned: self.css_chunks_scanned,
            css_imports_discovered: self.css_imports_discovered,
            css_fonts_discovered: self.css_fonts_discovered,
            picture_images_selected: self.picture_images_selected,
            parser_stats: self.parser.stats().clone(),
            scheduler_stats: self.scheduler.stats().clone(),
        }
    }
}

impl std::fmt::Debug for ProgressiveLoadSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressiveLoadSession")
            .field("effective_base_url", &self.effective_base_url)
            .field("first_paint_status", &self.first_paint_status)
            .field("head_closed", &self.head_closed)
            .field("body_elements_seen", &self.body_elements_seen)
            .field("body_text_chars_seen", &self.body_text_chars_seen)
            .field("html_eof_reached", &self.html_eof_reached)
            .finish()
    }
}
