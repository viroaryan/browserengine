//! W3C CSS Multi-Column Layout Module Level 1 (`#![forbid(unsafe_code)]`).
//!
//! Implements §3.4 column-count / column-width resolution, balanced height search
//! (`column-fill: balance | auto`), `column-span: all` spanners, `break-inside: avoid`
//! fragmentation, and `column-rule` vertical divider geometry.
#![forbid(unsafe_code)]

/// `column-fill` mode (CSS Multi-column §7.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnFill {
    #[default]
    Balance,
    Auto,
}

/// Configuration for a multi-column container.
#[derive(Debug, Clone)]
pub struct MultiColStyle {
    /// `column-count` (`None` = `auto`).
    pub column_count: Option<u32>,
    /// `column-width` in px (`None` = `auto`).
    pub column_width: Option<f32>,
    /// `column-gap` in px (default `16.0` = `1em` per spec).
    pub column_gap: f32,
    /// Optional explicit container height (`None` = auto height).
    pub explicit_height: Option<f32>,
    pub column_fill: ColumnFill,
    /// `column-rule-width` in px (`0.0` = no rule painted).
    pub column_rule_width: f32,
}

impl Default for MultiColStyle {
    fn default() -> Self {
        Self {
            column_count: None,
            column_width: None,
            column_gap: 16.0,
            explicit_height: None,
            column_fill: ColumnFill::Balance,
            column_rule_width: 0.0,
        }
    }
}

/// One flow child to be fragmented across columns.
#[derive(Debug, Clone)]
pub struct MultiColItem {
    pub id: usize,
    pub height: f32,
    pub margin_top: f32,
    pub margin_bottom: f32,
    /// `column-span: all` — breaks out across all columns, balancing preceding content.
    pub span_all: bool,
    /// `break-inside: avoid` — keep this item atomic in a single column when possible.
    pub break_inside_avoid: bool,
}

/// Placed position & size of an item inside the multi-column container.
#[derive(Debug, Clone, PartialEq)]
pub struct MultiColPlacement {
    pub id: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Column index (`None` for `column-span: all` items).
    pub column: Option<usize>,
}

/// Vertical divider line between adjacent occupied columns (`column-rule`).
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRuleGeom {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub width: f32,
}

/// Output of multi-column layout.
#[derive(Debug, Clone)]
pub struct MultiColLayoutResult {
    pub used_column_count: u32,
    pub used_column_width: f32,
    pub total_height: f32,
    pub placements: Vec<MultiColPlacement>,
    pub rules: Vec<ColumnRuleGeom>,
}

/// Exact W3C CSS Multi-Column §3.4 pseudo-algorithm resolving `(N, W)` from available width.
pub fn resolve_column_geometry(available_width: f32, style: &MultiColStyle) -> (u32, f32) {
    let avail = available_width.max(0.0);
    let gap = style.column_gap.max(0.0);
    let cw = style.column_width.filter(|&w| w > 0.0);
    let cc = style.column_count.filter(|&c| c > 0);

    match (cw, cc) {
        (None, None) => (1, avail),
        (None, Some(c)) => {
            let n = c;
            let w = ((avail - (n - 1) as f32 * gap) / n as f32).max(0.0);
            (n, w)
        }
        (Some(col_w), None) => {
            let n = (((avail + gap) / (col_w + gap)).floor() as i32).max(1) as u32;
            let w = ((avail - (n - 1) as f32 * gap) / n as f32).max(0.0);
            (n, w)
        }
        (Some(col_w), Some(c)) => {
            let fit = (((avail + gap) / (col_w + gap)).floor() as i32).max(1) as u32;
            let n = c.min(fit).max(1);
            let w = ((avail - (n - 1) as f32 * gap) / n as f32).max(0.0);
            (n, w)
        }
    }
}

