//! Hit testing against a built display list.
//!
//! The display list already holds everything that decides what a tap lands on: paint
//! order (so z-index and stacking contexts), `overflow` clips, element scroll offsets,
//! fixed and sticky boxes, and transforms. [`hit_test`] replays the list's positioning
//! state exactly as the canvas does and returns the node of the last
//! [`DisplayCommand::HitBox`] under the point, which is the box painted on top.

use crate::display_list::{DisplayCommand, DisplayList};
use nirvana_core::geometry::Rect;
use nirvana_dom::NodeId;

type LayerHitInfo = (f32, f32, Option<Vec<(f32, f32)>>);

/// A clip in the coordinate space of one layer level (see [`Level`]).
#[derive(Clone, Copy)]
struct Clip {
    rect: Rect,
    radius: f32,
}

/// One compositing layer level. `point` is the tap point mapped into this level's
/// (unscaled, unshifted) buffer space; `clips` are the clips pushed while painting it.
struct Level {
    point: Option<(f32, f32)>,
    clips: Vec<Clip>,
}

fn in_clip(c: &Clip, (x, y): (f32, f32)) -> bool {
    let r = c.rect;
    if !(x >= r.x() && y >= r.y() && x < r.right() && y < r.bottom()) {
        return false;
    }
    let rad = c.radius.min(r.width() / 2.0).min(r.height() / 2.0);
    if rad <= 0.5 {
        return true;
    }
    // Outside a rounded corner?
    let cx = if x < r.x() + rad {
        r.x() + rad
    } else if x > r.right() - rad {
        r.right() - rad
    } else {
        return true;
    };
    let cy = if y < r.y() + rad {
        r.y() + rad
    } else if y > r.bottom() - rad {
        r.bottom() - rad
    } else {
        return true;
    };
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= rad * rad
}

fn in_polygon(poly: &[(f32, f32)], (x, y): (f32, f32)) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Returns the node whose hit area is painted on top at viewport point `(x, y)`, in CSS
/// px relative to the viewport's top-left corner, with the page scrolled by
/// `(scroll_x, scroll_y)`. `None` when no hit area covers the point.
pub fn hit_test(list: &DisplayList, x: f32, y: f32, scroll_x: f32, scroll_y: f32) -> Option<NodeId> {
    let mut found = None;
    walk_hits(list, x, y, scroll_x, scroll_y, &mut |node| found = Some(node));
    found
}

/// Every node whose hit area covers viewport point `(x, y)`, topmost first, each once
/// (`document.elementsFromPoint`). Coordinates as in [`hit_test`].
pub fn hit_test_all(list: &DisplayList, x: f32, y: f32, scroll_x: f32, scroll_y: f32) -> Vec<NodeId> {
    let mut hits = Vec::new();
    walk_hits(list, x, y, scroll_x, scroll_y, &mut |node| hits.push(node));
    let mut seen = std::collections::HashSet::new();
    hits.into_iter().rev().filter(|n| seen.insert(*n)).collect()
}

