//! Layout tree construction from styled DOM nodes.

use crate::box_type::{BoxType, LayoutBox};
use nirvana_core::arena::Id;
use nirvana_dom::node::{Node, NodeData};
use nirvana_dom::{DomTree, NodeType};
use nirvana_style::compute::StyleTree;
use nirvana_style::values::{Display, Position};

use std::collections::HashMap;

/// Context for layout tree construction containing asset information such as image dimensions.
#[derive(Debug, Default, Clone)]
pub struct LayoutContext {
    /// Intrinsic dimensions (width, height) for image element nodes.
    pub image_dimensions: HashMap<Id<Node>, (f32, f32)>,
    /// Viewport width for responsive line wrapping.
    pub viewport_width: f32,
    /// Text of counters, quotes and list markers; computed from the style tree when
    /// `None`.
    pub generated: Option<std::sync::Arc<nirvana_style::lists::GeneratedContent>>,
}

/// Collapses runs of HTML ASCII whitespace into single spaces while preserving edge presence.
pub fn collapse_html_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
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

/// Wraps text into lines based on word boundaries and maximum allowed width.
pub fn wrap_text_into_lines(
    text: &str,
    font: &nirvana_font::ResolvedFont,
    font_size: f32,
    letter_spacing: f32,
    max_width: f32,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current_line = String::new();
    let effective_max = max_width.max(40.0);

    for word in text.split_whitespace() {
        if current_line.is_empty() {
            if nirvana_font::measure_run(font, word, font_size, letter_spacing) <= effective_max {
                current_line.push_str(word);
            } else {
                // Break overlong token (e.g. URL) cleanly across lines
                for part in split_overlong_word(word, font, font_size, letter_spacing, effective_max) {
                    if !current_line.is_empty() {
                        lines.push(std::mem::take(&mut current_line));
                    }
                    current_line = part;
                }
            }
        } else {
            let mut test_line = current_line.clone();
            test_line.push(' ');
            test_line.push_str(word);
            let w = nirvana_font::measure_run(font, &test_line, font_size, letter_spacing);
            if w <= effective_max {
                current_line = test_line;
            } else {
                lines.push(current_line);
                if nirvana_font::measure_run(font, word, font_size, letter_spacing) <= effective_max {
                    current_line = word.to_string();
                } else {
                    let mut parts = split_overlong_word(word, font, font_size, letter_spacing, effective_max);
                    current_line = parts.pop().unwrap_or_default();
                    lines.extend(parts);
                }
            }
        }
    }
    if !current_line.is_empty() {
        lines.push(current_line);
    }
    if lines.is_empty() {
        lines.push(text.to_string());
    }
    lines
}

