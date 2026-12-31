//! `line-clamp` / `-webkit-line-clamp` (CSS Overflow 4 §5): keep the first lines of a
//! block, hide everything after them, and end the last kept line with an ellipsis.
//!
//! Lines are counted through the block's own formatting context: text in nested block
//! boxes counts, but a child that starts an independent formatting context (a box with
//! `overflow: hidden`, a flex or grid container, an inline-block, an image) is one solid
//! piece whose lines do not count. Content after the clamp point is not drawn and takes
//! no room.

use crate::block_flow_text::measure_styled;
use crate::box_type::{LayoutBox, TextRun};
use nirvana_core::geometry::Rect;
use nirvana_style::values::{ComputedValues, Display};

/// Where the clamp point falls.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ClampLimit {
    /// After the Nth line (`line-clamp: N`); 0 clamps nothing.
    Lines(u32),
    /// After the last line that ends at or above this y (`line-clamp: auto` with a
    /// `max-height`).
    Bottom(f32),
}

/// Clamps `lbox`'s laid-out content.
///
/// Returns the bottom edge (absolute y) of the kept content, which the caller uses as the
/// block's auto height (floats left out), or `None` when the block holds no lines.
pub(crate) fn apply_line_clamp(lbox: &mut LayoutBox, limit: ClampLimit, right_edge: f32, ell: &Ellipsis) -> Option<f32> {
    let mut spans: Vec<Span> = Vec::new();
    for c in &lbox.children {
        collect_spans(c, &mut spans);
    }
    for run in &lbox.text_runs {
        if !run.text.trim().is_empty() {
            spans.push(Span::new(run.rect.y(), run.rect.y() + run.rect.height(), true));
        }
    }
    if spans.is_empty() {
        return None;
    }
    spans.sort_by(|a, b| a.top.total_cmp(&b.top));

    // Group runs into lines: a run starts a new line when it sits below the current one.
    // A block-level piece of its own formatting context holds no lines of this block, but
    // the gap after it is still a place to clamp (`line-clamp: auto`).
    let mut pieces: Vec<Span> = Vec::new();
    for sp in spans {
        match pieces.last_mut() {
            Some(last) if sp.line && last.line && sp.top < last.bottom - 1.0 => {
                last.bottom = last.bottom.max(sp.bottom);
                last.end = last.end.max(sp.end);
            }
            _ => pieces.push(sp),
        }
    }
    let keep = match limit {
        ClampLimit::Lines(n) => {
            let mut lines = 0;
            pieces
                .iter()
                .position(|p| {
                    lines += usize::from(p.line);
                    p.line && lines == n as usize
                })
                .map_or(pieces.len(), |i| i + 1)
        }
        ClampLimit::Bottom(y) => pieces.iter().take_while(|p| p.end <= y + 0.5).count(),
    };
    if keep == 0 && matches!(limit, ClampLimit::Bottom(_)) {
        // Not even the first line fits in the block's size: nothing is shown, and the
        // content takes no room.
        let top = lbox.dimensions.content.y();
        hide_after(lbox, top);
        return Some(top);
    }
    if keep == 0 || !pieces[..keep].iter().any(|p| p.line) {
        return None;
    }
    let last = pieces[keep - 1];
    let (last_top, last_bottom) = (last.top, last.bottom);
    // Nothing after the clamp point: the block is shown whole (still without growing to
    // hold its floats, as a clamped block does not).
    let clamped = has_content_after(lbox, last_bottom);
    if clamped {
        hide_after(lbox, last_bottom);
        // A clamp point after a block-level piece ends no line, so nothing gets the
        // ellipsis.
        if last.line {
            ellipsize_last_run(lbox, last_top, last_bottom, right_edge, ell);
        }
    }
    // The block ends at the clamp point, or at the bottom of a kept piece that reaches
    // further (a nested block's end padding, a monolithic child on the last line).
    let bottom = lbox
        .children
        .iter()
        .filter(|c| !c.is_out_of_flow() && !c.is_float && c.is_block_level())
        .map(|c| {
            let mb = c.dimensions.margin_box();
            mb.y() + mb.height()
        })
        .fold(last_bottom, f32::max);
    if clamped {
        let content = lbox.dimensions.content;
        clip_floats(lbox, bottom.max(content.y()));
    }
    Some(bottom)
}

