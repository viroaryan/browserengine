//! Where each character of a Text node was laid out, for scripts: `Range.getClientRects()`
//! (CSSOM View §6.2), the per-line boxes of `Element.getClientRects()` for inline
//! elements (§6.1), and `document.caretPositionFromPoint()` (§5.1).
//!
//! Layout keeps the text it painted as [`TextRun`]s, one per line piece, holding the text
//! *after* white-space collapsing and `text-transform`. To map a DOM offset to an x
//! position, each run character is aligned back to the DOM character it came from:
//! collapsed white space maps to the first character of its DOM sequence, the rest of the
//! sequence has no box, and a case-changed letter still matches its source letter.
//! Positions inside a run come from measuring the run's prefix with the run's own face,
//! size and letter spacing, so they agree with what was painted.

use std::collections::HashMap;

use nirvana_core::geometry::Rect;
use nirvana_dom::{BoundaryPoint, DomTree, NodeId, NodeType};

use crate::box_type::{LayoutBox, TextRun};

/// A painted run with the DOM character offset of each of its character boundaries.
#[derive(Debug, Clone)]
pub struct MappedRun<'a> {
    /// The run as laid out.
    pub run: &'a TextRun,
    /// `offsets[k]` is the DOM character offset where run character `k` starts;
    /// `offsets[len]` is the offset just past the last one.
    pub offsets: Vec<usize>,
}

impl MappedRun<'_> {
    /// Number of characters in the run.
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// True for a run with no characters.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The x position (page coordinates) of the boundary before run character `k`.
    pub fn boundary_x(&self, k: usize) -> f32 {
        let run = self.run;
        let k = k.min(self.len());
        if k == 0 {
            return run.rect.x();
        }
        if k == self.len() {
            return run.rect.x() + run.rect.width();
        }
        let end = run.text.char_indices().nth(k).map_or(run.text.len(), |(i, _)| i);
        let w = nirvana_font::measure_run(&run.font, &run.text[..end], run.font_size, run.letter_spacing);
        // Letter spacing follows every glyph, the last of the prefix included.
        (run.rect.x() + w + run.letter_spacing).min(run.rect.x() + run.rect.width())
    }

    /// The first run character starting at or after DOM offset `dom`.
    fn index_at(&self, dom: usize) -> usize {
        self.offsets.iter().position(|&o| o >= dom).unwrap_or(self.len())
    }
}

/// The text runs of a laid-out page, by Text node.
#[derive(Debug, Clone, Default)]
pub struct TextGeometry {
    runs: HashMap<NodeId, Vec<TextRun>>,
}

impl TextGeometry {
    /// Collects the text runs of every Text node box under `root`.
    pub fn collect(root: &LayoutBox, dom: &DomTree) -> Self {
        let mut runs: HashMap<NodeId, Vec<TextRun>> = HashMap::new();
        let mut stack = vec![root];
        while let Some(b) = stack.pop() {
            if !b.text_runs.is_empty()
                && let crate::box_type::BoxType::InlineNode(id) | crate::box_type::BoxType::BlockNode(id) = b.box_type
                && dom.node_type(id) == Some(NodeType::Text)
            {
                runs.entry(id).or_default().extend(b.text_runs.iter().cloned());
            }
            stack.extend(b.children.iter());
        }
        Self { runs }
    }

    /// True when no text was laid out.
    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// Number of Text nodes with painted text.
    pub fn text_node_count(&self) -> usize {
        self.runs.len()
    }

