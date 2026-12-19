//! Complete document layout pipeline with viewport initial containing block.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::tree_builder::{build_layout_tree_with_context, LayoutContext};
use nirvana_core::geometry::{Rect, Size};
use nirvana_dom::DomTree;
use nirvana_style::compute::StyleTree;
use std::cell::Cell;

thread_local! {
    static LAST_VIEWPORT: Cell<Size> = const { Cell::new(Size { width: 0.0, height: 0.0 }) };
    static QUIRKS: Cell<bool> = const { Cell::new(false) };
}

/// Whether the document being laid out on this thread is in quirks mode (HTML §13.2.6.4.1:
/// no or an old doctype). Quirks mode drops the strut from lines with no text (Quirks
/// Mode §3.3, "the line height calculation quirk").
pub(crate) fn quirks_mode() -> bool {
    QUIRKS.with(|q| q.get())
}

/// The viewport of the most recent layout on this thread (zero before any). Painting
/// uses it for viewport-relative things such as `background-attachment: fixed` when the
/// caller does not pass a viewport itself.
pub fn last_layout_viewport() -> Size {
    LAST_VIEWPORT.with(|v| v.get())
}

/// Performs full document layout given a DOM tree, computed style tree, and viewport size.
/// Returns the root `LayoutBox` with fully calculated coordinates and dimensions.
pub fn layout_document(
    dom: &DomTree,
    style_tree: &StyleTree,
    viewport: Size,
) -> Option<LayoutBox> {
    layout_document_with_context(dom, style_tree, viewport, &LayoutContext::default())
}

/// Performs full document layout with an explicit `LayoutContext` (e.g. intrinsic image sizes).
pub fn layout_document_with_context(
    dom: &DomTree,
    style_tree: &StyleTree,
    viewport: Size,
    context: &LayoutContext,
) -> Option<LayoutBox> {
    let mut ctx = context.clone();
    if ctx.viewport_width <= 0.0 {
        ctx.viewport_width = viewport.width;
    }
    let mut root_box = build_layout_tree_with_context(dom, style_tree, &ctx)?;

    let initial_containing_block = Dimensions {
        content: Rect::new(0.0, 0.0, viewport.width, viewport.height),
        ..Default::default()
    };

    LAST_VIEWPORT.with(|v| v.set(viewport));
    QUIRKS.with(|q| q.set(dom.quirks_mode() == nirvana_dom::QuirksMode::Quirks));
    root_box.layout(&initial_containing_block, style_tree);
    crate::position::layout_all_out_of_flow(
        &mut root_box,
        &initial_containing_block,
        &initial_containing_block,
        style_tree,
    );
    crate::block::apply_root_fixed_header_clearance(&mut root_box, style_tree, viewport.width);
    Some(root_box)
}