/// Cuts the floats kept before the clamp point at the clamped block's content edge: they
/// are not hidden, but they draw no further than the block does (CSS Overflow 4 §5.2).
fn clip_floats(b: &mut LayoutBox, edge: f32) {
    for c in &mut b.children {
        if c.is_out_of_flow() {
            continue;
        }
        if c.is_float {
            let d = &mut c.dimensions;
            let bb = d.border_box();
            if bb.y() + bb.height() > edge {
                let chrome = d.padding.top + d.padding.bottom + d.border.top + d.border.bottom;
                d.content.size.height = (edge - bb.y() - chrome).max(0.0);
                d.margin.bottom = 0.0;
            }
        } else if !is_monolithic(c) {
            clip_floats(c, edge);
        }
    }
}

/// A box whose inside is its own formatting context: its lines are not the clamped
/// block's lines.
fn is_monolithic(b: &LayoutBox) -> bool {
    b.independent_fc
        || b.is_float
        || b.is_replaced()
        || matches!(
            b.display_mode,
            Display::InlineBlock
                | Display::InlineFlex
                | Display::InlineGrid
                | Display::Flex
                | Display::Grid
                | Display::Table
                | Display::TableRow
                | Display::TableRowGroup
                | Display::TableCell
        )
}

/// A line of the clamped block, or a block-level piece of its own formatting context.
#[derive(Debug, Clone, Copy)]
struct Span {
    top: f32,
    bottom: f32,
    /// Where the clamped block's content would end with the clamp point here: past the
    /// end padding, border and margin of the blocks the line sits in, and past the whole
    /// of a block whose height is set larger than its lines (CSS Overflow 4 §5.3).
    end: f32,
    line: bool,
}

impl Span {
    fn new(top: f32, bottom: f32, line: bool) -> Self {
        Self { top, bottom, end: bottom, line }
    }
}

/// Whether a block's height is set rather than taken from its content (a `height` or
/// `min-height` that leaves it taller than its in-flow content, or a `height` that its
/// content overflows): clamping inside it leaves its height as it is.
fn is_sized(b: &LayoutBox) -> bool {
    let content = b.dimensions.content;
    let in_flow = || b.children.iter().filter(|c| !c.is_out_of_flow() && !c.is_float);
    let runs = || b.text_runs.iter().map(|r| r.rect.y() + r.rect.height());
    let bottom = content.y() + content.height();
    let with_margins = in_flow()
        .map(|c| {
            let mb = c.dimensions.margin_box();
            mb.y() + mb.height()
        })
        .chain(runs())
        .fold(content.y(), f32::max);
    // A last child's end margin may collapse through, so the borders bound the content.
    let borders = in_flow()
        .map(|c| {
            let bb = c.dimensions.border_box();
            bb.y() + bb.height()
        })
        .chain(runs())
        .fold(content.y(), f32::max);
    bottom > with_margins + 0.5 || bottom < borders - 0.5
}

fn collect_spans(b: &LayoutBox, out: &mut Vec<Span>) {
    if b.is_out_of_flow() || b.is_float {
        return;
    }
    if is_monolithic(b) {
        // An atomic inline sits on a line and makes it count; a block-level piece
        // (an `overflow: hidden` div, a table) is not a line.
        let mb = b.dimensions.margin_box();
        if mb.height() > 0.0 {
            out.push(Span::new(mb.y(), mb.y() + mb.height(), b.is_inline_level()));
        }
        return;
    }
    for run in &b.text_runs {
        if !run.text.trim().is_empty() {
            out.push(Span::new(run.rect.y(), run.rect.y() + run.rect.height(), true));
        }
    }
    let from = out.len();
    for c in &b.children {
        collect_spans(c, out);
    }
    if b.is_block_level() {
        let d = &b.dimensions;
        let content = d.content;
        let sized = is_sized(b).then_some(content.y() + content.height());
        let trail = d.padding.bottom + d.border.bottom + d.margin.bottom;
        for sp in &mut out[from..] {
            sp.end = sized.map_or(sp.end, |h| sp.end.max(h)) + trail;
        }
    }
}

fn starts_after(b: &LayoutBox, cutoff: f32) -> bool {
    let bb = b.dimensions.border_box();
    bb.y() >= cutoff - 0.5
}

