//! Timed-Text Subtitle & Caption Engine (WebVTT, SRT, TTML) and `TextTrack` Timeline.
//!
//! Implements:
//! - W3C WebVTT parser (`WEBVTT`, `REGION`, `STYLE`, `NOTE`, full cue settings
//!   `vertical`/`line`/`position`/`size`/`align`/`region`, and rich voice/style
//!   cue text spans `<b>`, `<i>`, `<u>`, `<c.class>`, `<v Speaker>`, `<lang>`,
//!   `<ruby>`/`<rt>`, and inline karaoke timestamps).
//! - SubRip (SRT) parser with inline HTML formatting conversion.
//! - W3C TTML (Timed Text Markup Language) XML parser with `<styling>`,
//!   `<layout>`/`<region>`, clock & offset time expressions, and style inheritance.
//! - Active-cue timeline query engine (`TextTrack`, `TextTrackList`, `VttCue`)
//!   with enter/exit transition events and WebVTT serialization.

use std::collections::{HashMap, HashSet};
use std::fmt;

// ============================================================================
// Errors
// ============================================================================

/// Errors produced when parsing WebVTT, SRT, or TTML documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubtitleError {
    /// WebVTT input is missing the `WEBVTT` magic header.
    MissingWebVttHeader,
    /// Malformed timestamp string.
    InvalidTimestamp(String),
    /// Malformed cue timing line.
    InvalidCueTiming { line: usize, raw: String },
    /// Malformed TTML XML structure.
    InvalidTtmlXml(String),
}

impl fmt::Display for SubtitleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingWebVttHeader => write!(f, "WebVTT file missing 'WEBVTT' header"),
            Self::InvalidTimestamp(raw) => write!(f, "invalid subtitle timestamp: '{raw}'"),
            Self::InvalidCueTiming { line, raw } => {
                write!(f, "invalid cue timing at line {line}: '{raw}'")
            }
            Self::InvalidTtmlXml(msg) => write!(f, "invalid TTML XML: {msg}"),
        }
    }
}

impl std::error::Error for SubtitleError {}

// ============================================================================
// Unified Cue & Styling Data Model (W3C VTTCue)
// ============================================================================

/// Cue text horizontal alignment (`align:...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CueAlign {
    Start,
    #[default]
    Center,
    End,
    Left,
    Right,
}

/// Cue writing direction (`vertical:rl` or `vertical:lr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CueWritingDirection {
    #[default]
    Horizontal,
    VerticalRl,
    VerticalLr,
}

/// Cue line alignment (`line:...,start|center|end`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Cue position alignment (`position:...,line-left|center|line-right`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionAlign {
    LineLeft,
    Center,
    LineRight,
    #[default]
    Auto,
}

/// Cue vertical line placement (`auto`, line number, or viewport percentage).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CueLine {
    #[default]
    Auto,
    LineNumber(f64),
    Percentage(f64),
}

/// Cue horizontal position (`auto` or viewport percentage `0..=100`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CuePosition {
    #[default]
    Auto,
    Percentage(f64),
}

/// Complete WebVTT cue positioning and layout settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CueSettings {
    pub vertical: CueWritingDirection,
    pub line: CueLine,
    pub line_align: LineAlign,
    pub snap_to_lines: bool,
    pub position: CuePosition,
    pub position_align: PositionAlign,
    /// Cue box width percentage (`0.0..=100.0`, default `100.0`).
    pub size: f64,
    pub align: CueAlign,
    pub region_id: Option<String>,
}

impl Default for CueSettings {
    fn default() -> Self {
        Self {
            vertical: CueWritingDirection::Horizontal,
            line: CueLine::Auto,
            line_align: LineAlign::Start,
            snap_to_lines: true,
            position: CuePosition::Auto,
            position_align: PositionAlign::Auto,
            size: 100.0,
            align: CueAlign::Center,
            region_id: None,
        }
    }
}

/// WebVTT `REGION` definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VttRegion {
    pub id: String,
    pub width: f64,
    pub lines: u32,
    pub region_anchor: (f64, f64),
    pub viewport_anchor: (f64, f64),
    pub scroll_up: bool,
}

impl Default for VttRegion {
    fn default() -> Self {
        Self {
            id: String::new(),
            width: 100.0,
            lines: 3,
            region_anchor: (0.0, 100.0),
            viewport_anchor: (0.0, 100.0),
            scroll_up: false,
        }
    }
}

