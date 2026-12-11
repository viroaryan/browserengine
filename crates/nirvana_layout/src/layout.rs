//! Complete document layout pipeline with viewport initial containing block.

use crate::box_type::LayoutBox;
use crate::dimensions::Dimensions;
use crate::tree_builder::{build_layout_tree_with_context, LayoutContext};
use nirvana_core::geometry::{Rect, Size};
use nirvana_dom::DomTree;
use nirvana_style::compute::StyleTree;
use std::cell::Cell;

thread_local! {
    static CURRENT_VIEWPORT: Cell<Size> = const { Cell::new(Size { width: 0.0, height: 0.0 }) };
    static LAST_VIEWPORT: Cell<Size> = const { Cell::new(Size { width: 0.0, height: 0.0 }) };
}

/// The viewport of the most recent layout on this thread (zero before any). Painting
/// uses it for viewport-relative things such as `background-attachment: fixed` when the
/// caller does not pass a viewport itself.
pub fn last_layout_viewport() -> Size {
    LAST_VIEWPORT.with(|v| v.get())
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn current_viewport() -> Size {
    CURRENT_VIEWPORT.with(|v| v.get())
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

    let prev_vp = CURRENT_VIEWPORT.with(|v| v.replace(viewport));
    LAST_VIEWPORT.with(|v| v.set(viewport));
    root_box.layout(&initial_containing_block, style_tree);
    crate::position::layout_all_out_of_flow(
        &mut root_box,
        &initial_containing_block,
        &initial_containing_block,
        style_tree,
    );
    CURRENT_VIEWPORT.with(|v| v.set(prev_vp));
    crate::block::apply_root_fixed_header_clearance(&mut root_box, style_tree, viewport.width);
    Some(root_box)
}