pub(crate) fn split_overlong_word(
    word: &str,
    font: &nirvana_font::ResolvedFont,
    font_size: f32,
    letter_spacing: f32,
    max_width: f32,
) -> Vec<String> {
    let mut parts = Vec::new();
    let mut chunk = String::new();
    for ch in word.chars() {
        let mut next = chunk.clone();
        next.push(ch);
        if !chunk.is_empty() && nirvana_font::measure_run(font, &next, font_size, letter_spacing) > max_width {
            parts.push(std::mem::take(&mut chunk));
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        parts.push(chunk);
    }
    parts
}

/// Builds the root of the layout tree from the given DOM tree and computed style tree.
/// Elements with `display: none` (like `<head>`, `<script>`, `<style>`) are omitted.
pub fn build_layout_tree(dom: &DomTree, style_tree: &StyleTree) -> Option<LayoutBox> {
    build_layout_tree_with_context(dom, style_tree, &LayoutContext::default())
}

/// Boxes nest at most this deep, so every recursive layout and paint pass has a bounded
/// stack. It sits above the HTML parser's own nesting limit (512), so any parsed page lays out
/// as written; deeper trees that scripts build get their deeper content hoisted (see
/// `hoist_deep_content`) rather than dropped.
pub const MAX_LAYOUT_DEPTH: usize = 600;

/// Builds the root of the layout tree using additional asset information (such as image dimensions).
pub fn build_layout_tree_with_context(
    dom: &DomTree,
    style_tree: &StyleTree,
    context: &LayoutContext,
) -> Option<LayoutBox> {
    let root = dom.root_id();
    let root_element = dom
        .children(root)
        .into_iter()
        .find(|&c| dom.node_type(c) == Some(NodeType::Element))?;

    if context.generated.is_none() {
        let with_generated = LayoutContext {
            image_dimensions: context.image_dimensions.clone(),
            viewport_width: context.viewport_width,
            generated: Some(std::sync::Arc::new(nirvana_style::lists::generate_content(dom, style_tree))),
        };
        return build_box(root_element, dom, style_tree, &with_generated, 0);
    }
    build_box(root_element, dom, style_tree, context, 0)
}

/// The style a list item's marker is drawn with: its `::marker` style, or the item's
/// inherited properties.
fn marker_style(node: Id<Node>, style_tree: &StyleTree) -> nirvana_style::values::ComputedValues {
    if let Some(m) = style_tree.pseudo_style(node, nirvana_style::compute::PseudoKind::Marker) {
        let mut m = m.clone();
        m.display = Display::Inline;
        return m;
    }
    let mut m = nirvana_style::values::ComputedValues::default();
    if let Some(item) = style_tree.get_style(node) {
        nirvana_style::properties::inherit_from_parent(&mut m, item);
    }
    m.display = Display::Inline;
    m
}

fn build_box(
    node_id: Id<Node>,
    dom: &DomTree,
    style_tree: &StyleTree,
    context: &LayoutContext,
    depth: usize,
) -> Option<LayoutBox> {
    if depth >= MAX_LAYOUT_DEPTH {
        return None;
    }
    let node_type = dom.node_type(node_id)?;
    let mut intrinsic_size = None;
    let mut shrink_button = false;
    let mut display_mode = Display::Inline;
    let mut position_mode = Position::Static;
    let mut text_content = None;
    let mut is_line_break = false;
    let mut cell_colspan = 1usize;
    let mut cell_rowspan = 1usize;
    let mut no_natural_width = false;

    let box_type = match node_type {
        NodeType::Element => {
            let style = style_tree.get_style(node_id)?;
            display_mode = style.display;
            position_mode = style.position;
            // CSS 2.1 §9.7: `position: absolute` or `fixed` blockifies inline-level display types
            // (so `<img style="position:absolute; width:100%; height:100%">` is laid out directly
            // against its positioned containing block rather than wrapped in an AnonymousBlock).
            if matches!(position_mode, Position::Absolute | Position::Fixed)
                && matches!(display_mode, Display::Inline | Display::InlineBlock)
            {
                display_mode = Display::Block;
            }
            let is_sr_only = style.overflow_hidden
                && matches!(style.position, Position::Absolute | Position::Fixed)
                && matches!(style.width, nirvana_style::values::Length::Px(w) if w <= 1.5)
                && matches!(style.height, nirvana_style::values::Length::Px(h) if h <= 1.5);
            // A table column or column group (not positioned or floated) makes no box.
            let is_column = style.table_group >= 4
                && !matches!(style.position, Position::Absolute | Position::Fixed)
                && style.float_mode == nirvana_style::values::FloatMode::None;
            if display_mode == Display::None || style.offscreen_hidden || is_sr_only || is_column {
                return None;
            }

            let tag_opt = dom.tag_name(node_id);
            if let Some(tag) = tag_opt {
                if tag.eq_ignore_ascii_case("input")
                    && dom
                        .get_attribute(node_id, "type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
                {
                    return None;
                }
                if tag.eq_ignore_ascii_case("br") {
                    is_line_break = true;
                }
            }
            cell_colspan = dom
                .get_attribute(node_id, "colspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .map(|c| c.clamp(1, 32))
                .unwrap_or(1);
            // HTML §4.9.11: rowspan 0 spans the rest of the row group; the maximum is 65534.
            cell_rowspan = dom
                .get_attribute(node_id, "rowspan")
                .and_then(|s| s.trim().parse::<usize>().ok())
                .map(|r| r.min(65534))
                .unwrap_or(1);

            let b_type = match display_mode {
                Display::None | Display::Contents => return None,
                Display::Block
                | Display::ListItem
                | Display::Flex
                | Display::Grid
                | Display::Table
                | Display::TableRowGroup
                | Display::TableRow
                | Display::TableCell => BoxType::BlockNode(node_id),
                Display::Inline
                | Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid => {
                    BoxType::InlineNode(node_id)
                }
            };

            // Detect replaced elements (<img>, <input>, <textarea>, <button>, <select>)
            if let Some(tag) = tag_opt {
                if tag.eq_ignore_ascii_case("img") {
                    let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                    let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);

                    let (iw, ih) = if let Some(&(w, h)) = context.image_dimensions.get(&node_id) {
                        (w, h)
                    } else {
                        (16.0, 16.0)
                    };

                    // A missing dimension follows the given one at the natural aspect ratio.
                    let effective_w = match (attr_w, attr_h) {
                        (Some(w), _) => w,
                        (None, Some(ah)) if ih > 0.0 => ah * (iw / ih),
                        _ => iw,
                    };
                    let effective_h = match (attr_h, attr_w) {
                        (Some(h), _) => h,
                        (None, Some(aw)) if iw > 0.0 => aw * (ih / iw),
                        _ => ih,
                    };

                    intrinsic_size = Some(nirvana_core::geometry::Size::new(effective_w, effective_h));
                } else if tag.eq_ignore_ascii_case("svg") {
                    let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                    let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);
                    let vb = dom
                        .get_attribute(node_id, "viewBox")
                        .or_else(|| dom.get_attribute(node_id, "viewbox"))
                        .and_then(|s| {
                            let nums: Vec<f32> = s
                                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                                .filter(|t| !t.is_empty())
                                .filter_map(|t| t.parse::<f32>().ok())
                                .collect();
                            if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                                Some((nums[2], nums[3]))
                            } else {
                                None
                            }
                        });
                    let (w, h) = match (attr_w, attr_h, vb) {
                        (Some(w), Some(h), _) => (w, h),
                        (Some(w), None, Some((vw, vh))) => (w, (w * (vh / vw)).max(1.0)),
                        (None, Some(h), Some((vw, vh))) => ((h * (vw / vh)).max(1.0), h),
                        // Keep the viewBox aspect ratio while capping the default icon size, so
                        // CSS that sets only `height` (or only `width`) derives the other side
                        // correctly (e.g. a 112×32 logo at `height: 26px` is 91px wide).
                        (_, _, Some((vw, vh))) => {
                            let s = (48.0 / vw.max(vh)).min(1.0);
                            (vw * s, vh * s)
                        }
                        // No viewBox: a missing side takes the default object size, 300×150
                        // (CSS Images 3 §4.1; SVG 2 §8.2 `width`/`height` default to auto).
                        (Some(w), None, None) => (w, 150.0),
                        (None, Some(h), None) => (300.0, h),
                        (None, None, None) => (300.0, 150.0),
                    };
                    no_natural_width = attr_w.is_none() && vb.is_none();
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(w, h));
                } else if tag.eq_ignore_ascii_case("input") {
                    let input_type = dom
                        .get_attribute(node_id, "type")
                        .map(|t| t.to_ascii_lowercase())
                        .unwrap_or_default();
                    let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                    let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);

                    let (default_w, default_h) = match input_type.as_str() {
                        "submit" | "button" | "reset" => {
                            let label = dom.get_attribute(node_id, "value").unwrap_or("Submit");
                            // Content box only: the UA padding and border are added by layout.
                            let text_w = nirvana_font::measure_run(&style.font, label, style.font_size, style.letter_spacing);
                            (text_w.ceil(), (style.font_size * 1.15).ceil() + 1.0)
                        }
                        "checkbox" | "radio" => (13.0, 13.0),
                        "range" => (129.0, 16.0),
                        "color" => (44.0, 23.0),
                        _ => {
                            let size_cols = dom.get_attribute(node_id, "size").and_then(|s| s.parse::<f32>().ok());
                            (size_cols.map(|c| (c * 8.0).max(30.0)).unwrap_or(160.0), 24.0)
                        }
                    };

                    intrinsic_size = Some(nirvana_core::geometry::Size::new(
                        attr_w.unwrap_or(default_w),
                        attr_h.unwrap_or(default_h),
                    ));
                } else if tag.eq_ignore_ascii_case("textarea") {
                    let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                    let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);
                    let cols = dom.get_attribute(node_id, "cols").and_then(|s| s.parse::<f32>().ok());
                    let rows = dom.get_attribute(node_id, "rows").and_then(|s| s.parse::<f32>().ok());

                    let default_w = cols.map(|c| (c * 8.0).max(40.0)).unwrap_or(200.0);
                    let default_h = rows.map(|r| (r * 18.0).max(24.0)).unwrap_or(60.0);

                    intrinsic_size = Some(nirvana_core::geometry::Size::new(
                        attr_w.unwrap_or(default_w),
                        attr_h.unwrap_or(default_h),
                    ));
                } else if tag.eq_ignore_ascii_case("button") {
                    let has_element_child = dom
                        .children(node_id)
                        .into_iter()
                        .any(|c| dom.node_type(c) == Some(NodeType::Element));
                    // A styled button (flex/grid, or with ::before/::after content) lays out
                    // its children like any box; only a plain text button is a replaced control.
                    let styled_layout = style.display.is_flex()
                        || style.display.is_grid()
                        || [nirvana_style::compute::PseudoKind::Before, nirvana_style::compute::PseudoKind::After]
                            .into_iter()
                            .any(|k| {
                                style_tree.pseudo_style(node_id, k).is_some_and(|p| {
                                    p.display != Display::None
                                        && (p.content.resolve(dom, node_id).is_some()
                                            || (matches!(&p.content, nirvana_style::values::ContentKind::Text(t) if t.is_empty())
                                                && p.display != Display::Inline))
                                })
                            });
                    shrink_button = true;
                    if !has_element_child && !styled_layout {
                        let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                        let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);
                        let label = collect_descendant_text(dom, node_id);
                        let text_w = nirvana_font::measure_run(
                            &style.font,
                            label.trim(),
                            style.font_size,
                            style.letter_spacing,
                        );
                        // Content box of a shrink-to-fit button: its label (Chromium has no
                        // minimum width; padding and border come from the UA sheet).
                        let default_w = text_w.ceil();
                        let default_h = (style.font_size * 1.15).ceil() + 1.0;

                        intrinsic_size = Some(nirvana_core::geometry::Size::new(
                            attr_w.unwrap_or(default_w),
                            attr_h.unwrap_or(default_h),
                        ));
                    }
                } else if tag.eq_ignore_ascii_case("video") {
                    let attr_w = dom.get_attribute(node_id, "width").and_then(parse_html_dim);
                    let attr_h = dom.get_attribute(node_id, "height").and_then(parse_html_dim);
                    let (iw, ih) = if let Some(&(w, h)) = context.image_dimensions.get(&node_id) {
                        (w, h)
                    } else {
                        let vw = if context.viewport_width > 40.0 {
                            (context.viewport_width - 16.0).min(360.0)
                        } else {
                            320.0
                        };
                        (vw, (vw * 9.0 / 16.0).round())
                    };
                    let effective_w = attr_w.unwrap_or(iw);
                    let effective_h = attr_h.unwrap_or_else(|| {
                        if iw > 0.0 {
                            (effective_w * (ih / iw)).max(120.0)
                        } else {
                            ih
                        }
                    });
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(effective_w, effective_h));
                } else if tag.eq_ignore_ascii_case("audio")
                    // Chrome shows `<audio controls>` as a compact control bar; an audio
                    // without `controls` (or explicit CSS size) renders nothing.
                    && dom.get_attribute(node_id, "controls").is_some()
                {
                    let w = dom
                        .get_attribute(node_id, "width")
                        .and_then(parse_html_dim)
                        .unwrap_or(if context.viewport_width > 40.0 { (context.viewport_width - 16.0).min(360.0) } else { 300.0 });
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(w, dom.get_attribute(node_id, "height").and_then(parse_html_dim).unwrap_or(40.0)));
                } else if tag.eq_ignore_ascii_case("iframe")
                    || tag.eq_ignore_ascii_case("embed")
                    || tag.eq_ignore_ascii_case("object")
                {
                    // HTML §15.4.3: an iframe (and embed/object) is a replaced box sized by its
                    // width/height attributes, 300x150 when they're missing. Without this a
                    // video embed with no attributes collapsed to nothing.
                    let w = dom.get_attribute(node_id, "width").and_then(parse_html_dim).unwrap_or(300.0);
                    let h = dom.get_attribute(node_id, "height").and_then(parse_html_dim).unwrap_or(150.0);
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(w.max(0.0), h.max(0.0)));
                } else if tag.eq_ignore_ascii_case("canvas") {
                    // The bitmap size comes from the width/height attributes (300x150 default).
                    let w = dom.get_attribute(node_id, "width").and_then(parse_html_dim).unwrap_or(300.0);
                    let h = dom.get_attribute(node_id, "height").and_then(parse_html_dim).unwrap_or(150.0);
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(w.max(0.0), h.max(0.0)));
                } else if tag.eq_ignore_ascii_case("select") {
                    // The box shows the selected option's label (empty when none is) and is
                    // as wide as the widest option, plus room for the arrow, which the
                    // painter draws (not a letter "v" in the text).
                    let label = find_selected_option_text(dom, node_id);
                    let widest = select_option_labels(dom, node_id)
                        .iter()
                        .map(|l| nirvana_font::measure_run(&style.font, l, style.font_size, style.letter_spacing))
                        .fold(0.0_f32, f32::max);
                    let arrow = if style.appearance_none { 0.0 } else { SELECT_ARROW_SPACE };
                    text_content = Some(label);
                    intrinsic_size = Some(nirvana_core::geometry::Size::new(
                        (widest.ceil() + 8.0 + arrow).max(if style.appearance_none { 24.0 } else { 40.0 }),
                        26.0,
                    ));
                }
            }

            b_type
        }
        NodeType::Text => {
            if let Some(node) = dom.get_node(node_id)
                && let NodeData::Text(ref text) = node.data
            {
                // The parent's computed style decides how whitespace is processed
                // (CSS Text 3 §4.1), so it is looked up before any collapsing.
                let mut inherited_style: Option<&nirvana_style::values::ComputedValues> = None;
                let mut curr = dom.parent(node_id);
                while let Some(pid) = curr {
                    if let Some(s) = style_tree.get_style(pid) {
                        inherited_style = Some(s);
                        break;
                    }
                    curr = dom.parent(pid);
                }
                let default_style;
                let style = match inherited_style {
                    Some(s) => s,
                    None => {
                        default_style = nirvana_style::values::ComputedValues::default();
                        &default_style
                    }
                };

                let white_space = style.white_space;
                let collapsed = if white_space.preserves_spaces() {
                    text.replace("\r\n", "\n").replace('\r', "\n")
                } else if white_space.preserves_newlines() {
                    // pre-line: collapse spaces and tabs but keep every line break.
                    text.replace("\r\n", "\n")
                        .split('\n')
                        .map(|line| collapse_html_whitespace(line).trim().to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    collapse_html_whitespace(text)
                };
                if collapsed.is_empty() {
                    return None;
                }
                let preserved = white_space.preserves_spaces() || white_space.preserves_newlines();
                let has_nbsp = collapsed.contains('\u{00A0}');
                let trimmed = collapsed.trim();
                let keep_space_only = preserved
                    || has_nbsp
                    || (collapsed == " " && should_keep_single_space(dom, style_tree, node_id));
                if trimmed.is_empty() && !keep_space_only {
                    return None;
                }

                // The text's size comes from inline layout; nothing reads a size guessed here
                // (an up-front wrap at the viewport width used to set one for every text node).
                text_content = Some(collapsed);
            } else {
                return None;
            }
            BoxType::InlineNode(node_id)
        }
        NodeType::Comment | NodeType::Document => return None,
    };

    let skip_children = dom.tag_name(node_id).is_some_and(|t| {
        t.eq_ignore_ascii_case("select")
            || t.eq_ignore_ascii_case("textarea")
            || t.eq_ignore_ascii_case("svg")
            // Canvas fallback content is only for browsers without canvas support.
            || t.eq_ignore_ascii_case("canvas")
    }) || style_tree
        .get_style(node_id)
        // `content-visibility: hidden`: the element keeps its box, its contents are skipped
        // (only where layout containment applies: not on plain inlines or table parts).
        .is_some_and(|s| {
            s.content_visibility == nirvana_style::values::ContentVisibility::Hidden
                && s.display.takes_paint_containment()
                && !dom.tag_name(node_id).is_some_and(|t| t.eq_ignore_ascii_case("ruby"))
        });
    let closed_details = dom
        .tag_name(node_id)
        .is_some_and(|t| t.eq_ignore_ascii_case("details"))
        && dom.get_attribute(node_id, "open").is_none();

    let mut raw_children = Vec::new();
    if !skip_children {
        let mut saw_summary = false;
        for child in dom.composed_children(node_id) {
            if closed_details {
                if !saw_summary
                    && dom
                        .tag_name(child)
                        .is_some_and(|t| t.eq_ignore_ascii_case("summary"))
                {
                    saw_summary = true;
                } else {
                    continue;
                }
            }
            // CSS Display L3 §2.8: `display: contents` generates no box of its own; its
            // children are spliced directly into the parent's formatting context (essential
            // for responsive CSS Grid/Flex wrappers like BBC News).
            if style_tree
                .get_style(child)
                .is_some_and(|s| s.display == Display::Contents)
            {
                append_display_contents_children(
                    child,
                    dom,
                    style_tree,
                    context,
                    depth + 1,
                    &mut raw_children,
                );
            } else if depth + 1 >= MAX_LAYOUT_DEPTH {
                hoist_deep_content(child, dom, style_tree, context, &mut raw_children);
            } else if let Some(child_box) = build_box(child, dom, style_tree, context, depth + 1) {
                raw_children.push(child_box);
            }
        }
    }

    // Generated content (`::before` / `::after`) joins the children before anonymous-box
    // generation, so a block-level pseudo splits the inline flow like any block child.
    let parent_is_flex_or_grid = display_mode.is_flex() || display_mode.is_grid();
    for (kind, after) in [
        (nirvana_style::compute::PseudoKind::Before, false),
        (nirvana_style::compute::PseudoKind::After, true),
    ] {
        if let Some(pseudo_box) =
            build_pseudo_box(node_id, kind, after, parent_is_flex_or_grid, dom, style_tree, context.generated.as_deref())
        {
            if after {
                raw_children.push(pseudo_box);
            } else {
                raw_children.insert(0, pseudo_box);
            }
        }
    }

    // CSS Lists 3 §3: a list item's `::marker`. An inside marker is the item's first
    // inline; an outside one hangs in the margin and is drawn by paint.
    let mut outside_marker: Option<Box<crate::box_type::ListMarker>> = None;
    if let Some(generated) = context.generated.as_deref()
        && let Some(marker) = generated.marker(node_id)
        && style_tree.get_style(node_id).is_some_and(|s| s.display == Display::ListItem)
    {
        let mstyle = marker_style(node_id, style_tree);
        if marker.inside {
            if !marker.text.is_empty() {
                let mut marker_box = LayoutBox::new(BoxType::PseudoElement { host: node_id, after: false });
                marker_box.display_mode = Display::Inline;
                marker_box.text_content = Some(marker.text.clone());
                marker_box.pseudo_style = Some(Box::new(mstyle));
                marker_box.is_list_marker = true;
                raw_children.insert(0, marker_box);
            }
        } else {
            outside_marker = Some(Box::new(crate::box_type::ListMarker {
                text: marker.text.clone(),
                image: marker.image.clone(),
                style: Box::new(mstyle),
                float_inset: 0.0,
            }));
        }
    }

    // CSS 2.1 §17.2.1: table cells, rows and row groups outside a table get an anonymous
    // table around each run of them (`display: table-cell` columns, nav bars and centring
    // wrappers rely on this). Flex and grid items are blockified instead.
    if !display_mode.is_flex()
        && !display_mode.is_grid()
        && !matches!(display_mode, Display::Table | Display::TableRowGroup | Display::TableRow)
    {
        raw_children = wrap_orphan_table_parts(raw_children);
        // An `inline-table` is a table: the anonymous table inside fills it.
        // With an auto width it shrinks to the table, so the table shrinks too.
        if style_tree
            .get_style(node_id)
            .is_some_and(|s| s.inline_table && !matches!(s.width, nirvana_style::values::Length::Auto))
        {
            for c in raw_children.iter_mut() {
                if c.box_type == BoxType::AnonymousBlock && c.display_mode == Display::Table {
                    c.fills_container = true;
                }
            }
        }
    }

    let has_block_child = raw_children
        .iter()
        .any(|c| c.is_block_level() && !c.is_out_of_flow());
    let has_inline_child = raw_children
        .iter()
        .any(|c| c.is_inline_level() && !c.is_out_of_flow());

    // CSS 2.1 §9.2.1.1: Non-replaced inline wrappers (e.g. custom <react-partial>, <a><div>)
    // containing block-level children must lay out as block containers so block flow is preserved.
    let mut box_type = box_type;
    if has_block_child && display_mode == Display::Inline && intrinsic_size.is_none()
        && let BoxType::InlineNode(id) = box_type {
            box_type = BoxType::BlockNode(id);
            display_mode = Display::Block;
        }
    let is_flex_or_grid_container = display_mode.is_flex() || display_mode.is_grid();
    let is_table_container = matches!(display_mode, Display::Table | Display::TableRowGroup);
    let is_block_container = matches!(box_type, BoxType::BlockNode(_))
        && !is_flex_or_grid_container
        && !is_table_container;

    let final_children = if is_flex_or_grid_container {
        // W3C CSS Flexbox §4 & CSS Grid §4: direct children of flex/grid containers are
        // blockified flex/grid items (never wrapped in AnonymousBlock), and whitespace-only
        // text runs between items do not generate flex/grid items.
        let items = raw_children.into_iter().filter(|c| {
            !(c.children.is_empty()
                && !c.is_replaced()
                && !matches!(c.box_type, BoxType::PseudoElement { .. })
                && c.text_content.as_deref().is_some_and(|t| t.trim().is_empty()))
        });
        if display_mode.is_grid() {
            // CSS Grid §6.1: each run of text directly inside a grid container is wrapped
            // in an anonymous grid item. Laid out bare, a text run took default sizes, so
            // the "+" of a `display: grid; place-items: center` button sat off-centre.
            // The anonymous item inherits from the container (CSS 2.1 §9.2.1.1), so the
            // text keeps the container's font, colour and alignment.
            let anon_style = style_tree.get_style(node_id).map(|parent| {
                let mut st = nirvana_style::values::ComputedValues::default();
                nirvana_style::properties::inherit_from_parent(&mut st, parent);
                st.display = Display::Block;
                st
            });
            let mut wrapped: Vec<LayoutBox> = Vec::new();
            for c in items {
                let is_text_run = matches!(c.box_type, BoxType::InlineNode(_))
                    && c.children.is_empty()
                    && !c.is_replaced()
                    && c.text_content.is_some()
                    && !c.is_line_break;
                if is_text_run {
                    if let Some(last) = wrapped.last_mut()
                        && last.box_type == BoxType::AnonymousBlock
                        && last.display_mode == Display::Block
                    {
                        last.children.push(c);
                        continue;
                    }
                    let mut anon = LayoutBox::new(BoxType::AnonymousBlock);
                    anon.display_mode = Display::Block;
                    anon.pseudo_style = anon_style.clone().map(Box::new);
                    anon.children.push(c);
                    wrapped.push(anon);
                } else {
                    wrapped.push(c);
                }
            }
            wrapped
        } else {
            items.collect()
        }
    } else if is_table_container || display_mode == Display::TableRow {
        // CSS 2.1 §17.2.1: what a table, row group or row holds that is not its own kind of
        // child gets anonymous rows and cells around it.
        let is_caption = |c: &LayoutBox| {
            c.node_id().is_some_and(|id| {
                dom.tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case("caption"))
                    || style_tree.get_style(id).is_some_and(|s| s.table_group == 3)
            })
        };
        fix_table_children(display_mode, raw_children, &is_caption)
    } else if is_block_container && has_block_child && has_inline_child {
        // Coalesce inline children into AnonymousBlock boxes per CSS 2.1 §9.2.1.1
        let mut coalesced = Vec::new();
        let mut inline_run = Vec::new();

        // CSS 2.1 §16.6.1: a run holding only collapsible spaces sits at the start and end
        // of its line, so the spaces are removed and the run makes no line box at all.
        // CSS 2.1 §9.4.2 also treats a line as empty when it only holds inlines with no
        // margins, borders or padding (e.g. a custom element whose shadow tree is hidden).
        let only_collapsible_space = |run: &[LayoutBox]| run.iter().all(|c| is_phantom_inline(c, style_tree));
        let is_float = |c: &LayoutBox| {
            c.node_id()
                .and_then(|id| style_tree.get_style(id))
                .is_some_and(|cs| cs.float_mode != nirvana_style::values::FloatMode::None)
        };
        let keeps_newlines = style_tree.get_style(node_id).is_some_and(|s| s.white_space.preserves_newlines());
        for child in raw_children {
            if child.is_out_of_flow() {
                coalesced.push(child);
            } else if child.is_inline_level() {
                inline_run.push(child);
            } else if is_float(&child)
                && !inline_run.is_empty()
                && run_text_len(&inline_run) < 60
                && !inline_run.iter().any(|c| clears_floats(c, style_tree))
                && !has_forced_break(&inline_run, keeps_newlines)
            {
                // A float met after a short run of inline content (one line, e.g. an icon
                // or two) belongs on that same line (CSS 2.1 §9.5.1 rule 6). Placing it
                // first and keeping the run whole lets the inline content before and after
                // it share the line beside the float, as in a browser.
                coalesced.push(child);
            } else if is_float(&child) && !inline_run.is_empty() {
                // After a line break the float belongs to a later line: it stays in the run
                // and is placed on the line where it occurs.
                inline_run.push(child);
            } else {
                if !inline_run.is_empty() && !only_collapsible_space(&inline_run) {
                    let mut anon = LayoutBox::new(BoxType::AnonymousBlock);
                    anon.children = std::mem::take(&mut inline_run);
                    coalesced.push(anon);
                }
                inline_run.clear();
                coalesced.push(child);
            }
        }

        if !inline_run.is_empty() && !only_collapsible_space(&inline_run) {
            let mut anon = LayoutBox::new(BoxType::AnonymousBlock);
            anon.children = inline_run;
            coalesced.push(anon);
        }

        coalesced
    } else {
        raw_children
    };

    let mut layout_box = LayoutBox::new(box_type);
    layout_box.display_mode = display_mode;
    layout_box.position_mode = position_mode;
    layout_box.text_baseline = intrinsic_size.is_some()
        && dom.tag_name(node_id).is_some_and(|t| {
            t.eq_ignore_ascii_case("button")
                || t.eq_ignore_ascii_case("select")
                || (t.eq_ignore_ascii_case("input")
                    && !dom.get_attribute(node_id, "type").is_some_and(|ty| {
                        ty.eq_ignore_ascii_case("checkbox") || ty.eq_ignore_ascii_case("radio") || ty.eq_ignore_ascii_case("image")
                    }))
        });
    layout_box.intrinsic_size = intrinsic_size;
    layout_box.shrink_to_fit = shrink_button;
    layout_box.text_content = text_content;
    layout_box.is_line_break = is_line_break;
    layout_box.is_float = position_mode != nirvana_style::values::Position::Absolute
        && position_mode != nirvana_style::values::Position::Fixed
        && style_tree
            .get_style(node_id)
            .is_some_and(|s| s.float_mode != nirvana_style::values::FloatMode::None);
    layout_box.colspan = cell_colspan;
    layout_box.rowspan = cell_rowspan;
    layout_box.no_natural_width = no_natural_width;
    layout_box.no_natural_ratio = intrinsic_size.is_some()
        && dom.tag_name(node_id).is_some_and(|t| {
            ["button", "select", "textarea", "iframe", "embed", "object", "audio"]
                .iter()
                .any(|c| t.eq_ignore_ascii_case(c))
                || (t.eq_ignore_ascii_case("input")
                    && !dom.get_attribute(node_id, "type").is_some_and(|ty| ty.trim().eq_ignore_ascii_case("image")))
        });
    if display_mode == Display::TableRowGroup {
        layout_box.table_group = style_tree.get_style(node_id).map_or(0, |s| s.table_group);
    }
    let mut final_children = final_children;
    if display_mode == Display::Table {
        layout_box.column_widths = collect_column_widths(dom, style_tree, node_id);
        order_table_groups(&mut final_children);
    }

    layout_box.children = final_children;
    layout_box.list_marker = outside_marker;
    Some(layout_box)
}