/// Parsed inline cue text node (W3C WebVTT Cue Text DOM).
#[derive(Debug, Clone, PartialEq)]
pub enum CueTextNode {
    Text(String),
    Bold {
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    Italic {
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    Underline {
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    ClassSpan {
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    Voice {
        speaker: String,
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    Lang {
        lang: String,
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    Ruby {
        classes: Vec<String>,
        children: Vec<CueTextNode>,
    },
    RubyText {
        children: Vec<CueTextNode>,
    },
    /// Styled span (e.g. from SRT `<font color="...">` or TTML `<span tts:color="...">`).
    Styled {
        color: Option<String>,
        background_color: Option<String>,
        children: Vec<CueTextNode>,
    },
    /// Inline WebVTT timestamp tag (`<00:01:23.456>`) for progressive/karaoke reveal.
    Timestamp(f64),
}

impl CueTextNode {
    /// Flattens a slice of cue text nodes into plain text (omitting ruby annotations
    /// or inline timestamp tags).
    #[must_use]
    pub fn plain_text(nodes: &[Self]) -> String {
        let mut out = String::new();
        Self::collect_plain(nodes, &mut out);
        out
    }

    fn collect_plain(nodes: &[Self], out: &mut String) {
        for n in nodes {
            match n {
                Self::Text(s) => out.push_str(s),
                Self::Bold { children, .. }
                | Self::Italic { children, .. }
                | Self::Underline { children, .. }
                | Self::ClassSpan { children, .. }
                | Self::Voice { children, .. }
                | Self::Lang { children, .. }
                | Self::Ruby { children, .. }
                | Self::Styled { children, .. } => Self::collect_plain(children, out),
                Self::RubyText { .. } | Self::Timestamp(_) => {}
            }
        }
    }

    /// Extracts all unique speaker names from `<v Speaker>` spans.
    #[must_use]
    pub fn speakers(nodes: &[Self]) -> Vec<String> {
        let mut found = Vec::new();
        Self::collect_speakers(nodes, &mut found);
        found
    }

    fn collect_speakers(nodes: &[Self], out: &mut Vec<String>) {
        for n in nodes {
            match n {
                Self::Voice {
                    speaker, children, ..
                } => {
                    if !speaker.is_empty() && !out.contains(speaker) {
                        out.push(speaker.clone());
                    }
                    Self::collect_speakers(children, out);
                }
                Self::Bold { children, .. }
                | Self::Italic { children, .. }
                | Self::Underline { children, .. }
                | Self::ClassSpan { children, .. }
                | Self::Lang { children, .. }
                | Self::Ruby { children, .. }
                | Self::RubyText { children }
                | Self::Styled { children, .. } => Self::collect_speakers(children, out),
                Self::Text(_) | Self::Timestamp(_) => {}
            }
        }
    }
}

/// A timed subtitle/caption cue (`VTTCue`).
#[derive(Debug, Clone, PartialEq)]
pub struct VttCue {
    pub id: String,
    pub start_time: f64,
    pub end_time: f64,
    pub pause_on_exit: bool,
    pub settings: CueSettings,
    /// Raw cue text (with original markup).
    pub raw_text: String,
    /// Parsed rich cue text span tree.
    pub nodes: Vec<CueTextNode>,
}

impl VttCue {
    /// Creates a new `VttCue`, automatically parsing `raw_text` into rich `CueTextNode`s.
    #[must_use]
    pub fn new(id: impl Into<String>, start_time: f64, end_time: f64, raw_text: impl Into<String>) -> Self {
        let text = raw_text.into();
        let nodes = parse_vtt_cue_text(&text);
        Self {
            id: id.into(),
            start_time,
            end_time,
            pause_on_exit: false,
            settings: CueSettings::default(),
            raw_text: text,
            nodes,
        }
    }

    /// Returns `true` if this cue is active at playback timestamp `time_secs`
    /// (`start_time <= time_secs < end_time`).
    #[must_use]
    pub fn is_active_at(&self, time_secs: f64) -> bool {
        time_secs >= self.start_time && time_secs < self.end_time
    }

    /// Plain text with all inline tags stripped.
    #[must_use]
    pub fn plain_text(&self) -> String {
        CueTextNode::plain_text(&self.nodes)
    }

    /// Speakers mentioned via `<v Speaker>` tags in this cue.
    #[must_use]
    pub fn speakers(&self) -> Vec<String> {
        CueTextNode::speakers(&self.nodes)
    }
}

/// Parsed WebVTT document (header, regions, style blocks, and cues).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WebVttDocument {
    pub header_text: Option<String>,
    pub regions: HashMap<String, VttRegion>,
    pub styles: Vec<String>,
    pub cues: Vec<VttCue>,
}

// ============================================================================
// Part 1: W3C WebVTT Parser & Serializer
// ============================================================================

/// Parses a WebVTT timestamp (`HH:MM:SS.mmm` or `MM:SS.mmm`) into seconds.
pub fn parse_vtt_timestamp(raw: &str) -> Result<f64, SubtitleError> {
    let s = raw.trim();
    let (hms, ms_str) = s
        .split_once('.')
        .ok_or_else(|| SubtitleError::InvalidTimestamp(raw.to_string()))?;
    if ms_str.len() != 3 || !ms_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SubtitleError::InvalidTimestamp(raw.to_string()));
    }
    let ms: u64 = ms_str
        .parse()
        .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;

    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [m, sec] => {
            let m_val: u64 = m
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let s_val: u64 = sec
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            (0u64, m_val, s_val)
        }
        [h, m, sec] => {
            let h_val: u64 = h
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let m_val: u64 = m
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let s_val: u64 = sec
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            (h_val, m_val, s_val)
        }
        _ => return Err(SubtitleError::InvalidTimestamp(raw.to_string())),
    };

    if minutes >= 60 || seconds >= 60 {
        return Err(SubtitleError::InvalidTimestamp(raw.to_string()));
    }
    Ok((hours * 3600 + minutes * 60 + seconds) as f64 + (ms as f64 / 1000.0))
}

/// Formats seconds into a WebVTT timestamp `HH:MM:SS.mmm`.
#[must_use]
pub fn format_vtt_timestamp(secs: f64) -> String {
    let total_ms = (secs.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_secs = total_ms / 1000;
    let s = total_secs % 60;
    let total_mins = total_secs / 60;
    let m = total_mins % 60;
    let h = total_mins / 60;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

/// Parses a complete W3C WebVTT document.
pub fn parse_webvtt(input: &str) -> Result<WebVttDocument, SubtitleError> {
    let normalized = input
        .strip_prefix('\u{feff}')
        .unwrap_or(input)
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut lines = normalized.split('\n').enumerate().peekable();
    let Some((_, first_line)) = lines.next() else {
        return Err(SubtitleError::MissingWebVttHeader);
    };

    if !first_line.starts_with("WEBVTT") {
        return Err(SubtitleError::MissingWebVttHeader);
    }
    let after_magic = &first_line[6..];
    if !after_magic.is_empty()
        && !after_magic.starts_with(' ')
        && !after_magic.starts_with('\t')
    {
        return Err(SubtitleError::MissingWebVttHeader);
    }

    let mut doc = WebVttDocument {
        header_text: {
            let trimmed = after_magic.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        },
        ..Default::default()
    };

    // Consume blocks separated by blank lines.
    while let Some(&(line_idx, line)) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
            continue;
        }

        let mut block: Vec<(usize, &str)> = Vec::new();
        while let Some(&(idx, l)) = lines.peek() {
            if l.trim().is_empty() {
                break;
            }
            block.push((idx + 1, l));
            lines.next();
        }
        if block.is_empty() {
            continue;
        }

        let first = block[0].1.trim();
        if first.starts_with("NOTE") && (first.len() == 4 || first.as_bytes()[4].is_ascii_whitespace()) {
            continue;
        }
        if first == "STYLE" {
            let css = block[1..]
                .iter()
                .map(|(_, l)| *l)
                .collect::<Vec<_>>()
                .join("\n");
            if !css.trim().is_empty() {
                doc.styles.push(css);
            }
            continue;
        }
        if first == "REGION" {
            let region = parse_vtt_region(&block[1..]);
            if !region.id.is_empty() {
                doc.regions.insert(region.id.clone(), region);
            }
            continue;
        }

        // Otherwise, parse as a Cue block (optional identifier line + timing line + payload lines).
        let (cue_id, timing_idx) = if block[0].1.contains("-->") {
            (String::new(), 0usize)
        } else if block.len() >= 2 && block[1].1.contains("-->") {
            (block[0].1.trim().to_string(), 1usize)
        } else {
            // Skip stray header metadata lines right after WEBVTT.
            let _ = line_idx;
            continue;
        };

        let (timing_line_no, timing_line) = block[timing_idx];
        let (start_time, end_time, settings) = parse_vtt_timing_line(timing_line, timing_line_no)?;

        let raw_text = block[timing_idx + 1..]
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n");
        let nodes = parse_vtt_cue_text(&raw_text);

        doc.cues.push(VttCue {
            id: cue_id,
            start_time,
            end_time,
            pause_on_exit: false,
            settings,
            raw_text,
            nodes,
        });
    }

    Ok(doc)
}

fn parse_vtt_region(lines: &[(usize, &str)]) -> VttRegion {
    let mut region = VttRegion::default();
    for &(_, line) in lines {
        for token in line.split_whitespace() {
            let Some((k, v)) = token.split_once(':') else {
                continue;
            };
            match k {
                "id" => region.id = v.to_string(),
                "width" => {
                    if let Some(p) = parse_percentage(v) {
                        region.width = p;
                    }
                }
                "lines" => {
                    if let Ok(n) = v.parse::<u32>() {
                        region.lines = n;
                    }
                }
                "regionanchor" => {
                    if let Some(pair) = parse_anchor_pair(v) {
                        region.region_anchor = pair;
                    }
                }
                "viewportanchor" => {
                    if let Some(pair) = parse_anchor_pair(v) {
                        region.viewport_anchor = pair;
                    }
                }
                "scroll" => region.scroll_up = v == "up",
                _ => {}
            }
        }
    }
    region
}

fn parse_anchor_pair(raw: &str) -> Option<(f64, f64)> {
    let (x, y) = raw.split_once(',')?;
    Some((parse_percentage(x)?, parse_percentage(y)?))
}

fn parse_percentage(raw: &str) -> Option<f64> {
    let num = raw.strip_suffix('%')?;
    let val: f64 = num.parse().ok()?;
    if (0.0..=100.0).contains(&val) {
        Some(val)
    } else {
        None
    }
}

fn parse_vtt_timing_line(
    line: &str,
    line_no: usize,
) -> Result<(f64, f64, CueSettings), SubtitleError> {
    let Some((left, right)) = line.split_once("-->") else {
        return Err(SubtitleError::InvalidCueTiming {
            line: line_no,
            raw: line.to_string(),
        });
    };
    let start_time = parse_vtt_timestamp(left.trim())?;
    let mut right_tokens = right.split_whitespace();
    let Some(end_tok) = right_tokens.next() else {
        return Err(SubtitleError::InvalidCueTiming {
            line: line_no,
            raw: line.to_string(),
        });
    };
    let end_time = parse_vtt_timestamp(end_tok)?;
    let mut settings = CueSettings::default();

    for tok in right_tokens {
        let Some((key, val)) = tok.split_once(':') else {
            continue;
        };
        match key {
            "vertical" => {
                settings.vertical = match val {
                    "rl" => CueWritingDirection::VerticalRl,
                    "lr" => CueWritingDirection::VerticalLr,
                    _ => CueWritingDirection::Horizontal,
                };
            }
            "line" => {
                let (pos_part, align_part) = match val.split_once(',') {
                    Some((p, a)) => (p, Some(a)),
                    None => (val, None),
                };
                if let Some(pct) = parse_percentage(pos_part) {
                    settings.line = CueLine::Percentage(pct);
                    settings.snap_to_lines = false;
                } else if let Ok(num) = pos_part.parse::<f64>() {
                    settings.line = CueLine::LineNumber(num);
                    settings.snap_to_lines = true;
                }
                if let Some(a) = align_part {
                    settings.line_align = match a {
                        "start" => LineAlign::Start,
                        "center" | "middle" => LineAlign::Center,
                        "end" => LineAlign::End,
                        _ => settings.line_align,
                    };
                }
            }
            "position" => {
                let (pos_part, align_part) = match val.split_once(',') {
                    Some((p, a)) => (p, Some(a)),
                    None => (val, None),
                };
                if let Some(pct) = parse_percentage(pos_part) {
                    settings.position = CuePosition::Percentage(pct);
                }
                if let Some(a) = align_part {
                    settings.position_align = match a {
                        "line-left" => PositionAlign::LineLeft,
                        "center" => PositionAlign::Center,
                        "line-right" => PositionAlign::LineRight,
                        _ => PositionAlign::Auto,
                    };
                }
            }
            "size" => {
                if let Some(pct) = parse_percentage(val) {
                    settings.size = pct;
                }
            }
            "align" => {
                settings.align = match val {
                    "start" => CueAlign::Start,
                    "center" | "middle" => CueAlign::Center,
                    "end" => CueAlign::End,
                    "left" => CueAlign::Left,
                    "right" => CueAlign::Right,
                    _ => settings.align,
                };
            }
            "region" => {
                settings.region_id = Some(val.to_string());
            }
            _ => {}
        }
    }

    Ok((start_time, end_time, settings))
}

/// Parses WebVTT cue text containing inline tags (`<b>`, `<i>`, `<u>`,
/// `<c.class>`, `<v Speaker>`, `<lang en>`, `<ruby>`, `<rt>`, `<00:01:02.000>`)
/// and HTML entities into a structured `CueTextNode` tree.
#[must_use]
pub fn parse_vtt_cue_text(input: &str) -> Vec<CueTextNode> {
    let mut stack: Vec<(FinishTag, Vec<CueTextNode>)> = Vec::new();
    let mut root: Vec<CueTextNode> = Vec::new();
    let mut rest = input;

    let push_node = |stack: &mut Vec<(FinishTag, Vec<CueTextNode>)>,
                     root: &mut Vec<CueTextNode>,
                     node: CueTextNode| {
        if let Some((_, children)) = stack.last_mut() {
            children.push(node);
        } else {
            root.push(node);
        }
    };

    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                let text = unescape_vtt_entities(&rest[..lt]);
                push_node(&mut stack, &mut root, CueTextNode::Text(text));
            }
            let after_lt = &rest[lt + 1..];
            let Some(gt) = after_lt.find('>') else {
                push_node(
                    &mut stack,
                    &mut root,
                    CueTextNode::Text(unescape_vtt_entities(&rest[lt..])),
                );
                break;
            };
            let tag_inner = &after_lt[..gt];
            rest = &after_lt[gt + 1..];

            if let Some(close_name) = tag_inner.strip_prefix('/') {
                let close_lower = close_name.trim().to_ascii_lowercase();
                if let Some((tag, children)) = stack.pop() {
                    let built = finish_open_tag(tag, children);
                    push_node(&mut stack, &mut root, built);
                    let _ = close_lower;
                }
                continue;
            }

            // Inline timestamp tag `<00:01:23.456>`
            if tag_inner.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && let Ok(ts) = parse_vtt_timestamp(tag_inner)
            {
                push_node(&mut stack, &mut root, CueTextNode::Timestamp(ts));
                continue;
            }

            // Handle `<font color="...">` (from SRT)
            let trimmed_inner = tag_inner.trim();
            if trimmed_inner.to_ascii_lowercase().starts_with("font") {
                let color = extract_html_attr(trimmed_inner, "color");
                stack.push((FinishTag::Styled(color, None), Vec::new()));
                continue;
            }

            // Standard WebVTT start tag: `name[.class1.class2][ annotation]`
            let (head, annotation) = match trimmed_inner.split_once([' ', '\t']) {
                Some((h, a)) => (h, a.trim().to_string()),
                None => (trimmed_inner, String::new()),
            };
            let mut dot_parts = head.split('.');
            let tag_name = dot_parts.next().unwrap_or("").to_ascii_lowercase();
            let classes: Vec<String> = dot_parts
                .filter(|c| !c.is_empty())
                .map(String::from)
                .collect();

            let open = match tag_name.as_str() {
                "b" => Some(FinishTag::Bold(classes)),
                "i" => Some(FinishTag::Italic(classes)),
                "u" => Some(FinishTag::Underline(classes)),
                "c" => Some(FinishTag::Class(classes)),
                "v" => Some(FinishTag::Voice(annotation, classes)),
                "lang" => Some(FinishTag::Lang(annotation, classes)),
                "ruby" => Some(FinishTag::Ruby(classes)),
                "rt" => Some(FinishTag::RubyText),
                _ => None,
            };
            if let Some(o) = open {
                stack.push((o, Vec::new()));
            }
        } else {
            push_node(
                &mut stack,
                &mut root,
                CueTextNode::Text(unescape_vtt_entities(rest)),
            );
            break;
        }
    }

    // Auto-close any unclosed tags (common with `<v Speaker>text` in WebVTT).
    while let Some((tag, children)) = stack.pop() {
        let built = finish_open_tag(tag, children);
        if let Some((_, parent_children)) = stack.last_mut() {
            parent_children.push(built);
        } else {
            root.push(built);
        }
    }

    root
}