    /// The runs of `text`, each aligned to its DOM characters.
    pub fn mapped_runs(&self, dom: &DomTree, text: NodeId) -> Vec<MappedRun<'_>> {
        let Some(runs) = self.runs.get(&text) else { return Vec::new() };
        let source = dom.character_data(text).unwrap_or("");
        let pieces: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        align_runs(source, &pieces)
            .into_iter()
            .zip(runs)
            .map(|(offsets, run)| MappedRun { run, offsets })
            .collect()
    }

    /// One box per line piece for DOM characters `[from, to)` of `text` (character
    /// offsets). A collapsed range gives one zero-width box at its caret position.
    pub fn text_rects(&self, dom: &DomTree, text: NodeId, from: usize, to: usize) -> Vec<Rect> {
        let mapped = self.mapped_runs(dom, text);
        if from >= to {
            return self.caret_rect(&mapped, from).into_iter().collect();
        }
        let mut out = Vec::new();
        for m in &mapped {
            let (k0, k1) = (m.index_at(from), m.index_at(to));
            if k0 >= k1 {
                continue;
            }
            let (x0, x1) = (m.boundary_x(k0), m.boundary_x(k1));
            let r = m.run.rect;
            out.push(Rect::new(x0, r.y(), (x1 - x0).max(0.0), r.height()));
        }
        out
    }

    /// The boxes of all text inside `range` (the selection highlight): every painted
    /// piece of every Text node the range covers, cut at its boundary points.
    pub fn range_rects(&self, dom: &DomTree, range: &nirvana_dom::Range) -> Vec<Rect> {
        use nirvana_dom::range_selection::compare_boundary_points_raw as cmp;
        use std::cmp::Ordering::{Greater, Less};
        let start = BoundaryPoint::new(range.start_container(), range.start_offset());
        let end = BoundaryPoint::new(range.end_container(), range.end_offset());
        if start == end {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &text in self.runs.keys() {
            let len = dom.character_data(text).map_or(0, |d| d.chars().count());
            let before_end = cmp(dom, BoundaryPoint::new(text, 0), end).is_ok_and(|o| o == Less);
            let after_start = cmp(dom, BoundaryPoint::new(text, len), start).is_ok_and(|o| o == Greater);
            if !before_end || !after_start {
                continue;
            }
            let from = if text == start.container { start.offset } else { 0 };
            let to = if text == end.container { end.offset } else { len };
            if from < to {
                out.extend(self.text_rects(dom, text, from, to));
            }
        }
        out
    }

    /// The text inside `range` as a reader sees it, for Copy: only painted text (no
    /// script or style text), in reading order, white space collapsed as shown, a line
    /// break between pieces on different lines.
    pub fn range_text(&self, dom: &DomTree, range: &nirvana_dom::Range) -> String {
        use nirvana_dom::range_selection::compare_boundary_points_raw as cmp;
        use std::cmp::Ordering::{Greater, Less};
        let start = BoundaryPoint::new(range.start_container(), range.start_offset());
        let end = BoundaryPoint::new(range.end_container(), range.end_offset());
        let mut pieces: Vec<(Rect, Rect, String)> = Vec::new();
        for &text in self.runs.keys() {
            let data = dom.character_data(text).unwrap_or("");
            let len = data.chars().count();
            let before_end = cmp(dom, BoundaryPoint::new(text, 0), end).is_ok_and(|o| o == Less);
            let after_start = cmp(dom, BoundaryPoint::new(text, len), start).is_ok_and(|o| o == Greater);
            if !before_end || !after_start {
                continue;
            }
            let from = if text == start.container { start.offset } else { 0 };
            let to = if text == end.container { end.offset } else { len };
            if from >= to {
                continue;
            }
            let rects = self.text_rects(dom, text, from, to);
            let (Some(first), Some(last)) = (rects.first().copied(), rects.last().copied()) else { continue };
            let mut piece = String::new();
            let mut space = false;
            for c in data.chars().skip(from).take(to - from) {
                if c.is_whitespace() && c != '\u{a0}' {
                    space = true;
                } else {
                    if space {
                        piece.push(' ');
                    }
                    space = false;
                    piece.push(c);
                }
            }
            if space {
                piece.push(' ');
            }
            pieces.push((first, last, piece));
        }
        pieces.sort_by(|a, b| a.0.y().total_cmp(&b.0.y()).then(a.0.x().total_cmp(&b.0.x())));
        let mut out = String::new();
        let mut prev_last: Option<Rect> = None;
        for (first, last, piece) in pieces {
            if let Some(p) = prev_last
                && first.y() >= p.y() + p.height() - 1.0
            {
                let trimmed = out.trim_end().len();
                out.truncate(trimmed);
                out.push('\n');
                out.push_str(piece.trim_start());
            } else if out.ends_with(' ') && piece.starts_with(' ') {
                out.push_str(&piece[1..]);
            } else {
                out.push_str(&piece);
            }
            prev_last = Some(last);
        }
        out.trim().to_string()
    }

    /// Find in page: every occurrence of `query` in the page's painted text, ignoring case
    /// (see [`find_fold`]), in document order. Text runs together across inline elements
    /// (`en<b>gine</b>`) and line wraps, with white space collapsed as shown; it does not
    /// run across blocks. Each match is its pieces' boxes, in page px.
    pub fn find(&self, dom: &DomTree, query: &str) -> Vec<Vec<Rect>> {
        let q: Vec<char> = query.trim().chars().map(find_fold).collect();
        if q.is_empty() {
            return Vec::new();
        }
        // The page's text as one string per block, with each character's DOM position.
        let mut flat: Vec<char> = Vec::new();
        let mut at: Vec<Option<(NodeId, usize)>> = Vec::new();
        let mut last_block: Option<NodeId> = None;
        for text in text_descendants(dom, dom.root_id()) {
            if !self.runs.contains_key(&text) {
                // White space between two inline elements (`<b>a</b> <a>b</a>`) paints no
                // run of its own but still separates their words.
                let blank = dom.character_data(text).is_some_and(|d| !d.is_empty() && d.chars().all(char::is_whitespace));
                if blank && last_block == Some(block_of(dom, text)) && flat.last().is_some_and(|&p| p != ' ' && p != '\n') {
                    flat.push(' ');
                    at.push(None);
                }
                continue;
            }
            let block = block_of(dom, text);
            if last_block.is_some() && last_block != Some(block) {
                flat.push('\n');
                at.push(None);
            }
            last_block = Some(block);
            for (i, c) in dom.character_data(text).unwrap_or("").chars().enumerate() {
                let folded = if c.is_whitespace() && c != '\u{a0}' { ' ' } else { find_fold(c) };
                if folded == ' ' && flat.last().is_some_and(|&p| p == ' ' || p == '\n') {
                    continue;
                }
                flat.push(folded);
                at.push(Some((text, i)));
            }
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i + q.len() <= flat.len() {
            if flat[i..i + q.len()] != *q {
                i += 1;
                continue;
            }
            // The match's pieces: runs of characters in one Text node.
            let mut rects = Vec::new();
            let mut piece: Option<(NodeId, usize, usize)> = None;
            for pos in at[i..i + q.len()].iter().flatten() {
                match piece {
                    Some((node, from, _)) if node == pos.0 => piece = Some((node, from, pos.1 + 1)),
                    _ => {
                        if let Some((node, from, to)) = piece {
                            rects.extend(self.text_rects(dom, node, from, to));
                        }
                        piece = Some((pos.0, pos.1, pos.1 + 1));
                    }
                }
            }
            if let Some((node, from, to)) = piece {
                rects.extend(self.text_rects(dom, node, from, to));
            }
            if !rects.is_empty() {
                out.push(rects);
            }
            i += q.len();
        }
        out
    }

    fn caret_rect(&self, mapped: &[MappedRun<'_>], at: usize) -> Option<Rect> {
        let m = mapped.iter().find(|m| m.offsets.last().is_some_and(|&end| at <= end)).or(mapped.last())?;
        let x = m.boundary_x(m.index_at(at));
        Some(Rect::new(x, m.run.rect.y(), 0.0, m.run.rect.height()))
    }

    /// The line boxes of the text inside `element`: the union of its descendant text on
    /// each line, in line order. Empty when no text under it was painted.
    pub fn line_rects(&self, dom: &DomTree, element: NodeId) -> Vec<Rect> {
        let mut lines: Vec<Rect> = Vec::new();
        for text in text_descendants(dom, element) {
            let Some(runs) = self.runs.get(&text) else { continue };
            for run in runs {
                let r = run.rect;
                match lines.iter_mut().find(|l| same_line(l, &r)) {
                    Some(l) => *l = union(l, &r),
                    None => lines.push(r),
                }
            }
        }
        lines.sort_by(|a, b| a.y().total_cmp(&b.y()).then(a.x().total_cmp(&b.x())));
        lines
    }

    /// The caret position closest to page point `(x, y)` among the text inside `scope`
    /// (the whole page with `None`): the nearest line, then the nearest character
    /// boundary on it. Returns the Text node and a DOM character offset.
    pub fn caret_at(&self, dom: &DomTree, scope: Option<NodeId>, x: f32, y: f32) -> Option<(NodeId, usize)> {
        let candidates: Vec<NodeId> = match scope {
            Some(s) if dom.node_type(s) == Some(NodeType::Text) => vec![s],
            Some(s) => text_descendants(dom, s),
            None => self.runs.keys().copied().collect(),
        };
        let mut best: Option<((f32, f32), NodeId, usize)> = None;
        for text in candidates {
            let Some(runs) = self.runs.get(&text) else { continue };
            for (i, run) in runs.iter().enumerate() {
                let r = run.rect;
                let dy = axis_distance(y, r.y(), r.y() + r.height());
                let dx = axis_distance(x, r.x(), r.x() + r.width());
                let key = (dy, dx);
                if best.as_ref().is_none_or(|(k, _, _)| key < *k) {
                    best = Some((key, text, i));
                }
            }
        }
        let (_, text, i) = best?;
        let mapped = self.mapped_runs(dom, text);
        let m = mapped.get(i)?;
        // The boundary whose x is nearest: past a character's midpoint, the caret goes
        // after it.
        let mut k = 0;
        let mut prev = m.boundary_x(0);
        for j in 1..=m.len() {
            let next = m.boundary_x(j);
            if x < (prev + next) / 2.0 {
                break;
            }
            k = j;
            prev = next;
        }
        Some((text, m.offsets[k]))
    }
}

/// One character as Find in page compares it: lower case (the first character of the
/// lower-case form, so positions stay one to one), no-break space as a space.
pub fn find_fold(c: char) -> char {
    if c == '\u{a0}' {
        return ' ';
    }
    c.to_lowercase().next().unwrap_or(c)
}

/// The nearest ancestor of `node` that is not an inline element: text under one block
/// reads as one string.
fn block_of(dom: &DomTree, node: NodeId) -> NodeId {
    const INLINE: &[&str] = &[
        "a", "abbr", "b", "bdi", "bdo", "cite", "code", "data", "dfn", "em", "font", "i", "kbd", "label", "mark", "q",
        "s", "samp", "small", "span", "strong", "sub", "sup", "time", "u", "var", "del", "ins",
    ];
    let mut cur = dom.parent(node);
    while let Some(p) = cur {
        let inline = dom.tag_name(p).is_some_and(|t| INLINE.iter().any(|i| t.eq_ignore_ascii_case(i)));
        if !inline {
            return p;
        }
        cur = dom.parent(p);
    }
    node
}

/// How far `v` lies outside `[lo, hi]` (0 inside).
fn axis_distance(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo - v
    } else if v > hi {
        v - hi
    } else {
        0.0
    }
}

fn same_line(a: &Rect, b: &Rect) -> bool {
    let overlap = (a.y() + a.height()).min(b.y() + b.height()) - a.y().max(b.y());
    overlap > 0.5 * a.height().min(b.height()).max(1.0) || (a.y() - b.y()).abs() < 0.5
}

fn union(a: &Rect, b: &Rect) -> Rect {
    let x0 = a.x().min(b.x());
    let y0 = a.y().min(b.y());
    let x1 = (a.x() + a.width()).max(b.x() + b.width());
    let y1 = (a.y() + a.height()).max(b.y() + b.height());
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// The Text nodes under `root`, in tree order.
fn text_descendants(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if dom.node_type(n) == Some(NodeType::Text) {
            out.push(n);
            continue;
        }
        let kids = dom.children(n);
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// Aligns painted run texts with the DOM text they came from. Returns, per run, the DOM
/// character offset of each run character boundary (see [`MappedRun::offsets`]).
pub fn align_runs(source: &str, runs: &[&str]) -> Vec<Vec<usize>> {
    let src: Vec<char> = source.chars().collect();
    let mut p = 0usize;
    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        let mut offsets = Vec::with_capacity(run.chars().count() + 1);
        for c in run.chars() {
            if c.is_whitespace() {
                // A collapsed space stands for the first character of its DOM sequence; a
                // space the DOM lacks (an inserted break) takes no DOM character.
                if p < src.len() && src[p].is_whitespace() {
                    offsets.push(p);
                    p += 1;
                } else {
                    offsets.push(p);
                }
                continue;
            }
            while p < src.len() && src[p].is_whitespace() {
                p += 1;
            }
            offsets.push(p.min(src.len()));
            if p < src.len() && (src[p] == c || same_letter(src[p], c)) {
                p += 1;
            } else if p < src.len() && c != '\u{2026}' && c != '\u{AD}' && c != '-' {
                // Something layout made up (a ligature or a replaced character): it still
                // stands for one source character.
                p += 1;
            }
        }
        // White space that collapsed away at a line end belongs to this run's end.
        let mut end = p;
        while end < src.len() && src[end].is_whitespace() && runs.len() > 1 {
            end += 1;
        }
        if out.len() + 1 == runs.len() {
            end = end.max(p);
            while end < src.len() && src[end].is_whitespace() {
                end += 1;
            }
        }
        offsets.push(end);
        p = end;
        out.push(offsets);
    }
    out
}

fn same_letter(a: char, b: char) -> bool {
    a.to_lowercase().eq(b.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_maps_one_to_one() {
        assert_eq!(align_runs("hello", &["hello"]), vec![vec![0, 1, 2, 3, 4, 5]]);
    }

    #[test]
    fn collapsed_white_space_maps_to_the_first_of_its_sequence() {
        // "a   b" lays out as "a b": the run space is DOM offset 1, offsets 2 and 3 have no box.
        assert_eq!(align_runs("a   b", &["a b"]), vec![vec![0, 1, 4, 5]]);
        // Leading white space collapses away before the first letter.
        assert_eq!(align_runs("  hi", &["hi"]), vec![vec![2, 3, 4]]);
    }

    #[test]
    fn wrapped_lines_continue_where_the_last_ended() {
        let got = align_runs("one two three", &["one", "two", "three"]);
        assert_eq!(got[0], vec![0, 1, 2, 4]);
        assert_eq!(got[1], vec![4, 5, 6, 8]);
        assert_eq!(got[2], vec![8, 9, 10, 11, 12, 13]);
    }

    #[test]
    fn text_transform_still_aligns() {
        assert_eq!(align_runs("Hi there", &["HI THERE"]), vec![vec![0, 1, 2, 3, 4, 5, 6, 7, 8]]);
    }

    #[test]
    fn an_ellipsis_takes_no_source_character() {
        let got = align_runs("abcdef", &["ab\u{2026}"]);
        assert_eq!(got[0][..3], [0, 1, 2]);
    }
}