/// Builds the box for a `::before` / `::after` pseudo-element, if it generates one.
fn build_pseudo_box(
    host: Id<Node>,
    kind: nirvana_style::compute::PseudoKind,
    after: bool,
    parent_is_flex_or_grid: bool,
    dom: &DomTree,
    style_tree: &StyleTree,
    generated: Option<&nirvana_style::lists::GeneratedContent>,
) -> Option<LayoutBox> {
    let pseudo_style = style_tree.pseudo_style(host, kind)?;
    if pseudo_style.display == Display::None {
        return None;
    }
    // Counters and quotes come from the counters walk, which knows document order.
    let walked = if matches!(pseudo_style.content, nirvana_style::values::ContentKind::Items(_)) {
        let slot = if after { nirvana_style::lists::GeneratedSlot::After } else { nirvana_style::lists::GeneratedSlot::Before };
        generated.and_then(|g| g.text(host, slot)).map(str::to_string)
    } else {
        None
    };
    // `content: ""` still generates a box (CSS Generated Content §2). Icons and clearfixes
    // rely on it; an empty plain inline adds nothing, so it is skipped.
    let empty_box = matches!(&pseudo_style.content, nirvana_style::values::ContentKind::Text(t) if t.is_empty())
        && (parent_is_flex_or_grid || pseudo_style.display != Display::Inline);
    let items_box = matches!(pseudo_style.content, nirvana_style::values::ContentKind::Items(_));
    let text = match walked.or_else(|| pseudo_style.content.resolve(dom, host)) {
        Some(text) => text,
        None if empty_box => String::new(),
        None => return None,
    };
    // A content list that resolves to nothing (a quote past the last pair, an empty
    // attribute) still generates its box, like `content: ""`.
    if text.is_empty() && items_box && !empty_box && pseudo_style.display == Display::Inline && !parent_is_flex_or_grid {
        return None;
    }
    let mut pseudo_box = LayoutBox::new(BoxType::PseudoElement { host, after });
    pseudo_box.display_mode = pseudo_style.display;
    pseudo_box.position_mode = pseudo_style.position;
    pseudo_box.pseudo_style = Some(Box::new(pseudo_style.clone()));
    if text.is_empty() {
        // An empty generated box has no text run; it is sized from its own style.
    } else if pseudo_box.is_block_level() {
        // A block-level pseudo holds its text in an anonymous inline child that only
        // carries the inherited properties (no second background or border).
        let mut text_style = nirvana_style::values::ComputedValues::default();
        nirvana_style::properties::inherit_from_parent(&mut text_style, pseudo_style);
        text_style.display = Display::Inline;
        let mut text_box = LayoutBox::new(BoxType::PseudoElement { host, after });
        text_box.display_mode = Display::Inline;
        text_box.text_content = Some(text);
        text_box.pseudo_style = Some(Box::new(text_style.clone()));
        if pseudo_style.display.is_grid() {
            // CSS Grid §6.1: the text of a `display: grid` ::before (a check mark centred
            // in a circle) is an anonymous grid item; laid out bare it was never painted.
            let mut anon = LayoutBox::new(BoxType::AnonymousBlock);
            anon.display_mode = Display::Block;
            let mut anon_style = text_style;
            anon_style.display = Display::Block;
            anon.pseudo_style = Some(Box::new(anon_style));
            anon.children.push(text_box);
            pseudo_box.children.push(anon);
        } else {
            pseudo_box.children.push(text_box);
        }
    } else {
        pseudo_box.text_content = Some(text);
    }
    Some(pseudo_box)
}