fn finish_open_tag(
    tag: FinishTag,
    children: Vec<CueTextNode>,
) -> CueTextNode {
    match tag {
        FinishTag::Bold(classes) => CueTextNode::Bold { classes, children },
        FinishTag::Italic(classes) => CueTextNode::Italic { classes, children },
        FinishTag::Underline(classes) => CueTextNode::Underline { classes, children },
        FinishTag::Class(classes) => CueTextNode::ClassSpan { classes, children },
        FinishTag::Voice(speaker, classes) => CueTextNode::Voice {
            speaker,
            classes,
            children,
        },
        FinishTag::Lang(lang, classes) => CueTextNode::Lang {
            lang,
            classes,
            children,
        },
        FinishTag::Ruby(classes) => CueTextNode::Ruby { classes, children },
        FinishTag::RubyText => CueTextNode::RubyText { children },
        FinishTag::Styled(color, background_color) => CueTextNode::Styled {
            color,
            background_color,
            children,
        },
    }
}

enum FinishTag {
    Bold(Vec<String>),
    Italic(Vec<String>),
    Underline(Vec<String>),
    Class(Vec<String>),
    Voice(String, Vec<String>),
    Lang(String, Vec<String>),
    Ruby(Vec<String>),
    RubyText,
    Styled(Option<String>, Option<String>),
}

