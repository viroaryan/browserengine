//! W3C CSS Property Metadata Table, Inheritance Propagation, and Generic CSS-Wide Keywords.
//!
//! Centralizes which properties inherit per CSS Cascading & Inheritance Level 4/5 and
//! handles `inherit`, `initial`, `unset`, and `revert` uniformly across all properties
//! instead of scattering one-off branches through `compute.rs`.

use crate::values::{
    AlignSelf, BackgroundRepeat, BackgroundSize, ClearMode, ComputedValues, ContentKind, Direction,
    Display, FloatMode, Length, MixBlendMode, ObjectFit, OverflowWrap, Position, TextAlign,
    TextOverflow, TextTransform, Transform2d, VerticalAlign, WhiteSpace, WordBreak,
};
use nirvana_core::color::Rgba;

/// One table for the properties whose computed value is plain fields: for each property,
/// the [`ComputedValues`] fields it owns. `initial`, `inherit`, `unset` and `revert`
/// copy exactly those fields from the initial or the parent style, so a property listed
/// here can never silently ignore a CSS-wide keyword again (22 did before this table).
macro_rules! css_wide_fields {
    ($( $name:literal $(| $alt:literal)* => [$($field:ident),+ $(,)?] ),+ $(,)?) => {
        /// Copies the fields of `prop` from `src`; `false` if `prop` isn't in the table.
        fn copy_listed_fields(prop: &str, computed: &mut ComputedValues, src: &ComputedValues) -> bool {
            match prop {
                $( $name $(| $alt)* => { $( computed.$field = src.$field.clone(); )+ true } )+
                _ => false,
            }
        }

        /// Every property name in the table (for tests and tooling).
        pub const CSS_WIDE_TABLE_PROPERTIES: &[&str] = &[$( $name $(, $alt)* ),+];
    };
}

css_wide_fields! {
    "align-content" => [align_content_center, align_content_end, align_content_start,
                        align_content_space_between, align_content_space_around],
    "align-items" | "-webkit-box-align" | "box-align" =>
        [align_center, align_end, align_start, align_items_baseline, align_items_safe],
    "justify-content" => [justify_center, justify_end, justify_space_between,
                          justify_space_around, justify_space_evenly, justify_content_safe],
    "-webkit-box-pack" | "box-pack" => [justify_center, justify_end, justify_space_between,
                                        justify_space_around, justify_space_evenly],
    "justify-items" => [justify_items_center, justify_items_end],
    "place-items" => [align_center, align_end, align_start, align_items_baseline,
                      justify_items_center, justify_items_end],
    "place-content" => [align_content_center, align_content_end, align_content_start,
                        align_content_space_between, align_content_space_around,
                        justify_center, justify_end, justify_space_between,
                        justify_space_around, justify_space_evenly],
    "flex-direction" => [flex_direction_column, flex_reverse],
    "-webkit-box-direction" | "box-direction" => [flex_reverse],
    "flex-wrap" => [flex_wrap, flex_wrap_balance, flex_wrap_reverse],
    "flex-flow" => [flex_direction_column, flex_reverse, flex_wrap, flex_wrap_balance, flex_wrap_reverse],
    "order" | "-webkit-box-ordinal-group" | "box-ordinal-group" => [flex_order],
    "-webkit-box-flex" | "box-flex" => [webkit_box_flex],
    "filter" | "-webkit-filter" => [filters, blur_radius],
    "backdrop-filter" | "-webkit-backdrop-filter" => [backdrop_filters, backdrop_blur_radius],
    "clip-path" | "-webkit-clip-path" => [clip_path, offscreen_hidden],
    "aspect-ratio" => [aspect_ratio],
    "grid-auto-flow" => [grid_auto_flow_column, grid_auto_flow_dense],
    "grid-area" => [grid_area],
    "grid-column-start" => [grid_col_start, grid_col_start_name],
    "grid-column-end" => [grid_col_end, grid_col_end_name, grid_col_span],
    "grid-row-start" => [grid_row_start, grid_row_start_name],
    "grid-row-end" => [grid_row_end, grid_row_end_name, grid_row_span],
    "isolation" => [isolation_isolate],
    "perspective" => [perspective],
    "writing-mode" => [vertical_writing_mode],
    "backface-visibility" | "-webkit-backface-visibility" => [backface_hidden],
    "container-type" => [container_type],
    "container-name" => [container_names],
    "container" => [container_type, container_names],
    "will-change" => [will_change_stacking, will_change_backdrop_root],
    "fill" => [svg_fill],
    "stroke" => [svg_stroke],
    "stop-color" => [svg_stop_color],
}