/// Calls `hit` with the node of each hit area under the point, in paint order.
fn walk_hits(list: &DisplayList, x: f32, y: f32, scroll_x: f32, scroll_y: f32, hit: &mut dyn FnMut(NodeId)) {
    if !(x.is_finite() && y.is_finite()) {
        return;
    }
    let (base_x, base_y) = (-scroll_x, -scroll_y);
    let mut fixed_depth = 0u32;
    let mut sticky: Vec<(f32, f32, f32)> = Vec::new();
    let mut tx_stack: Vec<(f32, f32)> = Vec::new();
    let (mut tx_acc, mut ty_acc) = (0.0f32, 0.0f32);
    let mut levels = vec![Level { point: Some((x, y)), clips: Vec::new() }];
    // Per open layer: its offset and clip polygon, to test hits inside it.
    // Per open layer: its x and y offsets and, when clipped by a polygon, the polygon.
    let mut layer_info: Vec<LayerHitInfo> = Vec::new();

    for cmd in &list.commands {
        let (raw_ox, raw_oy) = if fixed_depth > 0 {
            (0.0, 0.0)
        } else if let Some(&(natural_y, sticky_top, max_y)) = sticky.last() {
            let pinned_y = (scroll_y + sticky_top).clamp(natural_y, max_y.max(natural_y));
            (base_x, base_y + (pinned_y - natural_y))
        } else {
            (base_x, base_y)
        };
        let (off_x, off_y) = (raw_ox + tx_acc, raw_oy + ty_acc);
        match cmd {
            DisplayCommand::FixedBegin => fixed_depth += 1,
            DisplayCommand::FixedEnd => fixed_depth = fixed_depth.saturating_sub(1),
            DisplayCommand::StickyBegin { natural_y, sticky_top, max_y } => sticky.push((*natural_y, *sticky_top, *max_y)),
            DisplayCommand::StickyEnd => {
                sticky.pop();
            }
            DisplayCommand::PushTransform { tx, ty, .. } => {
                tx_stack.push((*tx, *ty));
                tx_acc += *tx;
                ty_acc += *ty;
            }
            DisplayCommand::PopTransform => {
                if let Some((tx, ty)) = tx_stack.pop() {
                    tx_acc -= tx;
                    ty_acc -= ty;
                }
            }
            DisplayCommand::PushClip { rect } => {
                let rect = Rect::new(rect.x() + off_x, rect.y() + off_y, rect.width(), rect.height());
                if let Some(l) = levels.last_mut() {
                    l.clips.push(Clip { rect, radius: 0.0 });
                }
            }
            DisplayCommand::PushRoundedClip { rect, radius } => {
                let rect = Rect::new(rect.x() + off_x, rect.y() + off_y, rect.width(), rect.height());
                if let Some(l) = levels.last_mut() {
                    l.clips.push(Clip { rect, radius: *radius });
                }
            }
            DisplayCommand::PopClip => {
                if let Some(l) = levels.last_mut() {
                    l.clips.pop();
                }
            }
            DisplayCommand::PushLayer(layer) => {
                let parent = levels.last().and_then(|l| l.point);
                // Buffer space of the parent -> buffer space of this layer: undo the
                // layer's transform, which maps `u - off` through `matrix` and adds `off`.
                let point = parent.and_then(|(px, py)| match layer.matrix {
                    None => Some((px, py)),
                    Some(m) => {
                        let inv = crate::layer::invert3(&m)?;
                        let (qx, qy) = crate::layer::apply3(&inv, px - off_x, py - off_y)?;
                        Some((qx + off_x, qy + off_y))
                    }
                });
                levels.push(Level { point, clips: Vec::new() });
                layer_info.push((off_x, off_y, layer.clip.clone()));
            }
            DisplayCommand::PopLayer => {
                if levels.len() > 1 {
                    levels.pop();
                    layer_info.pop();
                }
            }
            DisplayCommand::HitBox { rect, node } => {
                let Some(&Level { point: Some((px, py)), .. }) = levels.last() else { continue };
                let (lx, ly) = (px - off_x, py - off_y);
                if !(lx >= rect.x() && ly >= rect.y() && lx < rect.right() && ly < rect.bottom()) {
                    continue;
                }
                let clipped = levels
                    .iter()
                    .any(|l| l.point.is_none_or(|p| l.clips.iter().any(|c| !in_clip(c, p))));
                if clipped {
                    continue;
                }
                let outside_shape = layer_info.iter().zip(levels.iter().skip(1)).any(|((ox, oy, poly), l)| {
                    match (poly, l.point) {
                        (Some(poly), Some((px, py))) => !in_polygon(poly, (px - ox, py - oy)),
                        _ => false,
                    }
                });
                if !outside_shape {
                    hit(*node);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_list::Layer;

    fn ids(n: usize) -> Vec<NodeId> {
        (0..n as u32).map(NodeId::from_raw).collect()
    }

    fn hb(x: f32, y: f32, w: f32, h: f32, node: NodeId) -> DisplayCommand {
        DisplayCommand::HitBox { rect: Rect::new(x, y, w, h), node }
    }

    #[test]
    fn last_painted_box_wins() {
        let n = ids(2);
        let list = DisplayList { commands: vec![hb(0.0, 0.0, 100.0, 100.0, n[0]), hb(10.0, 10.0, 20.0, 20.0, n[1])] };
        assert_eq!(hit_test(&list, 15.0, 15.0, 0.0, 0.0), Some(n[1]));
        assert_eq!(hit_test(&list, 50.0, 50.0, 0.0, 0.0), Some(n[0]));
        assert_eq!(hit_test(&list, 150.0, 50.0, 0.0, 0.0), None);
    }

    #[test]
    fn page_scroll_moves_boxes_but_not_fixed_ones() {
        let n = ids(2);
        let list = DisplayList {
            commands: vec![
                hb(0.0, 500.0, 100.0, 50.0, n[0]),
                DisplayCommand::FixedBegin,
                hb(0.0, 0.0, 100.0, 40.0, n[1]),
                DisplayCommand::FixedEnd,
            ],
        };
        assert_eq!(hit_test(&list, 10.0, 20.0, 0.0, 480.0), Some(n[1]), "fixed header stays on top");
        assert_eq!(hit_test(&list, 10.0, 45.0, 0.0, 480.0), Some(n[0]));
        assert_eq!(hit_test(&list, 10.0, 520.0, 0.0, 0.0), Some(n[0]));
    }

    #[test]
    fn clips_and_element_scroll() {
        let n = ids(3);
        let list = DisplayList {
            commands: vec![
                hb(0.0, 0.0, 100.0, 100.0, n[0]),
                DisplayCommand::PushClip { rect: Rect::new(0.0, 0.0, 100.0, 100.0) },
                DisplayCommand::PushTransform { tx: 0.0, ty: -150.0, scale_x: 1.0, scale_y: 1.0, origin: Default::default() },
                hb(0.0, 0.0, 100.0, 50.0, n[1]),
                hb(0.0, 150.0, 100.0, 50.0, n[2]),
                DisplayCommand::PopTransform,
                DisplayCommand::PopClip,
            ],
        };
        // Scrolled by 150: the third box is at the top of the container.
        assert_eq!(hit_test(&list, 10.0, 10.0, 0.0, 0.0), Some(n[2]));
        // Below the container's visible area nothing inside it is hit.
        assert_eq!(hit_test(&list, 10.0, 120.0, 0.0, 0.0), None);
    }

    #[test]
    fn rounded_clip_corner_misses() {
        let n = ids(2);
        let list = DisplayList {
            commands: vec![
                DisplayCommand::PushRoundedClip { rect: Rect::new(0.0, 0.0, 100.0, 100.0), radius: 50.0 },
                hb(0.0, 0.0, 100.0, 100.0, n[0]),
                DisplayCommand::PopClip,
            ],
        };
        assert_eq!(hit_test(&list, 50.0, 50.0, 0.0, 0.0), Some(n[0]));
        assert_eq!(hit_test(&list, 3.0, 3.0, 0.0, 0.0), None);
    }

    #[test]
    fn layer_transform_and_clip_path() {
        let n = ids(1);
        // translate(200px, 0) as a layer matrix, with a clip-path that keeps the left half.
        let layer = Layer {
            bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
            opacity: 1.0,
            blend: Default::default(),
            filters: Vec::new(),
            clip: Some(vec![(0.0, 0.0), (50.0, 0.0), (50.0, 100.0), (0.0, 100.0)]),
            matrix: Some([1.0, 0.0, 200.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            mask: None,
        };
        let list = DisplayList {
            commands: vec![
                DisplayCommand::PushLayer(Box::new(layer)),
                hb(0.0, 0.0, 100.0, 100.0, n[0]),
                DisplayCommand::PopLayer,
            ],
        };
        assert_eq!(hit_test(&list, 10.0, 10.0, 0.0, 0.0), None, "box moved away");
        assert_eq!(hit_test(&list, 210.0, 10.0, 0.0, 0.0), Some(n[0]));
        assert_eq!(hit_test(&list, 280.0, 10.0, 0.0, 0.0), None, "clipped by clip-path");
    }

    #[test]
    fn all_hits_come_topmost_first_and_once() {
        let n = ids(3);
        let list = DisplayList {
            commands: vec![
                hb(0.0, 0.0, 100.0, 100.0, n[0]),
                hb(0.0, 0.0, 50.0, 50.0, n[1]),
                // A second fragment of the same node (a wrapped line) counts once.
                hb(0.0, 0.0, 30.0, 30.0, n[1]),
                hb(60.0, 60.0, 10.0, 10.0, n[2]),
            ],
        };
        assert_eq!(hit_test_all(&list, 10.0, 10.0, 0.0, 0.0), vec![n[1], n[0]]);
        assert_eq!(hit_test_all(&list, 65.0, 65.0, 0.0, 0.0), vec![n[2], n[0]]);
        assert!(hit_test_all(&list, 500.0, 5.0, 0.0, 0.0).is_empty());
        assert!(hit_test_all(&list, f32::NAN, 5.0, 0.0, 0.0).is_empty());
    }

    #[test]
    fn sticky_box_pins_to_top() {
        let n = ids(1);
        let list = DisplayList {
            commands: vec![
                DisplayCommand::StickyBegin { natural_y: 300.0, sticky_top: 0.0, max_y: 2000.0 },
                hb(0.0, 300.0, 100.0, 40.0, n[0]),
                DisplayCommand::StickyEnd,
            ],
        };
        assert_eq!(hit_test(&list, 10.0, 10.0, 0.0, 600.0), Some(n[0]));
        assert_eq!(hit_test(&list, 10.0, 310.0, 0.0, 0.0), Some(n[0]));
    }
}