fn extract_html_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let lower = tag_inner.to_ascii_lowercase();
    let needle = format!("{attr_name}=");
    let idx = lower.find(&needle)?;
    let val_start = &tag_inner[idx + needle.len()..];
    if let Some(after_q) = val_start.strip_prefix('"') {
        after_q.split('"').next().map(String::from)
    } else if let Some(after_q) = val_start.strip_prefix('\'') {
        after_q.split('\'').next().map(String::from)
    } else {
        val_start.split_whitespace().next().map(String::from)
    }
}

fn unescape_vtt_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&lrm;", "\u{200E}")
        .replace("&rlm;", "\u{200F}")
        .replace("&nbsp;", "\u{00A0}")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

/// Serializes a list of `VttCue`s back to a standards-compliant WebVTT string.
#[must_use]
pub fn serialize_webvtt(cues: &[VttCue]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        if !cue.id.is_empty() {
            let _ = writeln!(out, "{}", cue.id);
        }
        let _ = write!(
            out,
            "{} --> {}",
            format_vtt_timestamp(cue.start_time),
            format_vtt_timestamp(cue.end_time)
        );
        if cue.settings.align != CueAlign::Center {
            let a = match cue.settings.align {
                CueAlign::Start => "start",
                CueAlign::Center => "center",
                CueAlign::End => "end",
                CueAlign::Left => "left",
                CueAlign::Right => "right",
            };
            let _ = write!(out, " align:{a}");
        }
        if let CueLine::Percentage(p) = cue.settings.line {
            let _ = write!(out, " line:{p}%");
        } else if let CueLine::LineNumber(n) = cue.settings.line {
            let _ = write!(out, " line:{n}");
        }
        if let CuePosition::Percentage(p) = cue.settings.position {
            let _ = write!(out, " position:{p}%");
        }
        if (cue.settings.size - 100.0).abs() > 1e-6 {
            let _ = write!(out, " size:{}%", cue.settings.size);
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{}\n", cue.raw_text);
    }
    out
}

// ============================================================================
// Part 2: SubRip (SRT) Parser
// ============================================================================

/// Parses an SRT timestamp (`HH:MM:SS,mmm` or `HH:MM:SS.mmm`) into seconds.
pub fn parse_srt_timestamp(raw: &str) -> Result<f64, SubtitleError> {
    let normalized = raw.trim().replace(',', ".");
    parse_vtt_timestamp(&normalized)
}

/// Parses a SubRip (`.srt`) subtitle file into `VttCue`s.
pub fn parse_srt(input: &str) -> Result<Vec<VttCue>, SubtitleError> {
    let normalized = input
        .strip_prefix('\u{feff}')
        .unwrap_or(input)
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut cues = Vec::new();
    let mut lines = normalized.split('\n').enumerate().peekable();

    while let Some(&(_, line)) = lines.peek() {
        if line.trim().is_empty() {
            lines.next();
            continue;
        }
        let mut block: Vec<(usize, &str)> = Vec::new();
        while let Some(&(idx, l)) = lines.peek() {
            if l.trim().is_empty() {
                break;
            }
            block.push((idx + 1, l));
            lines.next();
        }
        if block.is_empty() {
            continue;
        }

        let (id, timing_idx) = if block[0].1.contains("-->") {
            (String::new(), 0usize)
        } else if block.len() >= 2 && block[1].1.contains("-->") {
            (block[0].1.trim().to_string(), 1usize)
        } else {
            continue;
        };

        let (line_no, timing_line) = block[timing_idx];
        let Some((left, right)) = timing_line.split_once("-->") else {
            return Err(SubtitleError::InvalidCueTiming {
                line: line_no,
                raw: timing_line.to_string(),
            });
        };
        let start_time = parse_srt_timestamp(left.trim())?;
        let end_token = right
            .split_whitespace()
            .next()
            .ok_or_else(|| SubtitleError::InvalidCueTiming {
                line: line_no,
                raw: timing_line.to_string(),
            })?;
        let end_time = parse_srt_timestamp(end_token)?;

        let raw_text = block[timing_idx + 1..]
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join("\n");
        let nodes = parse_vtt_cue_text(&raw_text);

        cues.push(VttCue {
            id,
            start_time,
            end_time,
            pause_on_exit: false,
            settings: CueSettings::default(),
            raw_text,
            nodes,
        });
    }

    Ok(cues)
}