/// Whether an inline-level box contributes nothing to a line box: a collapsible space, or a
/// plain inline element without margins, borders or padding whose content is itself phantom.
fn is_phantom_inline(b: &LayoutBox, style_tree: &StyleTree) -> bool {
    use nirvana_style::values::Length;
    if b.is_replaced() || b.is_line_break {
        return false;
    }
    if let Some(t) = b.text_content.as_deref() {
        return b.children.is_empty() && t == " ";
    }
    let BoxType::InlineNode(id) = b.box_type else { return false };
    if b.display_mode != Display::Inline {
        return false;
    }
    let Some(st) = style_tree.get_style(id) else { return false };
    let zero = |l: &Length| match l {
        Length::Auto => true,
        Length::Px(v) | Length::Percent(v) => *v == 0.0,
        Length::Calc(_) => false,
    };
    [&st.margin_left, &st.margin_right, &st.padding_left, &st.padding_right, &st.padding_top, &st.padding_bottom]
        .iter()
        .all(|l| zero(l))
        && st.border_left_width == 0.0
        && st.border_right_width == 0.0
        && b.children.iter().all(|c| is_phantom_inline(c, style_tree))
}

fn parse_html_dim(val: &str) -> Option<f32> {
    val.trim().strip_suffix("px").unwrap_or(val.trim()).parse::<f32>().ok()
}

