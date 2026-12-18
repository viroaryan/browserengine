//! Where transformed boxes end up on the page, for script geometry.
//!
//! CSSOM View 6.1 `getBoundingClientRect()` and `getClientRects()` report boxes after
//! every transform on the element and its ancestors is applied: the rectangle returned
//! is the smallest axis-aligned one that holds the transformed border box. Paint and
//! hit testing already apply these transforms through compositing layers; this module
//! applies the same matrices to the layout boxes so scripts see what is painted.

use nirvana_core::geometry::Rect;
use nirvana_dom::NodeId;
use nirvana_layout::box_type::{BoxType, LayoutBox};
use nirvana_style::compute::StyleTree;
use nirvana_style::effects as fx;
use nirvana_style::values::ComputedValues;
use std::collections::HashMap;

/// Row-major 3x3 projective matrix acting on `(x, y, 1)`.
pub type Mat3 = [f32; 9];

pub const IDENTITY3: Mat3 = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// `a * b` (apply `b` first, then `a`).
pub fn mul3(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut r = [0.0f32; 9];
    for i in 0..3 {
        for j in 0..3 {
            r[i * 3 + j] = (0..3).map(|k| a[i * 3 + k] * b[k * 3 + j]).sum();
        }
    }
    r
}

/// Maps a point through `m`, or `None` when it lands behind the viewer (w <= 0).
pub fn apply3(m: &Mat3, x: f32, y: f32) -> Option<(f32, f32)> {
    let w = m[6] * x + m[7] * y + m[8];
    if w <= 1e-6 || !w.is_finite() {
        return None;
    }
    Some(((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w))
}

fn is_identity(m: &Mat3) -> bool {
    m.iter().zip(IDENTITY3.iter()).all(|(a, b)| (a - b).abs() < 1e-5)
}

/// The page-space matrix of `b`'s `transform` property, `transform-origin` and the
/// parent's `perspective` included; `None` when it has no transform function list and
/// no perspective applies. This is the matrix its compositing layer paints with.
pub fn layer_matrix(b: &LayoutBox, s: &ComputedValues) -> Option<Mat3> {
    if s.transform_ops.is_empty() && s.parent_perspective <= 0.0 {
        return None;
    }
    let bb = b.dimensions.border_box();
    // `transform-box: content-box` measures the origin and percentages on the content
    // box; every other value means the border box for a CSS box.
    let rb = if s.transform_box == 1 { b.dimensions.content } else { bb };
    let ox = rb.x() + fx::resolve(&s.transform_origin.0, rb.width());
    let oy = rb.y() + fx::resolve(&s.transform_origin.1, rb.height());
    let local = fx::compose(&s.transform_ops, rb.width(), rb.height());
    let mut m = fx::mat_mul(&fx::translate3d(ox, oy, 0.0), &fx::mat_mul(&local, &fx::translate3d(-ox, -oy, 0.0)));
    if s.parent_perspective > 0.0 && !s.transform_ops.is_empty() {
        // Seen through the parent's perspective, from the centre of this box.
        let (cx, cy) = (bb.x() + bb.width() * 0.5, bb.y() + bb.height() * 0.5);
        let p = fx::TransformOp::Perspective(s.parent_perspective).matrix(0.0, 0.0);
        let pm = fx::mat_mul(&fx::translate3d(cx, cy, 0.0), &fx::mat_mul(&p, &fx::translate3d(-cx, -cy, 0.0)));
        m = fx::mat_mul(&pm, &m);
    }
    Some(fx::flatten(&m))
}

/// Everything painting applies to `b` itself: the shorthand translation the painter
/// pushes first, then the layer matrix.
pub fn own_transform(b: &LayoutBox, s: &ComputedValues) -> Option<Mat3> {
    let legacy = (!s.transform.is_identity()).then_some([1.0, 0.0, s.transform.tx, 0.0, 1.0, s.transform.ty, 0.0, 0.0, 1.0]);
    match (legacy, layer_matrix(b, s)) {
        (None, None) => None,
        (Some(t), None) => Some(t),
        (None, Some(m)) => Some(m),
        (Some(t), Some(m)) => Some(mul3(&t, &m)),
    }
}

/// The axis-aligned bounds of `rect` mapped through `m`, or `None` when a corner falls
/// behind the viewer.
pub fn transformed_bounds(m: &Mat3, rect: Rect) -> Option<Rect> {
    let corners = [
        (rect.x(), rect.y()),
        (rect.x() + rect.width(), rect.y()),
        (rect.x(), rect.y() + rect.height()),
        (rect.x() + rect.width(), rect.y() + rect.height()),
    ];
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for (x, y) in corners {
        let (px, py) = apply3(m, x, y)?;
        x0 = x0.min(px);
        y0 = y0.min(py);
        x1 = x1.max(px);
        y1 = y1.max(py);
    }
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// The border box bounds, after transforms, of every element box that sits under a
/// non-identity transform (its own or an ancestor's). Boxes without one are left out,
/// as their layout rectangle is already what is painted.
pub fn transformed_border_boxes(root: &LayoutBox, style_tree: &StyleTree) -> HashMap<NodeId, Rect> {
    let mut out = HashMap::new();
    walk(root, style_tree, IDENTITY3, &mut out);
    out
}

fn walk(b: &LayoutBox, st: &StyleTree, inherited: Mat3, out: &mut HashMap<NodeId, Rect>) {
    let pseudo = matches!(b.box_type, BoxType::PseudoElement { .. });
    let mut m = inherited;
    if !pseudo
        && let Some(id) = b.node_id()
    {
        if let Some(own) = st.get_style(id).and_then(|s| own_transform(b, s)) {
            m = mul3(&inherited, &own);
        }
        if !is_identity(&m) {
            if let Some(r) = transformed_bounds(&m, b.dimensions.border_box()) {
                out.insert(id, r);
            }
        } else {
            // A later box of the same element outside any transform wins, as the
            // layout rectangle table keeps the last box too.
            out.remove(&id);
        }
    }
    for c in &b.children {
        walk(c, st, m, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_maps_points_through() {
        assert_eq!(apply3(&IDENTITY3, 3.0, 4.0), Some((3.0, 4.0)));
    }

    #[test]
    fn product_applies_right_hand_matrix_first() {
        let t = [1.0, 0.0, 10.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        let s = [2.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0];
        // Scale, then translate.
        assert_eq!(apply3(&mul3(&t, &s), 1.0, 1.0), Some((12.0, 2.0)));
        // Translate, then scale.
        assert_eq!(apply3(&mul3(&s, &t), 1.0, 1.0), Some((22.0, 2.0)));
    }

    #[test]
    fn bounds_of_a_rotated_square_grow() {
        let (c, s) = (std::f32::consts::FRAC_PI_4.cos(), std::f32::consts::FRAC_PI_4.sin());
        // Rotate 45 degrees about the square's centre (50, 50).
        let r = [c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0];
        let to = [1.0, 0.0, 50.0, 0.0, 1.0, 50.0, 0.0, 0.0, 1.0];
        let back = [1.0, 0.0, -50.0, 0.0, 1.0, -50.0, 0.0, 0.0, 1.0];
        let m = mul3(&to, &mul3(&r, &back));
        let b = transformed_bounds(&m, Rect::new(0.0, 0.0, 100.0, 100.0)).unwrap();
        let diag = 100.0 * std::f32::consts::SQRT_2;
        assert!((b.width() - diag).abs() < 0.01, "{b:?}");
        assert!((b.x() - (50.0 - diag / 2.0)).abs() < 0.01, "{b:?}");
    }

    #[test]
    fn points_behind_the_viewer_have_no_bounds() {
        let m = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -1.0];
        assert!(transformed_bounds(&m, Rect::new(0.0, 0.0, 1.0, 1.0)).is_none());
    }
}