// ============================================================================
// Part 3: W3C TTML (Timed Text Markup Language) Parser
// ============================================================================

/// Parsed TTML `<style>` definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TtmlStyle {
    pub color: Option<String>,
    pub background_color: Option<String>,
    pub font_style: Option<String>,
    pub font_weight: Option<String>,
    pub text_align: Option<String>,
}

impl TtmlStyle {
    fn merged_with(&self, override_style: &Self) -> Self {
        Self {
            color: override_style.color.clone().or_else(|| self.color.clone()),
            background_color: override_style
                .background_color
                .clone()
                .or_else(|| self.background_color.clone()),
            font_style: override_style
                .font_style
                .clone()
                .or_else(|| self.font_style.clone()),
            font_weight: override_style
                .font_weight
                .clone()
                .or_else(|| self.font_weight.clone()),
            text_align: override_style
                .text_align
                .clone()
                .or_else(|| self.text_align.clone()),
        }
    }
}

/// Parsed TTML `<region>` layout definition.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TtmlRegion {
    pub id: String,
    pub origin_pct: Option<(f64, f64)>,
    pub extent_pct: Option<(f64, f64)>,
    pub style: TtmlStyle,
}

/// Parsed TTML document containing styles, regions, and extracted `VttCue`s.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TtmlDocument {
    pub language: Option<String>,
    pub frame_rate: f64,
    pub tick_rate: f64,
    pub styles: HashMap<String, TtmlStyle>,
    pub regions: HashMap<String, TtmlRegion>,
    pub cues: Vec<VttCue>,
}

/// Parses a TTML time expression (`HH:MM:SS.mmm`, `HH:MM:SS:FF`, `12.5s`,
/// `500ms`, `2m`, `1h`, `240f`, `1000000t`) into seconds.
pub fn parse_ttml_time(raw: &str, frame_rate: f64, tick_rate: f64) -> Result<f64, SubtitleError> {
    let s = raw.trim();
    if let Some(num) = s.strip_suffix("ms") {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v / 1000.0);
    }
    if let Some(num) = s.strip_suffix('s') {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v);
    }
    if let Some(num) = s.strip_suffix('m') {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v * 60.0);
    }
    if let Some(num) = s.strip_suffix('h') {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v * 3600.0);
    }
    if let Some(num) = s.strip_suffix('f') {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v / frame_rate.max(1.0));
    }
    if let Some(num) = s.strip_suffix('t') {
        let v: f64 = num
            .parse()
            .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
        return Ok(v / tick_rate.max(1.0));
    }

    // Clock time: HH:MM:SS.mmm or HH:MM:SS:FF
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [h, m, sec] => {
            let hv: f64 = h
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let mv: f64 = m
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let sv: f64 = sec
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            Ok(hv * 3600.0 + mv * 60.0 + sv)
        }
        [h, m, sec, frames] => {
            let hv: f64 = h
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let mv: f64 = m
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let sv: f64 = sec
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            let fv: f64 = frames
                .parse()
                .map_err(|_| SubtitleError::InvalidTimestamp(raw.to_string()))?;
            Ok(hv * 3600.0 + mv * 60.0 + sv + fv / frame_rate.max(1.0))
        }
        _ => Err(SubtitleError::InvalidTimestamp(raw.to_string())),
    }
}

#[derive(Debug, Clone)]
enum TtmlNode {
    Element {
        name: String,
        attrs: HashMap<String, String>,
        children: Vec<TtmlNode>,
    },
    Text(String),
}

impl TtmlNode {
    fn local_name(&self) -> Option<&str> {
        match self {
            Self::Element { name, .. } => Some(name.rsplit(':').next().unwrap_or(name)),
            Self::Text(_) => None,
        }
    }

    fn attr(&self, local: &str) -> Option<&str> {
        let Self::Element { attrs, .. } = self else {
            return None;
        };
        attrs.get(local).map(String::as_str).or_else(|| {
            attrs
                .iter()
                .find(|(k, _)| k.rsplit(':').next() == Some(local))
                .map(|(_, v)| v.as_str())
        })
    }

    fn children(&self) -> &[TtmlNode] {
        match self {
            Self::Element { children, .. } => children,
            Self::Text(_) => &[],
        }
    }
}

struct TtmlXmlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TtmlXmlParser<'a> {
    fn new(src: &'a str) -> Self {
        let cleaned = src.strip_prefix('\u{feff}').unwrap_or(src);
        Self {
            src: cleaned,
            bytes: cleaned.as_bytes(),
            pos: 0,
        }
    }

    fn starts_with(&self, needle: &str) -> bool {
        self.src[self.pos..].starts_with(needle)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn skip_prolog(&mut self) -> Result<(), SubtitleError> {
        loop {
            self.skip_ws();
            if self.starts_with("<?") {
                let Some(end) = self.src[self.pos + 2..].find("?>") else {
                    return Err(SubtitleError::InvalidTtmlXml("unterminated PI".into()));
                };
                self.pos += 2 + end + 2;
            } else if self.starts_with("<!--") {
                let Some(end) = self.src[self.pos + 4..].find("-->") else {
                    return Err(SubtitleError::InvalidTtmlXml("unterminated comment".into()));
                };
                self.pos += 4 + end + 3;
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_element(&mut self) -> Result<TtmlNode, SubtitleError> {
        if self.bytes.get(self.pos) != Some(&b'<') {
            return Err(SubtitleError::InvalidTtmlXml("expected '<'".into()));
        }
        self.pos += 1;
        let name = self.parse_name()?;
        let mut attrs = HashMap::new();

        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(SubtitleError::InvalidTtmlXml(format!(
                    "unclosed tag <{name}>"
                )));
            }
            if self.starts_with("/>") {
                self.pos += 2;
                return Ok(TtmlNode::Element {
                    name,
                    attrs,
                    children: Vec::new(),
                });
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                break;
            }
            let k = self.parse_name()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'=') {
                return Err(SubtitleError::InvalidTtmlXml("expected '='".into()));
            }
            self.pos += 1;
            self.skip_ws();
            let v = self.parse_quoted()?;
            attrs.insert(k, v);
        }

        let mut children = Vec::new();
        loop {
            if self.pos >= self.bytes.len() {
                return Err(SubtitleError::InvalidTtmlXml(format!(
                    "unclosed element <{name}>"
                )));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let _close = self.parse_name()?;
                self.skip_ws();
                if self.bytes.get(self.pos) == Some(&b'>') {
                    self.pos += 1;
                }
                break;
            } else if self.starts_with("<!--") {
                let Some(end) = self.src[self.pos + 4..].find("-->") else {
                    return Err(SubtitleError::InvalidTtmlXml("unterminated comment".into()));
                };
                self.pos += 4 + end + 3;
            } else if self.bytes[self.pos] == b'<' {
                children.push(self.parse_element()?);
            } else {
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
                    self.pos += 1;
                }
                let text = unescape_vtt_entities(&self.src[start..self.pos]);
                children.push(TtmlNode::Text(text));
            }
        }

        Ok(TtmlNode::Element {
            name,
            attrs,
            children,
        })
    }

    fn parse_name(&mut self) -> Result<String, SubtitleError> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(SubtitleError::InvalidTtmlXml("expected XML name".into()));
        }
        Ok(self.src[start..self.pos].to_string())
    }

    fn parse_quoted(&mut self) -> Result<String, SubtitleError> {
        let q = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| SubtitleError::InvalidTtmlXml("expected quote".into()))?;
        if q != b'"' && q != b'\'' {
            return Err(SubtitleError::InvalidTtmlXml("expected quote".into()));
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != q {
            self.pos += 1;
        }
        let val = unescape_vtt_entities(&self.src[start..self.pos]);
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
        Ok(val)
    }
}