/// Returns `true` if `prop` is an inherited CSS property per W3C specs.
pub fn is_inherited_property(prop: &str) -> bool {
    // The CSSOM property database is the source of truth for standard longhands; the
    // list below adds aliases, shorthands and engine-internal names it doesn't hold.
    if let Some(lh) = nirvana_css::cssom::properties::longhand(prop) {
        return lh.inherited;
    }
    matches!(
        prop,
        "color"
            | "-webkit-text-fill-color"
            | "font"
            | "font-family"
            | "font-size"
            | "font-style"
            | "font-weight"
            | "font-variant"
            | "font-feature-settings"
            | "letter-spacing"
            | "word-spacing"
            | "line-height"
            | "white-space"
            | "text-align"
            | "text-indent"
            | "text-transform"
            | "text-shadow"
            | "direction"
            | "writing-mode"
            | "accent-color"
            | "overflow-wrap"
            | "word-wrap"
            | "word-break"
            | "hyphens"
            | "visibility"
            | "pointer-events"
            | "list-style"
            | "list-style-type"
            | "list-style-position"
            | "list-style-image"
            | "image-orientation"
            | "cursor"
            | "quotes"
            | "color-scheme"
            | "border-spacing"
            | "-nirvana-border-spacing-h"
            | "-nirvana-border-spacing-v"
            | "border-collapse"
    )
}

/// Copies all W3C-inherited properties from `parent` onto a freshly initialized `computed`.
pub fn inherit_from_parent(computed: &mut ComputedValues, parent: &ComputedValues) {
    computed.parent_perspective = parent.perspective;
    computed.color = parent.color;
    computed.text_fill_color = parent.text_fill_color;
    computed.color_scheme_dark = parent.color_scheme_dark;
    computed.font_size = parent.font_size;
    computed.keyword_font_size = parent.keyword_font_size;
    computed.font_weight = parent.font_weight;
    computed.font_style_italic = parent.font_style_italic;
    computed.font_family = parent.font_family.clone();
    computed.font = parent.font.clone();
    computed.letter_spacing = parent.letter_spacing;
    computed.border_spacing_h = parent.border_spacing_h;
    computed.border_spacing_v = parent.border_spacing_v;
    computed.border_collapse = parent.border_collapse;
    computed.word_spacing = parent.word_spacing;
    computed.line_height = parent.line_height;
    computed.line_height_factor = parent.line_height_factor;
    computed.white_space = parent.white_space;
    computed.text_transform = parent.text_transform;
    computed.text_decoration_underline = parent.text_decoration_underline;
    computed.text_align = parent.text_align;
    computed.text_indent = parent.text_indent;
    computed.text_shadow = parent.text_shadow;
    computed.direction = parent.direction;
    computed.vertical_writing_mode = parent.vertical_writing_mode;
    computed.accent_color = parent.accent_color;
    computed.caret_color = parent.caret_color;
    computed.overflow_wrap = parent.overflow_wrap;
    computed.word_break = parent.word_break;
    computed.visibility_hidden = parent.visibility_hidden;
    computed.pointer_events_none = parent.pointer_events_none;
    computed.list_style_none = parent.list_style_none;
    computed.list_style_type = parent.list_style_type.clone();
    computed.list_style_inside = parent.list_style_inside;
    computed.list_style_image = parent.list_style_image.clone();
    computed.quotes = parent.quotes.clone();
    computed.image_orientation_none = parent.image_orientation_none;
}

