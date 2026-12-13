//! W3C CSS Grid Layout Module Level 2 — Subgrid (`grid-template-columns: subgrid` /
//! `grid-template-rows: subgrid`).
//!
//! Inherits parent track sizing, gutters, and named grid lines across the subgrid's spanned
//! area, applies subgrid margin/border/padding edge contributions (MBE) to outer tracks,
//! and propagates nested item intrinsic sizes back into parent tracks.
#![forbid(unsafe_code)]

use std::collections::HashMap;

/// A resolved parent grid track (column or row) with its position, size, and line names.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedTrack {
    pub position: f32,
    pub size: f32,
    pub start_line_names: Vec<String>,
    pub end_line_names: Vec<String>,
}

/// Parent grid track slice handed down to a subgrid along one axis.
#[derive(Debug, Clone)]
pub struct ParentTrackSlice {
    pub tracks: Vec<ResolvedTrack>,
    pub gap: f32,
    /// Optional subgrid-local gap override (`gap` property on subgrid itself).
    pub subgrid_gap_override: Option<f32>,
    /// Subgrid container start/end edge insets (`margin + border + padding`).
    pub start_edge_inset: f32,
    pub end_edge_inset: f32,
    /// Additional line names declared on the subgrid (`subgrid [a] [b]`).
    pub extra_line_names: Vec<Vec<String>>,
}

/// Resolved subgrid axis track geometry and merged named-line lookup table.
#[derive(Debug, Clone)]
pub struct SubgridAxis {
    /// Local track `(offset_from_subgrid_content_box, size)` pairs.
    pub tracks: Vec<(f32, f32)>,
    pub gap: f32,
    /// Merged line names (1-based CSS line numbers -> names, and name -> 1-based line numbers).
    pub line_names: HashMap<String, Vec<usize>>,
}

impl SubgridAxis {
    /// Resolves a subgrid axis from the parent's spanned track slice per CSS Grid Level 2 §2.3–2.5.
    pub fn from_parent_slice(slice: &ParentTrackSlice) -> Self {
        let count = slice.tracks.len();
        let effective_gap = slice.subgrid_gap_override.unwrap_or(slice.gap);
        let gap_delta = (effective_gap - slice.gap) * 0.5;
        let base_origin = slice.tracks.first().map(|t| t.position).unwrap_or(0.0);

        let mut tracks = Vec::with_capacity(count);
        for (i, pt) in slice.tracks.iter().enumerate() {
            let mut pos = pt.position - base_origin;
            let mut size = pt.size;
            // First track shrinks by subgrid's start margin+border+padding (CSS Grid L2 §2.5).
            if i == 0 {
                pos += slice.start_edge_inset;
                size = (size - slice.start_edge_inset).max(0.0);
            } else {
                pos += gap_delta;
                size = (size - gap_delta).max(0.0);
            }
            // Last track shrinks by subgrid's end margin+border+padding.
            if i + 1 == count {
                size = (size - slice.end_edge_inset).max(0.0);
            } else {
                size = (size - gap_delta).max(0.0);
            }
            tracks.push((pos, size));
        }

        // Merge parent line names with subgrid's own `[line-name]` list (1-based line indices).
        let mut line_names: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, pt) in slice.tracks.iter().enumerate() {
            let start_line = i + 1;
            let end_line = i + 2;
            for name in &pt.start_line_names {
                push_unique(&mut line_names, name, start_line);
            }
            for name in &pt.end_line_names {
                push_unique(&mut line_names, name, end_line);
            }
        }
        for (i, extra) in slice.extra_line_names.iter().enumerate() {
            let line_idx = i + 1;
            if line_idx <= count + 1 {
                for name in extra {
                    push_unique(&mut line_names, name, line_idx);
                }
            }
        }