fn collect_descendant_text(dom: &DomTree, node_id: Id<Node>) -> String {
    let mut s = String::new();
    for child in dom.children(node_id) {
        match dom.node_type(child) {
            Some(NodeType::Text) => {
                if let Some(n) = dom.get_node(child)
                    && let NodeData::Text(ref t) = n.data
                {
                    s.push_str(t);
                }
            }
            Some(NodeType::Element) => {
                s.push_str(&collect_descendant_text(dom, child));
            }
            _ => {}
        }
    }
    s
}

/// Content nested past [`MAX_LAYOUT_DEPTH`]: its text and childless elements (images,
/// inputs, empty boxes) join the deepest allowed box as children, in document order, the way
/// the HTML parser flattens past its own limit. The containers in between lose their own
/// boxes, but nothing the page shows is dropped and the walk needs no recursion.
fn hoist_deep_content(
    top: Id<Node>,
    dom: &DomTree,
    style_tree: &StyleTree,
    context: &LayoutContext,
    out: &mut Vec<LayoutBox>,
) {
    const MAX_HOISTED: usize = 50_000;
    let mut stack = vec![top];
    let mut hoisted = 0usize;
    while let Some(node) = stack.pop() {
        if hoisted >= MAX_HOISTED {
            break;
        }
        let is_element = dom.node_type(node) == Some(NodeType::Element);
        if is_element && style_tree.get_style(node).is_none_or(|s| s.display == Display::None) {
            continue;
        }
        let kids = dom.composed_children(node);
        if is_element && !kids.is_empty() {
            // Children are pushed last-first so they pop in document order.
            stack.extend(kids.into_iter().rev());
            continue;
        }
        if let Some(b) = build_box(node, dom, style_tree, context, MAX_LAYOUT_DEPTH - 1) {
            out.push(b);
            hoisted += 1;
        }
    }
}