/// Lays out `items` into multi-column segments separated by `column-span: all` spanners.
pub fn layout_multicol(
    available_width: f32,
    style: &MultiColStyle,
    items: &[MultiColItem],
) -> MultiColLayoutResult {
    let (n, col_w) = resolve_column_geometry(available_width, style);
    let gap = style.column_gap.max(0.0);
    let mut placements = Vec::with_capacity(items.len());
    let mut rules = Vec::new();
    let mut cursor_y = 0.0f32;

    // Partition items into runs separated by `column-span: all` spanners.
    let mut i = 0;
    while i < items.len() {
        if items[i].span_all {
            let it = &items[i];
            cursor_y += it.margin_top;
            placements.push(MultiColPlacement {
                id: it.id,
                x: 0.0,
                y: cursor_y,
                width: available_width,
                height: it.height,
                column: None,
            });
            cursor_y += it.height + it.margin_bottom;
            i += 1;
            continue;
        }

        let start = i;
        while i < items.len() && !items[i].span_all {
            i += 1;
        }
        let run = &items[start..i];
        let seg_h = layout_column_run(
            run,
            n as usize,
            col_w,
            gap,
            cursor_y,
            style,
            &mut placements,
            &mut rules,
        );
        cursor_y += seg_h;
    }

    let total_height = style.explicit_height.unwrap_or(cursor_y).max(cursor_y);
    MultiColLayoutResult {
        used_column_count: n,
        used_column_width: col_w,
        total_height,
        placements,
        rules,
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_column_run(
    run: &[MultiColItem],
    col_count: usize,
    col_w: f32,
    gap: f32,
    base_y: f32,
    style: &MultiColStyle,
    placements: &mut Vec<MultiColPlacement>,
    rules: &mut Vec<ColumnRuleGeom>,
) -> f32 {
    if run.is_empty() {
        return 0.0;
    }
    let total_run_h: f32 = run.iter().map(|it| it.margin_top + it.height + it.margin_bottom).sum();
    let max_item_h: f32 = run
        .iter()
        .map(|it| it.margin_top + it.height + it.margin_bottom)
        .fold(0.0, f32::max);

    // Choose target column height: either explicit height (when `auto` fill) or binary-search balanced height!
    let target_col_h = match (style.explicit_height, style.column_fill) {
        (Some(eh), ColumnFill::Auto) => eh.max(max_item_h),
        _ => find_balanced_height(run, col_count, max_item_h, total_run_h),
    };

    let mut col = 0usize;
    let mut y_in_col = 0.0f32;
    let mut max_used_col = 0usize;
    let mut tallest_col = 0.0f32;

    for it in run {
        let item_box_h = it.margin_top + it.height + it.margin_bottom;
        let would_overflow = y_in_col > 0.0 && (y_in_col + item_box_h) > target_col_h + 0.01;
        if would_overflow && (col + 1 < col_count || style.explicit_height.is_some()) {
            tallest_col = tallest_col.max(y_in_col);
            col += 1;
            y_in_col = 0.0;
        }
        let x = col as f32 * (col_w + gap);
        let y = base_y + y_in_col + it.margin_top;
        placements.push(MultiColPlacement {
            id: it.id,
            x,
            y,
            width: col_w,
            height: it.height,
            column: Some(col),
        });
        y_in_col += item_box_h;
        max_used_col = max_used_col.max(col);
        tallest_col = tallest_col.max(y_in_col);
    }

    if style.column_rule_width > 0.0 && max_used_col > 0 {
        for c in 0..max_used_col {
            let rx = (c + 1) as f32 * col_w + c as f32 * gap + (gap - style.column_rule_width) * 0.5;
            rules.push(ColumnRuleGeom {
                x: rx,
                y: base_y,
                height: tallest_col,
                width: style.column_rule_width,
            });
        }
    }
    tallest_col
}

fn find_balanced_height(run: &[MultiColItem], col_count: usize, min_h: f32, max_h: f32) -> f32 {
    if col_count <= 1 || run.len() <= 1 {
        return max_h;
    }
    let mut lo = (max_h / col_count as f32).max(min_h);
    let mut hi = max_h;
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if fits_in_columns(run, col_count, mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

fn fits_in_columns(run: &[MultiColItem], col_count: usize, cap_h: f32) -> bool {
    let mut cols_used = 1usize;
    let mut cur_h = 0.0f32;
    for it in run {
        let h = it.margin_top + it.height + it.margin_bottom;
        if cur_h > 0.0 && cur_h + h > cap_h + 0.01 {
            cols_used += 1;
            if cols_used > col_count {
                return false;
            }
            cur_h = h;
        } else {
            cur_h += h;
        }
    }
    true
}