        Self { tracks, gap: effective_gap, line_names }
    }

    /// Resolves a CSS 1-based line number (or negative from end, or named line) to a 0-based track boundary.
    pub fn resolve_line(&self, line: GridLineSpec) -> usize {
        let max_line = self.tracks.len();
        match line {
            GridLineSpec::Number(n) => {
                if n > 0 {
                    ((n - 1) as usize).min(max_line)
                } else if n < 0 {
                    (max_line as i32 + 1 + n).clamp(0, max_line as i32) as usize
                } else {
                    0
                }
            }
            GridLineSpec::Named(name, occurrence) => {
                if let Some(lines) = self.line_names.get(&name)
                    && let Some(&l) = lines.get(occurrence.saturating_sub(1))
                {
                    return (l - 1).min(max_line);
                }
                0
            }
        }
    }

    /// Computes `(offset, span_size)` for a subgrid item spanning `[start_track .. end_track)`.
    pub fn span_rect(&self, start_track: usize, end_track: usize) -> (f32, f32) {
        if self.tracks.is_empty() {
            return (0.0, 0.0);
        }
        let s = start_track.min(self.tracks.len() - 1);
        let e = end_track.clamp(s + 1, self.tracks.len());
        let start_pos = self.tracks[s].0;
        let last = self.tracks[e - 1];
        let end_pos = last.0 + last.1;
        (start_pos, (end_pos - start_pos).max(0.0))
    }
}

/// Line specifier for subgrid placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GridLineSpec {
    Number(i32),
    Named(String, usize),
}

/// Intrinsic size contribution of a subgrid item back to its parent grid tracks (CSS Grid L2 §2.6).
#[derive(Debug, Clone)]
pub struct SubgridItemContribution {
    pub col_start: usize,
    pub col_end: usize,
    pub row_start: usize,
    pub row_end: usize,
    pub min_width: f32,
    pub min_height: f32,
}

/// Propagates subgrid item minimum widths/heights (plus subgrid edge MBE insets) into parent track minimums.
#[allow(clippy::too_many_arguments)]
pub fn propagate_subgrid_contributions(
    parent_col_mins: &mut [f32],
    parent_row_mins: &mut [f32],
    subgrid_col_offset: usize,
    subgrid_row_offset: usize,
    col_mbe: (f32, f32),
    row_mbe: (f32, f32),
    subgrid_col_span: usize,
    subgrid_row_span: usize,
    items: &[SubgridItemContribution],
) {
    for it in items {
        let mut need_w = it.min_width;
        if it.col_start == 0 {
            need_w += col_mbe.0;
        }
        if it.col_end >= subgrid_col_span {
            need_w += col_mbe.1;
        }
        let c0 = subgrid_col_offset + it.col_start;
        let c1 = (subgrid_col_offset + it.col_end).min(parent_col_mins.len());
        if c1 > c0 {
            let cur_sum: f32 = parent_col_mins[c0..c1].iter().sum();
            if need_w > cur_sum {
                let extra = (need_w - cur_sum) / (c1 - c0) as f32;
                for t in &mut parent_col_mins[c0..c1] {
                    *t += extra;
                }
            }
        }

        let mut need_h = it.min_height;
        if it.row_start == 0 {
            need_h += row_mbe.0;
        }
        if it.row_end >= subgrid_row_span {
            need_h += row_mbe.1;
        }
        let r0 = subgrid_row_offset + it.row_start;
        let r1 = (subgrid_row_offset + it.row_end).min(parent_row_mins.len());
        if r1 > r0 {
            let cur_sum: f32 = parent_row_mins[r0..r1].iter().sum();
            if need_h > cur_sum {
                let extra = (need_h - cur_sum) / (r1 - r0) as f32;
                for t in &mut parent_row_mins[r0..r1] {
                    *t += extra;
                }
            }
        }
    }
}

fn push_unique(map: &mut HashMap<String, Vec<usize>>, key: &str, val: usize) {
    let entry = map.entry(key.to_string()).or_default();
    if !entry.contains(&val) {
        entry.push(val);
        entry.sort_unstable();
    }
}