fn append_display_contents_children(
    node_id: Id<Node>,
    dom: &DomTree,
    style_tree: &StyleTree,
    context: &LayoutContext,
    depth: usize,
    out: &mut Vec<LayoutBox>,
) {
    if depth >= MAX_LAYOUT_DEPTH {
        return;
    }
    for child in dom.composed_children(node_id) {
        if style_tree
            .get_style(child)
            .is_some_and(|s| s.display == Display::Contents)
        {
            append_display_contents_children(child, dom, style_tree, context, depth + 1, out);
        } else if depth + 1 >= MAX_LAYOUT_DEPTH {
            hoist_deep_content(child, dom, style_tree, context, out);
        } else if let Some(child_box) = build_box(child, dom, style_tree, context, depth + 1) {
            out.push(child_box);
        }
    }
}

/// Width kept at the end of a `<select>` box for its drop-down arrow, CSS px.
pub const SELECT_ARROW_SPACE: f32 = 20.0;

/// An option's label (HTML §4.10.10): its `label` attribute when not empty, otherwise
/// its text with whitespace collapsed.
fn option_label(dom: &DomTree, opt: Id<Node>) -> String {
    if let Some(l) = dom.get_attribute(opt, "label").filter(|l| !l.is_empty()) {
        return l.to_string();
    }
    collect_descendant_text(dom, opt).split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// The labels of a select's options, in tree order.
fn select_option_labels(dom: &DomTree, select_id: Id<Node>) -> Vec<String> {
    dom.select_options(select_id).into_iter().map(|o| option_label(dom, o)).collect()
}

fn find_selected_option_text(dom: &DomTree, select_id: Id<Node>) -> String {
    // The option the select shows now (script and the user can change it).
    if let Some(&shown) = dom.selected_options(select_id).first() {
        return option_label(dom, shown);
    }
    let mut first_opt = None;
    let mut stack = dom.children(select_id);
    stack.reverse();
    while let Some(cid) = stack.pop() {
        if dom.tag_name(cid).is_some_and(|t| t.eq_ignore_ascii_case("option")) {
            let txt = collect_descendant_text(dom, cid).trim().to_string();
            if dom.get_attribute(cid, "selected").is_some() {
                return txt;
            }
            if first_opt.is_none() && !txt.is_empty() {
                first_opt = Some(txt);
            }
        } else {
            let mut kids = dom.children(cid);
            kids.reverse();
            stack.extend(kids);
        }
    }
    first_opt.unwrap_or_default()
}

/// Returns whether a sibling node participates as visible inline content for whitespace preservation.
fn is_inline_content_sibling(dom: &DomTree, style_tree: &StyleTree, sib_id: Id<Node>) -> bool {
    match dom.node_type(sib_id) {
        Some(NodeType::Element) => {
            if dom
                .tag_name(sib_id)
                .is_some_and(|t| t.eq_ignore_ascii_case("br"))
            {
                return false;
            }
            style_tree
                .get_style(sib_id)
                .is_some_and(|s| matches!(
                    s.display,
                    Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
                ))
        }
        Some(NodeType::Text) => dom.get_node(sib_id).is_some_and(|n| match n.data {
            NodeData::Text(ref t) => !t.trim().is_empty(),
            _ => false,
        }),
        _ => false,
    }
}

/// Preserves collapsed single-space text nodes between adjacent inline siblings even inside block/table cells.
fn should_keep_single_space(dom: &DomTree, style_tree: &StyleTree, node_id: Id<Node>) -> bool {
    let Some(pid) = dom.parent(node_id) else {
        return false;
    };
    let parent_inline = style_tree
        .get_style(pid)
        .is_some_and(|s| s.display == Display::Inline);
    if parent_inline {
        return true;
    }

    let siblings = dom.children(pid);
    let Some(pos) = siblings.iter().position(|&id| id == node_id) else {
        return false;
    };

    let skip = |&id: &Id<Node>| -> bool {
        match dom.node_type(id) {
            Some(NodeType::Comment) => true,
            Some(NodeType::Text) => dom.get_node(id).is_some_and(|n| match n.data {
                NodeData::Text(ref t) => t.trim().is_empty(),
                _ => true,
            }),
            Some(NodeType::Element) => style_tree
                .get_style(id)
                .is_some_and(|s| s.display == Display::None),
            _ => true,
        }
    };
    let prev = siblings[..pos].iter().rev().copied().find(|id| !skip(id));
    let next = siblings[pos + 1..].iter().copied().find(|id| !skip(id));

    matches!(
        (prev, next),
        (Some(p), Some(n))
            if is_inline_content_sibling(dom, style_tree, p)
                && is_inline_content_sibling(dom, style_tree, n)
    )
}

/// Characters of text inside a run of inline boxes (a cheap "is this one short line" test).
fn run_text_len(run: &[LayoutBox]) -> usize {
    fn walk(b: &LayoutBox) -> usize {
        b.text_content.as_deref().map_or(0, |t| t.trim().len()) + b.children.iter().map(walk).sum::<usize>()
    }
    run.iter().map(walk).sum()
}

/// Whether a run of inline content holds a forced line break: a `<br>`, or a newline that
/// `white-space` keeps.
fn has_forced_break(run: &[LayoutBox], keeps_newlines: bool) -> bool {
    fn walk(b: &LayoutBox, nl: bool) -> bool {
        b.is_line_break
            || (nl && b.text_content.as_deref().is_some_and(|t| t.contains('\n')))
            || b.children.iter().any(|c| walk(c, nl))
    }
    run.iter().any(|b| walk(b, keeps_newlines))
}

/// Whether an inline-level box is (or holds) a `<br>` that clears floats: content after it
/// starts below them, so a following float must not be hoisted above it.
fn clears_floats(b: &LayoutBox, style_tree: &StyleTree) -> bool {
    (b.is_line_break
        && b.node_id()
            .and_then(|id| style_tree.get_style(id))
            .is_some_and(|s| s.clear != nirvana_style::values::ClearMode::None))
        || b.children.iter().any(|c| clears_floats(c, style_tree))
}

/// CSS 2.1 §17.2: the first `table-header-group` is drawn above every other row and
/// the first `table-footer-group` below them, wherever they sit in the source (old
/// pages put `<tfoot>` before `<tbody>`). Later header or footer groups stay where they
/// are, as body groups.
fn order_table_groups(children: &mut Vec<LayoutBox>) {
    let is_group = |c: &LayoutBox, kind: u8| {
        c.display_mode == Display::TableRowGroup && c.table_group == kind && !c.is_out_of_flow() && !c.is_float
    };
    if let Some(i) = children.iter().position(|c| is_group(c, 1)) {
        // After any captions and column boxes at the start, before the first row.
        let first_row = children
            .iter()
            .position(|c| matches!(c.display_mode, Display::TableRow | Display::TableRowGroup))
            .unwrap_or(0);
        if i > first_row {
            let head = children.remove(i);
            children.insert(first_row, head);
        }
    }
    if let Some(i) = children.iter().position(|c| is_group(c, 2)) {
        let last_row = children
            .iter()
            .rposition(|c| matches!(c.display_mode, Display::TableRow | Display::TableRowGroup))
            .unwrap_or(i);
        if i < last_row {
            let foot = children.remove(i);
            children.insert(last_row, foot);
        }
    }
}

fn is_orphan_table_part(c: &LayoutBox) -> bool {
    matches!(c.display_mode, Display::TableCell | Display::TableRow | Display::TableRowGroup)
        && !c.is_out_of_flow()
        && !c.is_float
}

fn is_collapsible_whitespace(c: &LayoutBox) -> bool {
    c.children.is_empty()
        && !c.is_replaced()
        && !matches!(c.box_type, BoxType::PseudoElement { .. })
        && c.text_content.as_deref().is_some_and(|t| t.trim().is_empty())
}

/// CSS 2.1 §17.2.1 rules 1 and 2 for the children of a table, row group or row:
/// white space between table parts is dropped; in a row, each run of children that are
/// not cells is wrapped in an anonymous cell; in a table or row group, each run of
/// children that are not rows (nor row groups and captions, for a table) is wrapped in an
/// anonymous row, whose own children then follow the row rule. Out-of-flow children are
/// left in place.
fn fix_table_children(parent: Display, children: Vec<LayoutBox>, is_caption: &dyn Fn(&LayoutBox) -> bool) -> Vec<LayoutBox> {
    // Absolutely positioned children are placed by their containing block and stay as
    // they are, as in other engines.
    let proper = |c: &LayoutBox| c.is_out_of_flow() || match parent {
        Display::TableRow => c.display_mode == Display::TableCell,
        Display::TableRowGroup => c.display_mode == Display::TableRow,
        _ => matches!(c.display_mode, Display::TableRow | Display::TableRowGroup) || is_caption(c),
    };
    let wrap = |run: Vec<LayoutBox>| -> LayoutBox {
        let mut b = LayoutBox::new(BoxType::AnonymousBlock);
        if parent == Display::TableRow {
            b.display_mode = Display::TableCell;
            b.children = run;
        } else {
            b.display_mode = Display::TableRow;
            b.children = fix_table_children(Display::TableRow, run, is_caption);
        }
        b
    };
    let mut out = Vec::with_capacity(children.len());
    let mut run: Vec<LayoutBox> = Vec::new();
    let flush = |run: &mut Vec<LayoutBox>, out: &mut Vec<LayoutBox>| {
        // White space at either end of a run sits between table parts and makes no box.
        while run.last().is_some_and(is_collapsible_whitespace) {
            run.pop();
        }
        let lead = run.iter().take_while(|c| is_collapsible_whitespace(c)).count();
        run.drain(..lead);
        if !run.is_empty() {
            out.push(wrap(std::mem::take(run)));
        }
    };
    for child in children {
        if proper(&child) {
            flush(&mut run, &mut out);
            out.push(child);
        } else {
            run.push(child);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Wraps each run of table cells, rows and row groups that sit outside a table in an
/// anonymous table, with anonymous rows around runs of cells (CSS 2.1 §17.2.1). White
/// space between the parts of one run belongs to no box.
fn wrap_orphan_table_parts(children: Vec<LayoutBox>) -> Vec<LayoutBox> {
    if !children.iter().any(is_orphan_table_part) {
        return children;
    }
    fn make_table(run: Vec<LayoutBox>) -> LayoutBox {
        let mut table = LayoutBox::new(BoxType::AnonymousBlock);
        table.display_mode = Display::Table;
        let mut cells = Vec::new();
        for part in run {
            if part.display_mode == Display::TableCell {
                cells.push(part);
                continue;
            }
            if !cells.is_empty() {
                let mut row = LayoutBox::new(BoxType::AnonymousBlock);
                row.display_mode = Display::TableRow;
                row.children = std::mem::take(&mut cells);
                table.children.push(row);
            }
            table.children.push(part);
        }
        if !cells.is_empty() {
            let mut row = LayoutBox::new(BoxType::AnonymousBlock);
            row.display_mode = Display::TableRow;
            row.children = cells;
            table.children.push(row);
        }
        order_table_groups(&mut table.children);
        table
    }
    let mut out = Vec::with_capacity(children.len());
    let mut run: Vec<LayoutBox> = Vec::new();
    let mut held_space: Vec<LayoutBox> = Vec::new();
    for child in children {
        if is_orphan_table_part(&child) {
            held_space.clear();
            run.push(child);
        } else if !run.is_empty() && is_collapsible_whitespace(&child) {
            held_space.push(child);
        } else {
            if !run.is_empty() {
                out.push(make_table(std::mem::take(&mut run)));
                out.append(&mut held_space);
            }
            out.push(child);
        }
    }
    if !run.is_empty() {
        out.push(make_table(run));
        out.append(&mut held_space);
    }
    out
}

/// Column widths a table's `<col>` and `<colgroup>` elements give, in column order
/// (CSS 2.1 §17.3; HTML `span` repeats an element over several columns).
fn collect_column_widths(dom: &DomTree, style_tree: &StyleTree, table: Id<Node>) -> Vec<nirvana_style::values::Length> {
    use nirvana_style::values::Length;
    const MAX_COLUMNS: usize = 1000;
    let span_of = |id: Id<Node>| {
        dom.get_attribute(id, "span")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map_or(1, |n| n.clamp(1, MAX_COLUMNS))
    };
    // In an auto-width table a percentage column has nothing definite to resolve against
    // (the table's width comes from its columns), so it sizes like an auto column.
    let auto_table = style_tree.get_style(table).is_none_or(|s| matches!(s.width, Length::Auto));
    let width_of = |id: Id<Node>| {
        let Some(st) = style_tree.get_style(id) else {
            return Length::Auto;
        };
        let px = |l: &Length| match l {
            Length::Px(v) => Some(*v),
            _ => None,
        };
        // `width`, limited by `max-width` and then raised to `min-width`, as for any box.
        let mut w = px(&st.width);
        if let (Some(v), Some(m)) = (w, px(&st.max_width)) {
            w = Some(v.min(m));
        }
        if let Some(m) = px(&st.min_width).filter(|m| *m > 0.0) {
            w = Some(w.map_or(m, |v| v.max(m)));
        }
        match (w, &st.width) {
            (Some(v), _) => Length::Px(v),
            (None, _) if auto_table => Length::Auto,
            (None, other) => *other,
        }
    };
    // `<col>` / `<colgroup>`, or any element styled `display: table-column(-group)`.
    let is_tag = |id: Id<Node>, t: &str| {
        let kind = style_tree.get_style(id).map_or(0, |s| s.table_group);
        dom.tag_name(id).is_some_and(|n| n.eq_ignore_ascii_case(t))
            || (t == "col" && kind == 4)
            || (t == "colgroup" && kind == 5)
    };
    let mut out = Vec::new();
    for child in dom.children(table) {
        if is_tag(child, "colgroup") {
            let group_w = width_of(child);
            let cols: Vec<_> = dom.children(child).into_iter().filter(|c| is_tag(*c, "col")).collect();
            if cols.is_empty() {
                out.extend(std::iter::repeat_n(group_w, span_of(child)));
            } else {
                for col in cols {
                    let w = match width_of(col) {
                        Length::Auto => group_w,
                        w => w,
                    };
                    out.extend(std::iter::repeat_n(w, span_of(col)));
                }
            }
        } else if is_tag(child, "col") {
            out.extend(std::iter::repeat_n(width_of(child), span_of(child)));
        }
        if out.len() >= MAX_COLUMNS {
            out.truncate(MAX_COLUMNS);
            break;
        }
    }
    out
}