/// Whether anything that would be drawn lies after the clamp point.
fn has_content_after(b: &LayoutBox, cutoff: f32) -> bool {
    if b.text_runs.iter().any(|r| !r.text.trim().is_empty() && r.rect.y() + r.rect.height() * 0.5 > cutoff) {
        return true;
    }
    b.children.iter().any(|c| {
        if c.is_out_of_flow() {
            return false;
        }
        if starts_after(c, cutoff) {
            let bb = c.dimensions.border_box();
            // An empty box (whitespace, a zero-height wrapper) does not count.
            return bb.height() > 0.0 || c.text_runs.iter().any(|r| !r.text.trim().is_empty());
        }
        !is_monolithic(c) && has_content_after(c, cutoff)
    })
}

/// Drops the text runs and boxes after the clamp point, and ends the boxes that hold the
/// last kept line at that line.
fn hide_after(b: &mut LayoutBox, cutoff: f32) {
    b.text_runs.retain(|r| r.rect.y() + r.rect.height() * 0.5 <= cutoff);
    let flow_block = |c: &LayoutBox| !c.is_out_of_flow() && !c.is_float && c.is_block_level();
    let last_hidden = b.children.iter().rev().find(|c| flow_block(c)).is_some_and(|c| starts_after(c, cutoff));
    let through = last_hidden && b.dimensions.padding.bottom == 0.0 && b.dimensions.border.bottom == 0.0 && !is_sized(b);
    b.children.retain(|c| c.is_out_of_flow() || !starts_after(c, cutoff));
    // The hidden last child's bottom margin no longer collapses through this box: the
    // last kept child's does instead (CSS 2.1 §8.3.1 on the clamped content).
    if last_hidden && let Some(own) = b.own_margin_bottom {
        let kept = b.children.iter_mut().rev().find(|c| flow_block(c));
        b.dimensions.margin.bottom = match kept {
            Some(k) if through => {
                let m = k.dimensions.margin.bottom;
                k.dimensions.margin.bottom = 0.0;
                crate::block::collapse_margins(own, m)
            }
            _ => own,
        };
    }
    for c in &mut b.children {
        if c.is_out_of_flow() || is_monolithic(c) {
            continue;
        }
        let sized = is_sized(c);
        hide_after(c, cutoff);
        // A block holding the clamp point ends there (keeping its own bottom padding
        // and border).
        if c.is_block_level() {
            let content = c.dimensions.content;
            // A block of set height keeps it.
            if content.y() + content.height() > cutoff && !sized {
                let kept = c
                    .children
                    .iter()
                    .filter(|k| !k.is_out_of_flow() && !k.is_float && k.is_block_level())
                    .map(|k| {
                        let mb = k.dimensions.margin_box();
                        mb.y() + mb.height()
                    })
                    .fold(cutoff, f32::max);
                c.dimensions.content.size.height = (kept - content.y()).max(0.0);
            }
        } else {
            // An inline box spanning the clamp point (a `white-space: pre` text box holding
            // several lines) keeps only its kept lines, so the hidden ones are not
            // scrollable overflow (CSS Overflow 4 §5: they are ink overflow at most).
            let content = c.dimensions.content;
            if content.y() < cutoff && content.y() + content.height() > cutoff {
                c.dimensions.content.size.height = cutoff - content.y();
            }
        }
    }
}

/// The ellipsis that ends the last kept line: drawn in the clamped block's own style
/// (CSS Overflow 4 §5.2), whatever inline box the line ends in.
#[derive(Debug, Clone, PartialEq)]
pub struct Ellipsis {
    font: nirvana_font::ResolvedFont,
    font_size: f32,
    letter_spacing: f32,
    width: f32,
    /// Whether the block's text wraps at spaces (`white-space` other than `pre` and
    /// `nowrap`): only there does the ellipsis push whole words off the line.
    wraps: bool,
}

impl Ellipsis {
    /// Whether `run` is drawn in the ellipsis's own font, size and spacing.
    fn matches(&self, run: &TextRun) -> bool {
        std::sync::Arc::ptr_eq(&self.font.face, &run.font.face)
            && self.font.synthetic_bold == run.font.synthetic_bold
            && self.font.synthetic_italic == run.font.synthetic_italic
            && (self.font_size - run.font_size).abs() < 0.01
            && (self.letter_spacing - run.letter_spacing).abs() < 0.01
    }