/// Applies a CSS-wide keyword (`inherit`, `initial`, `unset`, `revert`) to `prop`.
///
/// Returns `Some(font_dirty)` if the keyword was handled, or `None` if `keyword` is
/// not a CSS-wide keyword (or `prop` is handled directly).
pub fn apply_css_wide_keyword(
    computed: &mut ComputedValues,
    prop: &str,
    keyword: &str,
    parent: Option<&ComputedValues>,
) -> Option<bool> {
    // Called for every keyword-valued declaration, and almost none of them are CSS-wide,
    // so this test must not allocate.
    let kw = keyword.trim();
    let use_inherit = if kw.eq_ignore_ascii_case("inherit") {
        true
    } else if kw.eq_ignore_ascii_case("initial") {
        false
    } else if kw.eq_ignore_ascii_case("unset") || kw.eq_ignore_ascii_case("revert") {
        is_inherited_property(prop)
    } else {
        return None;
    };

    let def = ComputedValues::default();
    let src = if use_inherit {
        parent.unwrap_or(&def)
    } else {
        &def
    };

    let mut font_dirty = false;
    match prop {
        "display" => {
            computed.display = src.display;
            computed.is_grid = src.display.is_grid();
            computed.flow_root = src.flow_root;
            computed.inline_table = src.inline_table;
            computed.table_group = src.table_group;
        }
        "grid-template-columns" => {
            computed.grid_tracks = src.grid_tracks.clone();
            computed.grid_cols = src.grid_cols;
            computed.grid_auto_fit_min = src.grid_auto_fit_min;
            computed.grid_col_line_names = src.grid_col_line_names.clone();
        }
        "grid-template-rows" => {
            computed.grid_rows = src.grid_rows.clone();
            computed.grid_row_line_names = src.grid_row_line_names.clone();
        }
        "grid-auto-columns" => {
            computed.grid_auto_columns = src.grid_auto_columns.clone();
        }
        "grid-template-areas" => {
            computed.grid_template_areas = src.grid_template_areas.clone();
        }
        "grid-column" => {
            computed.grid_col_start = src.grid_col_start;
            computed.grid_col_end = src.grid_col_end;
            computed.grid_col_span = src.grid_col_span;
            computed.grid_col_start_name = src.grid_col_start_name.clone();
            computed.grid_col_end_name = src.grid_col_end_name.clone();
        }
        "grid-row" => {
            computed.grid_row_start = src.grid_row_start;
            computed.grid_row_end = src.grid_row_end;
            computed.grid_row_span = src.grid_row_span;
            computed.grid_row_start_name = src.grid_row_start_name.clone();
            computed.grid_row_end_name = src.grid_row_end_name.clone();
        }
        "position" => computed.position = src.position,
        "color" => computed.color = src.color,
        "-webkit-text-fill-color" => computed.text_fill_color = src.text_fill_color,
        "background-color" => computed.background_color = src.background_color,
        "background-clip" | "-webkit-background-clip" => {
            computed.background_clip_text = src.background_clip_text;
            let v = src.bg.as_ref().map(|b| b.clips.clone()).unwrap_or_else(|| crate::background::BgLists::default().clips);
            computed.bg_mut().clips = v;
        }
        "background-image" => {
            computed.background_image = src.background_image.clone();
            computed.background_image_url = src.background_image_url.clone();
            let v = src.bg.as_ref().map(|b| b.images.clone()).unwrap_or_default();
            computed.bg_mut().images = v;
        }
        "background-size" => {
            computed.background_size = src.background_size;
            let v = src.bg.as_ref().map(|b| b.sizes.clone()).unwrap_or_else(|| crate::background::BgLists::default().sizes);
            computed.bg_mut().sizes = v;
        }
        "background-position" => {
            computed.background_position = src.background_position;
            let v = src.bg.as_ref().map(|b| b.positions.clone()).unwrap_or_else(|| crate::background::BgLists::default().positions);
            computed.bg_mut().positions = v;
        }
        "background-repeat" => {
            computed.background_repeat = src.background_repeat;
            let v = src.bg.as_ref().map(|b| b.repeats.clone()).unwrap_or_else(|| crate::background::BgLists::default().repeats);
            computed.bg_mut().repeats = v;
        }
        "background-origin" => {
            let v = src.bg.as_ref().map(|b| b.origins.clone()).unwrap_or_else(|| crate::background::BgLists::default().origins);
            computed.bg_mut().origins = v;
        }
        "mask-image" | "-webkit-mask-image" | "mask" | "-webkit-mask" => {
            computed.mask_image_url = src.mask_image_url.clone();
            let d = crate::background::MaskLists::default();
            let from = src.mask.as_deref().unwrap_or(&d);
            let images = from.lists.images.clone();
            computed.mask_mut().lists.images = images;
            if prop == "mask" || prop == "-webkit-mask" {
                // The shorthand sets every list.
                computed.mask = src.mask.clone();
            }
        }
        "mask-size" | "-webkit-mask-size" => {
            computed.mask_size = src.mask_size;
            let v = src.mask.as_ref().map(|m| m.lists.sizes.clone()).unwrap_or_else(|| crate::background::MaskLists::default().lists.sizes);
            computed.mask_mut().lists.sizes = v;
        }
        "mask-position" | "-webkit-mask-position" => {
            computed.mask_position = src.mask_position;
            let v = src.mask.as_ref().map(|m| m.lists.positions.clone()).unwrap_or_else(|| crate::background::MaskLists::default().lists.positions);
            computed.mask_mut().lists.positions = v;
        }
        "mask-repeat" | "-webkit-mask-repeat" => {
            computed.mask_repeat = src.mask_repeat;
            let v = src.mask.as_ref().map(|m| m.lists.repeats.clone()).unwrap_or_else(|| crate::background::MaskLists::default().lists.repeats);
            computed.mask_mut().lists.repeats = v;
        }
        "mask-origin" | "-webkit-mask-origin" => {
            let v = src.mask.as_ref().map(|m| m.lists.origins.clone()).unwrap_or_else(|| crate::background::MaskLists::default().lists.origins);
            computed.mask_mut().lists.origins = v;
        }
        "mask-clip" | "-webkit-mask-clip" => {
            let d = crate::background::MaskLists::default();
            let from = src.mask.as_deref().unwrap_or(&d);
            let (clips, no_clips) = (from.lists.clips.clone(), from.no_clips.clone());
            let m = computed.mask_mut();
            m.lists.clips = clips;
            m.no_clips = no_clips;
        }
        "mask-mode" => {
            let v = src.mask.as_ref().map(|m| m.modes.clone()).unwrap_or_else(|| crate::background::MaskLists::default().modes);
            computed.mask_mut().modes = v;
        }
        "mask-composite" | "-webkit-mask-composite" => {
            let v = src.mask.as_ref().map(|m| m.composites.clone()).unwrap_or_else(|| crate::background::MaskLists::default().composites);
            computed.mask_mut().composites = v;
        }
        "box-sizing" => computed.box_sizing_border_box = src.box_sizing_border_box,
        "box-shadow" => {
            computed.box_shadow = src.box_shadow;
            computed.box_shadows = src.box_shadows.clone();
        }
        "text-shadow" => computed.text_shadow = src.text_shadow,
        "width" => computed.width = src.width,
        "height" => computed.height = src.height,
        "min-width" => computed.min_width = src.min_width,
        "max-width" => computed.max_width = src.max_width,
        "min-height" => computed.min_height = src.min_height,
        "max-height" => computed.max_height = src.max_height,
        "margin-top" => computed.margin_top = src.margin_top,
        "margin-right" => computed.margin_right = src.margin_right,
        "margin-bottom" => computed.margin_bottom = src.margin_bottom,
        "margin-left" => computed.margin_left = src.margin_left,
        "padding-top" => computed.padding_top = src.padding_top,
        "padding-right" => computed.padding_right = src.padding_right,
        "padding-bottom" => computed.padding_bottom = src.padding_bottom,
        "padding-left" => computed.padding_left = src.padding_left,
        "top" => computed.top = src.top,
        "right" => computed.right = src.right,
        "bottom" => computed.bottom = src.bottom,
        "left" => computed.left = src.left,
        "border" | "border-width" => computed.border_spec_widths = src.border_spec_widths,
        "border-top-width" => computed.border_spec_widths[0] = src.border_spec_widths[0],
        "border-right-width" => computed.border_spec_widths[1] = src.border_spec_widths[1],
        "border-bottom-width" => computed.border_spec_widths[2] = src.border_spec_widths[2],
        "border-left-width" => computed.border_spec_widths[3] = src.border_spec_widths[3],
        "border-color" => computed.border_colors = src.border_colors,
        "border-top-color" => computed.border_colors[0] = src.border_colors[0],
        "border-right-color" => computed.border_colors[1] = src.border_colors[1],
        "border-bottom-color" => computed.border_colors[2] = src.border_colors[2],
        "border-left-color" => computed.border_colors[3] = src.border_colors[3],
        "border-style" => computed.border_styles = src.border_styles,
        "border-top-style" => computed.border_styles[0] = src.border_styles[0],
        "border-right-style" => computed.border_styles[1] = src.border_styles[1],
        "border-bottom-style" => computed.border_styles[2] = src.border_styles[2],
        "border-left-style" => computed.border_styles[3] = src.border_styles[3],
        name if nirvana_css::parser::is_radius_property(name) => {
            let base = name.strip_prefix("-webkit-").unwrap_or(name);
            let corner = match base {
                "border-top-left-radius" | "border-start-start-radius" => Some(0),
                "border-top-right-radius" | "border-start-end-radius" => Some(1),
                "border-bottom-right-radius" | "border-end-end-radius" => Some(2),
                "border-bottom-left-radius" | "border-end-start-radius" => Some(3),
                _ => None,
            };
            match corner {
                Some(i) => computed.corner_radii[i] = src.corner_radii[i],
                None => computed.corner_radii = src.corner_radii,
            }
            computed.sync_radius_mirror();
        }
        "outline-width" => computed.outline_width = src.outline_width,
        "outline-style" => {
            computed.outline_style = src.outline_style;
            computed.outline_auto = src.outline_auto;
        }
        "accent-color" => computed.accent_color = src.accent_color,
        "caret-color" => computed.caret_color = src.caret_color,
        "touch-action" => computed.touch_action = src.touch_action,
        "outline-color" => {
            computed.outline_color = src.outline_color;
            computed.outline_color_auto = src.outline_color_auto;
        }
        "outline-offset" => {
            computed.outline_offset = src.outline_offset;
            computed.outline_offset_inset = src.outline_offset_inset;
        }
        "font-size" => {
            computed.font_size = src.font_size;
            computed.keyword_font_size = src.keyword_font_size;
        }
        "font-weight" => {
            computed.font_weight = src.font_weight;
            font_dirty = true;
        }
        "font-style" => {
            computed.font_style_italic = src.font_style_italic;
            font_dirty = true;
        }
        "font-family" => {
            computed.font_family = src.font_family.clone();
            font_dirty = true;
        }
        "letter-spacing" => computed.letter_spacing = src.letter_spacing,
        "border-spacing" | "-nirvana-border-spacing-h" | "-nirvana-border-spacing-v" => {
            computed.border_spacing_h = src.border_spacing_h;
            computed.border_spacing_v = src.border_spacing_v;
        }
        "border-collapse" => computed.border_collapse = src.border_collapse,
        "table-layout" => computed.table_layout_fixed = src.table_layout_fixed,
        "word-spacing" => computed.word_spacing = src.word_spacing,
        "line-height" => {
            computed.line_height = src.line_height;
            computed.line_height_factor = src.line_height_factor;
        }
        "white-space" => computed.white_space = src.white_space,
        "text-transform" => computed.text_transform = src.text_transform,
        "text-decoration" | "text-decoration-line" => {
            computed.text_decoration_underline = src.text_decoration_underline;
        }
        "text-align" => computed.text_align = src.text_align,
        "text-indent" => computed.text_indent = src.text_indent,
        "text-overflow" => computed.text_overflow = src.text_overflow,
        "line-clamp" => {
            computed.line_clamp = src.line_clamp;
            computed.line_clamp_auto = src.line_clamp_auto;
        }
        "-webkit-line-clamp" => computed.webkit_line_clamp = src.webkit_line_clamp,
        "-webkit-box-orient" | "box-orient" => computed.webkit_box_vertical = src.webkit_box_vertical,
        "overflow-wrap" | "word-wrap" => computed.overflow_wrap = src.overflow_wrap,
        "word-break" => computed.word_break = src.word_break,
        "direction" => computed.direction = src.direction,
        "vertical-align" | "baseline-shift" => computed.vertical_align = src.vertical_align,
        "object-fit" => computed.object_fit = src.object_fit,
        "object-position" => computed.object_position = src.object_position,
        "float" => {
            computed.float_mode = src.float_mode;
            computed.float_active = src.float_mode != FloatMode::None;
        }
        "clear" => computed.clear = src.clear,
        "opacity" => computed.opacity = src.opacity,
        "z-index" => computed.z_index = src.z_index,
        "visibility" => computed.visibility_hidden = src.visibility_hidden,
        "pointer-events" => computed.pointer_events_none = src.pointer_events_none,
        "overflow" | "overflow-x" | "overflow-y" => {
            computed.overflow_hidden = src.overflow_hidden;
            computed.overflow_x_scroll = src.overflow_x_scroll;
            computed.overflow_x = src.overflow_x;
            computed.overflow_y = src.overflow_y;
            computed.overflow_visible_declared = src.overflow_visible_declared;
        }
        "contain" => {
            computed.contain_paint = src.contain_paint;
            computed.contain_size = src.contain_size;
            computed.contain_inline_size = src.contain_inline_size;
            computed.contain_style = src.contain_style;
            computed.contain_layout = src.contain_layout;
        }
        "content-visibility" => computed.content_visibility = src.content_visibility,
        "contain-intrinsic-size" => {
            computed.contain_intrinsic_width = src.contain_intrinsic_width;
            computed.contain_intrinsic_height = src.contain_intrinsic_height;
        }
        "appearance" | "-webkit-appearance" | "-moz-appearance" => {
            computed.appearance_none = src.appearance_none;
        }
        "transform" => {
            computed.transform = src.transform;
            computed.transform_ops = src.transform_ops.clone();
            computed.offscreen_hidden = false;
        }
        "transform-origin" => {
            computed.transform_origin = src.transform_origin;
            computed.transform_origin_set = src.transform_origin_set;
        }
        "transform-box" => computed.transform_box = src.transform_box,
        "translate" => computed.indiv_translate = src.indiv_translate.clone(),
        "rotate" => computed.indiv_rotate = src.indiv_rotate.clone(),
        "scale" => computed.indiv_scale = src.indiv_scale.clone(),
        "mix-blend-mode" => computed.mix_blend_mode = src.mix_blend_mode,
        "list-style" => {
            computed.list_style_none = src.list_style_none;
            computed.list_style_type = src.list_style_type.clone();
            computed.list_style_inside = src.list_style_inside;
            computed.list_style_image = src.list_style_image.clone();
        }
        "list-style-type" => {
            computed.list_style_none = src.list_style_none;
            computed.list_style_type = src.list_style_type.clone();
        }
        "list-style-position" => computed.list_style_inside = src.list_style_inside,
        "list-style-image" => computed.list_style_image = src.list_style_image.clone(),
        "image-orientation" => computed.image_orientation_none = src.image_orientation_none,
        "counter-reset" => computed.counter_reset = src.counter_reset.clone(),
        "counter-increment" => computed.counter_increment = src.counter_increment.clone(),
        "counter-set" => computed.counter_set = src.counter_set.clone(),
        "quotes" => computed.quotes = src.quotes.clone(),
        "flex-grow" => computed.flex_grow = src.flex_grow,
        "flex-shrink" => {
            computed.flex_shrink = src.flex_shrink;
            computed.flex_shrink_zero = src.flex_shrink <= 0.001;
        }
        "flex-basis" => computed.flex_basis = src.flex_basis,
        "gap" => {
            computed.gap = src.gap;
            computed.row_gap = src.row_gap;
            computed.column_gap = src.column_gap;
            computed.row_gap_pct = src.row_gap_pct;
            computed.column_gap_pct = src.column_gap_pct;
        }
        "row-gap" => {
            computed.row_gap = src.row_gap;
            computed.row_gap_pct = src.row_gap_pct;
        }
        "column-gap" => {
            computed.column_gap = src.column_gap;
            computed.column_gap_pct = src.column_gap_pct;
        }
        "align-self" => computed.align_self = src.align_self,
        "justify-self" => computed.justify_self = src.justify_self,
        "place-self" => {
            computed.align_self = src.align_self;
            computed.justify_self = src.justify_self;
        }
        "content" => {
            computed.content = src.content.clone();
            computed.content_none = src.content_none;
        }
        "all" => return None, // Handled in full by `apply_declaration`
        _ if copy_listed_fields(prop, computed, src) => {}
        _ => {
            // Unlisted property with a CSS-wide keyword: consume cleanly as no-op
            let _ = (
                AlignSelf::Auto,
                BackgroundRepeat::Repeat,
                BackgroundSize::Auto,
                ClearMode::None,
                ContentKind::None,
                Direction::Ltr,
                Display::Inline,
                Length::Auto,
                MixBlendMode::Normal,
                ObjectFit::Fill,
                OverflowWrap::Normal,
                Position::Static,
                Rgba::new(0, 0, 0, 0),
                TextAlign::Left,
                TextOverflow::Clip,
                TextTransform::None,
                Transform2d::default(),
                VerticalAlign::Baseline,
                WhiteSpace::Normal,
                WordBreak::Normal,
            );
        }
    }
    Some(font_dirty)
}