/// Parses a W3C TTML XML document into a `TtmlDocument` with extracted `VttCue`s.
pub fn parse_ttml(xml: &str) -> Result<TtmlDocument, SubtitleError> {
    let mut parser = TtmlXmlParser::new(xml);
    parser.skip_prolog()?;
    let root = parser.parse_element()?;
    if root.local_name() != Some("tt") {
        return Err(SubtitleError::InvalidTtmlXml("root element must be <tt>".into()));
    }

    let frame_rate = root
        .attr("frameRate")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(30.0);
    let tick_rate = root
        .attr("tickRate")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1_000_000.0);

    let mut doc = TtmlDocument {
        language: root.attr("lang").map(String::from),
        frame_rate,
        tick_rate,
        styles: HashMap::new(),
        regions: HashMap::new(),
        cues: Vec::new(),
    };

    for child in root.children() {
        match child.local_name() {
            Some("head") => parse_ttml_head(child, &mut doc),
            Some("body") => {
                let body_style = resolve_ttml_style(child, &TtmlStyle::default(), &doc.styles);
                let body_region = child.attr("region");
                collect_ttml_cues(child, &body_style, body_region, 0.0, &mut doc)?;
            }
            _ => {}
        }
    }

    Ok(doc)
}

fn extract_inline_ttml_style(node: &TtmlNode) -> TtmlStyle {
    TtmlStyle {
        color: node.attr("color").map(String::from),
        background_color: node.attr("backgroundColor").map(String::from),
        font_style: node.attr("fontStyle").map(String::from),
        font_weight: node.attr("fontWeight").map(String::from),
        text_align: node.attr("textAlign").map(String::from),
    }
}

fn resolve_ttml_style(
    node: &TtmlNode,
    inherited: &TtmlStyle,
    styles: &HashMap<String, TtmlStyle>,
) -> TtmlStyle {
    let mut current = inherited.clone();
    if let Some(ref_list) = node.attr("style") {
        for id in ref_list.split_whitespace() {
            if let Some(s) = styles.get(id) {
                current = current.merged_with(s);
            }
        }
    }
    current.merged_with(&extract_inline_ttml_style(node))
}