    pub(crate) fn of(style: &ComputedValues) -> Self {
        let font = style.font.clone();
        let width = measure_styled(&font, "\u{2026}", style.font_size, style.letter_spacing, false);
        Self { font, font_size: style.font_size, letter_spacing: style.letter_spacing, width, wraps: style.white_space.wraps() }
    }
}

fn ellipsize_last_run(b: &mut LayoutBox, top: f32, bottom: f32, right_edge: f32, ell: &Ellipsis) {
    // The ellipsis goes after the right-most run of the last kept line. Where it does not
    // fit after even one word of that run, the run wraps away whole and the ellipsis moves
    // to the run before it; the first run on the line is cut inside its word instead.
    loop {
        let mut runs = Vec::new();
        line_run_xs(b, top, bottom, &mut runs);
        let Some(target_x) = runs.iter().copied().reduce(f32::max) else { return };
        let last_on_line = runs.len() == 1;
        match rewrite_run(b, top, bottom, target_x, right_edge, last_on_line || !ell.wraps, ell) {
            Rewrite::Done(None) => return,
            Rewrite::Done(Some(run)) => {
                b.text_runs.push(run);
                return;
            }
            Rewrite::NotFound => return,
            Rewrite::NoRoom => {
                if !drop_run(b, top, bottom, target_x) {
                    return;
                }
            }
        }
    }
}

/// What [`rewrite_run`] did.
enum Rewrite {
    /// The run now ends with the ellipsis, or before this ellipsis run of its own.
    Done(Option<TextRun>),
    /// Not one word of the run fits before the ellipsis.
    NoRoom,
    /// No run sits at that x on the line.
    NotFound,
}

fn on_line(y: f32, h: f32, top: f32, bottom: f32) -> bool {
    let mid = y + h * 0.5;
    mid >= top && mid <= bottom
}

fn line_run_xs(b: &LayoutBox, top: f32, bottom: f32, out: &mut Vec<f32>) {
    for r in &b.text_runs {
        if !r.text.trim().is_empty() && on_line(r.rect.y(), r.rect.height(), top, bottom) {
            out.push(r.rect.x());
        }
    }
    for c in &b.children {
        if !c.is_out_of_flow() && !is_monolithic(c) {
            line_run_xs(c, top, bottom, out);
        }
    }
}

/// The right edge of the line boxes inside `c`, the block whose lines hold its runs.
fn line_right(c: &LayoutBox, outer: f32) -> f32 {
    if c.is_block_level() {
        let content = c.dimensions.content;
        content.x() + content.width()
    } else {
        outer
    }
}

/// Takes the run at `x` on the line off, with the inline boxes that held nothing else on
/// it: they now start after the clamp point, so their absolutely positioned boxes are
/// hidden with them (CSS Overflow 4 §5.2).
fn drop_run(b: &mut LayoutBox, top: f32, bottom: f32, x: f32) -> bool {
    let n = b.text_runs.len();
    b.text_runs.retain(|r| r.text.trim().is_empty() || !on_line(r.rect.y(), r.rect.height(), top, bottom) || (r.rect.x() - x).abs() >= 0.01);
    if b.text_runs.len() != n {
        return true;
    }
    for i in 0..b.children.len() {
        let c = &mut b.children[i];
        if c.is_out_of_flow() || is_monolithic(c) || !drop_run(c, top, bottom, x) {
            continue;
        }
        let mut left = Vec::new();
        line_run_xs(c, top, bottom, &mut left);
        if !c.is_block_level() && left.is_empty() {
            b.children.remove(i);
        }
        return true;
    }
    false
}

fn rewrite_run(b: &mut LayoutBox, top: f32, bottom: f32, target_x: f32, right_edge: f32, cut_inside: bool, ell: &Ellipsis) -> Rewrite {
    for r in &mut b.text_runs {
        if !r.text.trim().is_empty()
            && on_line(r.rect.y(), r.rect.height(), top, bottom)
            && (r.rect.x() - target_x).abs() < 0.01
        {
            let budget = (right_edge - r.rect.x()).max(8.0) - ell.width;
            let width = |t: &str| measure_styled(&r.font, t, r.font_size, r.letter_spacing, false);
            let fits = |t: &str| width(t) <= budget;
            let whole = r.text.trim_end();
            let kept = if fits(whole) {
                whole.to_string()
            } else if let Some(t) = last_words(&r.text, &fits).filter(|_| ell.wraps) {
                // The ellipsis takes the room of the words after it, which wrap away
                // (CSS Overflow 4 §5.2: the line is laid out again with it in place).
                t.to_string()
            } else if cut_inside {
                longest_prefix(whole, &fits).to_string()
            } else {
                return Rewrite::NoRoom;
            };
            let w = width(&kept);
            // In the run's own style the ellipsis is shaped with the run, as one piece of
            // text; in another style it is a run of its own.
            if ell.matches(r) {
                r.text = format!("{kept}\u{2026}");
                r.rect.size.width = width(&r.text);
                return Rewrite::Done(None);
            }
            r.text = kept;
            r.rect.size.width = w;
            return Rewrite::Done(Some(TextRun {
                text: "\u{2026}".to_string(),
                rect: Rect::new(r.rect.x() + w, r.rect.y(), ell.width, r.rect.height()),
                font_size: ell.font_size,
                font: ell.font.clone(),
                letter_spacing: ell.letter_spacing,
            }));
        }
    }
    for c in &mut b.children {
        if c.is_out_of_flow() || is_monolithic(c) {
            continue;
        }
        let right = line_right(c, right_edge);
        // A nested block's lines end in that block's ellipsis.
        let own = c.line_ellipsis.take();
        let inner = own.as_deref().filter(|_| c.is_block_level()).unwrap_or(ell);
        let done = rewrite_run(c, top, bottom, target_x, right, cut_inside, inner);
        c.line_ellipsis = own;
        match done {
            Rewrite::NotFound => {}
            // The ellipsis run belongs to the block whose line it ends, so it is drawn
            // in that block's colour.
            Rewrite::Done(Some(run)) if c.is_block_level() => {
                c.text_runs.push(run);
                return Rewrite::Done(None);
            }
            done => return done,
        }
    }
    Rewrite::NotFound
}

/// The longest run of whole words of `text` that `fits`; `None` when not even the first
/// word does.
fn last_words<'a>(text: &'a str, fits: &dyn Fn(&str) -> bool) -> Option<&'a str> {
    let text = text.trim_end();
    let lead = text.len() - text.trim_start().len();
    // Word ends: each whitespace that follows a non-space, past any leading whitespace.
    let ends: Vec<usize> = text
        .char_indices()
        .skip_while(|(i, _)| *i < lead)
        .filter(|(i, c)| c.is_whitespace() && *i > lead && !text[..*i].ends_with(char::is_whitespace))
        .map(|(i, _)| i)
        .collect();
    ends.iter().rev().map(|&e| &text[..e]).find(|t| fits(t))
}

/// The longest prefix of `text`, cut between characters, that `fits` (possibly empty).
fn longest_prefix<'a>(text: &'a str, fits: &dyn Fn(&str) -> bool) -> &'a str {
    let bounds: Vec<usize> = text.char_indices().map(|(i, _)| i).skip(1).chain(std::iter::once(text.len())).collect();
    let (mut lo, mut hi) = (0usize, bounds.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&text[..bounds[mid - 1]]) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 { "" } else { &text[..bounds[lo - 1]] }
}

#[cfg(test)]
mod tests {
    use super::{last_words, longest_prefix};

    #[test]
    fn ellipsis_follows_the_last_whole_word_that_fits() {
        let fits = |t: &str| t.chars().count() <= 14;
        assert_eq!(last_words("into the room uncharacteristically", &fits), Some("into the room"));
        assert_eq!(last_words("  a b", &|t: &str| t.chars().count() <= 3), Some("  a"));
        assert_eq!(last_words("uncharacteristically", &fits), None);
    }

    #[test]
    fn a_word_too_long_for_the_line_is_cut_between_characters() {
        assert_eq!(longest_prefix("abcdef", &|t: &str| t.len() <= 4), "abcd");
        assert_eq!(longest_prefix("abc", &|t: &str| t.len() <= 9), "abc");
        assert_eq!(longest_prefix("éé", &|t: &str| t.is_empty()), "");
    }
}