fn parse_ttml_head(head: &TtmlNode, doc: &mut TtmlDocument) {
    for section in head.children() {
        match section.local_name() {
            Some("styling") => {
                for st in section.children() {
                    if st.local_name() == Some("style")
                        && let Some(id) = st.attr("id")
                    {
                        let resolved =
                            resolve_ttml_style(st, &TtmlStyle::default(), &doc.styles);
                        doc.styles.insert(id.to_string(), resolved);
                    }
                }
            }
            Some("layout") => {
                for reg in section.children() {
                    if reg.local_name() == Some("region")
                        && let Some(id) = reg.attr("id")
                    {
                        let style =
                            resolve_ttml_style(reg, &TtmlStyle::default(), &doc.styles);
                        let origin_pct = reg.attr("origin").and_then(parse_ttml_pair_pct);
                        let extent_pct = reg.attr("extent").and_then(parse_ttml_pair_pct);
                        doc.regions.insert(
                            id.to_string(),
                            TtmlRegion {
                                id: id.to_string(),
                                origin_pct,
                                extent_pct,
                                style,
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_ttml_pair_pct(raw: &str) -> Option<(f64, f64)> {
    let mut parts = raw.split_whitespace();
    let a = parse_percentage(parts.next()?)?;
    let b = parse_percentage(parts.next()?)?;
    Some((a, b))
}

fn collect_ttml_cues(
    node: &TtmlNode,
    inherited_style: &TtmlStyle,
    inherited_region: Option<&str>,
    time_offset: f64,
    doc: &mut TtmlDocument,
) -> Result<(), SubtitleError> {
    for child in node.children() {
        match child.local_name() {
            Some("div") => {
                let div_style = resolve_ttml_style(child, inherited_style, &doc.styles);
                let div_region = child.attr("region").or(inherited_region);
                let div_begin = match child.attr("begin") {
                    Some(b) => time_offset + parse_ttml_time(b, doc.frame_rate, doc.tick_rate)?,
                    None => time_offset,
                };
                collect_ttml_cues(child, &div_style, div_region, div_begin, doc)?;
            }
            Some("p") => {
                let p_style = resolve_ttml_style(child, inherited_style, &doc.styles);
                let p_region_id = child.attr("region").or(inherited_region);
                let begin = match child.attr("begin") {
                    Some(b) => time_offset + parse_ttml_time(b, doc.frame_rate, doc.tick_rate)?,
                    None => time_offset,
                };
                let end = if let Some(e) = child.attr("end") {
                    time_offset + parse_ttml_time(e, doc.frame_rate, doc.tick_rate)?
                } else if let Some(d) = child.attr("dur") {
                    begin + parse_ttml_time(d, doc.frame_rate, doc.tick_rate)?
                } else {
                    begin + 2.0
                };

                let mut settings = CueSettings::default();
                if let Some(rid) = p_region_id {
                    settings.region_id = Some(rid.to_string());
                    if let Some(reg) = doc.regions.get(rid) {
                        if let Some((x, y)) = reg.origin_pct {
                            settings.position = CuePosition::Percentage(x);
                            settings.line = CueLine::Percentage(y);
                            settings.snap_to_lines = false;
                        }
                        if let Some((w, _h)) = reg.extent_pct {
                            settings.size = w;
                        }
                    }
                }
                if let Some(ta) = p_style.text_align.as_deref() {
                    settings.align = match ta {
                        "left" => CueAlign::Left,
                        "right" => CueAlign::Right,
                        "start" => CueAlign::Start,
                        "end" => CueAlign::End,
                        _ => CueAlign::Center,
                    };
                }

                let nodes = build_ttml_text_nodes(child, &p_style, &doc.styles);
                let plain = CueTextNode::plain_text(&nodes).trim().to_string();
                let id = child.attr("id").unwrap_or("").to_string();
                doc.cues.push(VttCue {
                    id,
                    start_time: begin,
                    end_time: end,
                    pause_on_exit: false,
                    settings,
                    raw_text: plain,
                    nodes,
                });
            }
            _ => {}
        }
    }
    Ok(())
}

fn build_ttml_text_nodes(
    node: &TtmlNode,
    inherited_style: &TtmlStyle,
    styles: &HashMap<String, TtmlStyle>,
) -> Vec<CueTextNode> {
    let mut out = Vec::new();
    for child in node.children() {
        match child {
            TtmlNode::Text(t) => {
                let collapsed = collapse_ttml_ws(t);
                if !collapsed.is_empty() {
                    out.push(CueTextNode::Text(collapsed));
                }
            }
            TtmlNode::Element { .. } => match child.local_name() {
                Some("br") => out.push(CueTextNode::Text("\n".to_string())),
                Some("span") => {
                    let st = resolve_ttml_style(child, inherited_style, styles);
                    let mut inner = build_ttml_text_nodes(child, &st, styles);
                    if st.font_style.as_deref() == Some("italic") {
                        inner = vec![CueTextNode::Italic {
                            classes: Vec::new(),
                            children: inner,
                        }];
                    }
                    if st.font_weight.as_deref() == Some("bold") {
                        inner = vec![CueTextNode::Bold {
                            classes: Vec::new(),
                            children: inner,
                        }];
                    }
                    if st.color.is_some() || st.background_color.is_some() {
                        inner = vec![CueTextNode::Styled {
                            color: st.color,
                            background_color: st.background_color,
                            children: inner,
                        }];
                    }
                    out.extend(inner);
                }
                _ => out.extend(build_ttml_text_nodes(child, inherited_style, styles)),
            },
        }
    }
    out
}

fn collapse_ttml_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_ws = false;
    for ch in input.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

// ============================================================================
// Part 4: W3C TextTrack & Active-Cue Timeline Query Engine
// ============================================================================

/// W3C HTML `TextTrackKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTrackKind {
    Subtitles,
    Captions,
    Descriptions,
    Chapters,
    Metadata,
}

/// W3C HTML `TextTrackMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTrackMode {
    Disabled,
    Hidden,
    Showing,
}

/// Cue lifecycle transition event emitted when advancing the playback clock.
#[derive(Debug, Clone, PartialEq)]
pub enum CueEvent {
    Enter { cue_index: usize, cue_id: String },
    Exit { cue_index: usize, cue_id: String },
}

/// W3C `TextTrack` holding sorted `VttCue`s with fast active-cue timeline queries.
#[derive(Debug, Clone)]
pub struct TextTrack {
    pub id: String,
    pub kind: TextTrackKind,
    pub label: String,
    pub language: String,
    pub mode: TextTrackMode,
    /// Cues kept sorted by `(start_time, -end_time)` per HTML spec.
    cues: Vec<VttCue>,
    /// Indices of cues currently active as of the last `update_time` call.
    active_indices: HashSet<usize>,
}

impl TextTrack {
    /// Creates a new `TextTrack`.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        kind: TextTrackKind,
        label: impl Into<String>,
        language: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind,
            label: label.into(),
            language: language.into(),
            mode: TextTrackMode::Showing,
            cues: Vec::new(),
            active_indices: HashSet::new(),
        }
    }

    /// Loads all cues from a WebVTT string into this track.
    pub fn load_webvtt(&mut self, input: &str) -> Result<usize, SubtitleError> {
        let doc = parse_webvtt(input)?;
        let count = doc.cues.len();
        for cue in doc.cues {
            self.add_cue(cue);
        }
        Ok(count)
    }

    /// Loads all cues from an SRT string into this track.
    pub fn load_srt(&mut self, input: &str) -> Result<usize, SubtitleError> {
        let parsed = parse_srt(input)?;
        let count = parsed.len();
        for cue in parsed {
            self.add_cue(cue);
        }
        Ok(count)
    }

    /// Loads all cues from a TTML XML string into this track.
    pub fn load_ttml(&mut self, xml: &str) -> Result<usize, SubtitleError> {
        let doc = parse_ttml(xml)?;
        let count = doc.cues.len();
        for cue in doc.cues {
            self.add_cue(cue);
        }
        Ok(count)
    }

    /// Adds a cue while maintaining HTML spec ordering (`start_time` ascending,
    /// then `end_time` descending).
    pub fn add_cue(&mut self, cue: VttCue) {
        let pos = self
            .cues
            .partition_point(|existing| {
                existing.start_time < cue.start_time
                    || ((existing.start_time - cue.start_time).abs() < 1e-9
                        && existing.end_time >= cue.end_time)
            });
        self.cues.insert(pos, cue);
        self.active_indices.clear();
    }

    /// Removes the first cue matching `id`, returning it if found.
    pub fn remove_cue_by_id(&mut self, id: &str) -> Option<VttCue> {
        let pos = self.cues.iter().position(|c| c.id == id)?;
        self.active_indices.clear();
        Some(self.cues.remove(pos))
    }

    /// Returns all cues in sorted order.
    #[must_use]
    pub fn cues(&self) -> &[VttCue] {
        &self.cues
    }

    /// Queries all cues active at `time_secs` (`start_time <= time_secs < end_time`).
    /// Returns an empty vector when `mode == TextTrackMode::Disabled`.
    #[must_use]
    pub fn active_cues_at(&self, time_secs: f64) -> Vec<&VttCue> {
        if self.mode == TextTrackMode::Disabled {
            return Vec::new();
        }
        // Binary search to upper bound of cues whose start_time <= time_secs.
        let upper = self.cues.partition_point(|c| c.start_time <= time_secs);
        self.cues[..upper]
            .iter()
            .filter(|c| time_secs < c.end_time)
            .collect()
    }

    /// Queries all cues overlapping the time window `[start, end)`.
    #[must_use]
    pub fn cues_in_range(&self, start: f64, end: f64) -> Vec<&VttCue> {
        if end <= start {
            return Vec::new();
        }
        let upper = self.cues.partition_point(|c| c.start_time < end);
        self.cues[..upper]
            .iter()
            .filter(|c| c.end_time > start)
            .collect()
    }

    /// Updates the track's active cue set for `time_secs` and returns any
    /// `CueEvent::Exit` and `CueEvent::Enter` transitions.
    pub fn update_time(&mut self, time_secs: f64) -> Vec<CueEvent> {
        if self.mode == TextTrackMode::Disabled {
            let mut events = Vec::new();
            for &idx in &self.active_indices {
                if let Some(cue) = self.cues.get(idx) {
                    events.push(CueEvent::Exit {
                        cue_index: idx,
                        cue_id: cue.id.clone(),
                    });
                }
            }
            self.active_indices.clear();
            return events;
        }

        let upper = self.cues.partition_point(|c| c.start_time <= time_secs);
        let mut new_active = HashSet::new();
        for (idx, cue) in self.cues[..upper].iter().enumerate() {
            if time_secs < cue.end_time {
                new_active.insert(idx);
            }
        }

        let mut events = Vec::new();
        // Exits first (sorted for deterministic event order)
        let mut exits: Vec<usize> = self
            .active_indices
            .difference(&new_active)
            .copied()
            .collect();
        exits.sort_unstable();
        for idx in exits {
            if let Some(cue) = self.cues.get(idx) {
                events.push(CueEvent::Exit {
                    cue_index: idx,
                    cue_id: cue.id.clone(),
                });
            }
        }

        let mut enters: Vec<usize> = new_active
            .difference(&self.active_indices)
            .copied()
            .collect();
        enters.sort_unstable();
        for idx in enters {
            if let Some(cue) = self.cues.get(idx) {
                events.push(CueEvent::Enter {
                    cue_index: idx,
                    cue_id: cue.id.clone(),
                });
            }
        }

        self.active_indices = new_active;
        events
    }

    /// Computes the earliest timestamp strictly greater than `time_secs` at
    /// which the set of active cues will change (either a cue enters or exits).
    #[must_use]
    pub fn next_cue_change_time(&self, time_secs: f64) -> Option<f64> {
        if self.mode == TextTrackMode::Disabled {
            return None;
        }
        let mut next: Option<f64> = None;
        for cue in &self.cues {
            if cue.start_time > time_secs {
                next = Some(next.map_or(cue.start_time, |cur| cur.min(cue.start_time)));
                break; // sorted by start_time
            }
            if cue.end_time > time_secs {
                next = Some(next.map_or(cue.end_time, |cur| cur.min(cue.end_time)));
            }
        }
        next
    }
}

/// Collection of `TextTrack`s attached to a media element (`HTMLMediaElement.textTracks`).
#[derive(Debug, Clone, Default)]
pub struct TextTrackList {
    tracks: Vec<TextTrack>,
}

impl TextTrackList {
    #[must_use]
    pub fn new() -> Self {
        Self { tracks: Vec::new() }
    }

    pub fn add_track(&mut self, track: TextTrack) -> usize {
        self.tracks.push(track);
        self.tracks.len() - 1
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&TextTrack> {
        self.tracks.get(index)
    }

    pub fn get_mut(&mut self, index: usize) -> Option<&mut TextTrack> {
        self.tracks.get_mut(index)
    }

    /// Finds the first track matching a language tag (e.g., `"en"` or `"en-US"`).
    #[must_use]
    pub fn find_by_language(&self, lang: &str) -> Option<&TextTrack> {
        self.tracks
            .iter()
            .find(|t| t.language.eq_ignore_ascii_case(lang))
    }

    /// Collects all currently visible (`TextTrackMode::Showing`) cues at `time_secs`.
    #[must_use]
    pub fn showing_cues_at(&self, time_secs: f64) -> Vec<(&TextTrack, Vec<&VttCue>)> {
        self.tracks
            .iter()
            .filter(|t| t.mode == TextTrackMode::Showing)
            .map(|t| (t, t.active_cues_at(time_secs)))
            .filter(|(_, cues)| !cues.is_empty())
            .collect()
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webvtt_full_parse_settings_and_spans() {
        let vtt = r#"WEBVTT - Sample Track

REGION
id:lower
width:80%
lines:2
regionanchor:50%,100%
viewportanchor:50%,90%
scroll:up

STYLE
::cue(.shout) { color: yellow; }

NOTE This is a comment

cue-1
00:00:01.500 --> 00:00:04.250 align:left line:85%,end position:10%,line-left size:75% region:lower
<v.loud Alice>Hello <b>world</b> &amp; <c.shout>friends</c>!</v>

00:00:05.000 --> 00:00:07.000
<i>Second</i> <00:00:06.000>line
"#;
        let doc = parse_webvtt(vtt).expect("webvtt parse");
        assert_eq!(doc.regions.len(), 1);
        assert!(doc.regions["lower"].scroll_up);
        assert_eq!(doc.styles.len(), 1);
        assert_eq!(doc.cues.len(), 2);

        let c0 = &doc.cues[0];
        assert_eq!(c0.id, "cue-1");
        assert_eq!(c0.settings.align, CueAlign::Left);
        assert_eq!(c0.settings.line, CueLine::Percentage(85.0));
        assert_eq!(c0.settings.size, 75.0);
        assert_eq!(c0.plain_text(), "Hello world & friends!");
        assert_eq!(c0.speakers(), vec!["Alice".to_string()]);
    }

    #[test]
    fn srt_and_ttml_parsing_and_text_track_timeline() {
        let srt = "1\n00:00:01,000 --> 00:00:03,500\n<b>Welcome</b> to Nirvana\n\n2\n00:00:03,000 --> 00:00:05,000\n<font color=\"#00ff00\">Overlap</font>\n";
        let mut track = TextTrack::new("t1", TextTrackKind::Subtitles, "English", "en");
        assert_eq!(track.load_srt(srt).unwrap(), 2);
        assert_eq!(track.active_cues_at(3.2).len(), 2);

        let ev1 = track.update_time(1.5);
        assert_eq!(ev1.len(), 1);
        let ev2 = track.update_time(4.0);
        assert_eq!(ev2.len(), 2); // cue 1 exits, cue 2 enters
        assert_eq!(track.next_cue_change_time(4.0), Some(5.0));

        let ttml = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xml:lang="en" xmlns="http://www.w3.org/ns/ttml" xmlns:tts="http://www.w3.org/ns/ttml#styling">
  <head>
    <styling>
      <style xml:id="s1" tts:color="yellow" tts:fontStyle="italic" tts:textAlign="center"/>
    </styling>
    <layout>
      <region xml:id="r1" tts:origin="10% 80%" tts:extent="80% 15%"/>
    </layout>
  </head>
  <body>
    <div region="r1" style="s1">
      <p xml:id="p1" begin="00:00:02.000" dur="3s">Hello<br/>TTML</p>
    </div>
  </body>
</tt>"#;
        let ttml_doc = parse_ttml(ttml).expect("ttml parse");
        assert_eq!(ttml_doc.cues.len(), 1);
        assert!((ttml_doc.cues[0].start_time - 2.0).abs() < 1e-6);
        assert!((ttml_doc.cues[0].end_time - 5.0).abs() < 1e-6);
        assert_eq!(ttml_doc.cues[0].plain_text(), "Hello\nTTML");
    }
}
