//! Which framebuffer rows a new display list paints differently from the one on screen.
//!
//! A tap that turns one link's hover colour on or off changes a few commands of a
//! full-page list. Repainting only the rows those commands touch (with the whole list,
//! as the scroll path repaints exposed strips) gives the same pixels as a full repaint
//! at a fraction of the cost.
//!
//! The lists are compared by their common first and last commands; the commands in
//! between, old and new, are the change. Their vertical reach is worked out in page CSS
//! px and mapped to device rows. A change inside or around a transform, a compositing
//! layer or a fixed or sticky region, or any backdrop filter in the list, makes the
//! answer `None`: repaint everything.

use crate::display_list::{DisplayCommand, DisplayList};

/// Vertical reach of one painting command in page CSS px, or `None` when it cannot be
/// told from the command alone. Commands that paint nothing reach nowhere.
fn reach(cmd: &DisplayCommand) -> Option<Option<(f32, f32)>> {
    use DisplayCommand as C;
    let rect = |r: &nirvana_core::geometry::Rect| Some(Some((r.y(), r.y() + r.height())));
    match cmd {
        C::SolidColor { rect: r, .. }
        | C::Border { rect: r, .. }
        | C::RoundedRect { rect: r, .. }
        | C::RoundedBorder { rect: r, .. }
        | C::StyledBorder { rect: r, .. }
        | C::DrawImage { rect: r, .. }
        | C::Gradient { rect: r, .. }
        | C::TiledGradient { rect: r, .. }
        | C::Caret { rect: r, .. }
        | C::TextSelection { rect: r, .. } => rect(r),
        // Glyphs sit around the baseline; ascenders, accents, descenders and the
        // underline stay well inside two font sizes above and one below.
        C::Text { origin, font_size, .. } => {
            let f = font_size.abs().max(1.0);
            Some(Some((origin.y - 2.0 * f, origin.y + f)))
        }
        C::BoxShadow { rect: r, offset_y, blur, spread, inset, .. } => {
            if *inset {
                return rect(r);
            }
            let m = blur.abs() * 2.0 + spread.max(0.0) + 2.0;
            Some(Some((r.y() + offset_y - m, r.y() + r.height() + offset_y + m)))
        }
        C::HitBox { .. } | C::PushClip { .. } | C::PushRoundedClip { .. } | C::PopClip => Some(None),
        C::BackdropFilter { .. }
        | C::BackdropBlur { .. }
        | C::PushTransform { .. }
        | C::PopTransform
        | C::FixedBegin
        | C::FixedEnd
        | C::StickyBegin { .. }
        | C::StickyEnd
        | C::PushLayer(_)
        | C::PopLayer => None,
    }
}

/// The device rows `[y0, y1)` of a `height`-row framebuffer showing the page at
/// `scroll_y` (CSS px) and `scale` where `new` paints differently from `old`, merged and
/// sorted; empty when the lists are equal. `None` when the change cannot be bounded this
/// way, or covers so much of the screen that a full repaint costs about the same.
pub fn changed_rows(old: &DisplayList, new: &DisplayList, scroll_y: f32, scale: f32, height: u32) -> Option<Vec<(u32, u32)>> {
    let (a, b) = (&old.commands, &new.commands);
    // A backdrop filter reads the pixels under it, beyond any band: repaint everything.
    if a.iter().chain(b.iter()).any(|c| matches!(c, DisplayCommand::BackdropFilter { .. } | DisplayCommand::BackdropBlur { .. })) {
        return None;
    }
    let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    // Reach is only known outside transforms, layers and fixed or sticky regions, which
    // may sit before or after the change but must not hold it.
    let mut open = 0i64;
    for c in &a[..prefix] {
        match c {
            DisplayCommand::PushTransform { .. } | DisplayCommand::PushLayer(_) | DisplayCommand::FixedBegin | DisplayCommand::StickyBegin { .. } => open += 1,
            DisplayCommand::PopTransform | DisplayCommand::PopLayer | DisplayCommand::FixedEnd | DisplayCommand::StickyEnd => open -= 1,
            _ => {}
        }
    }
    if open != 0 {
        return None;
    }
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a.iter().rev().zip(b.iter().rev()).take(max_suffix).take_while(|(x, y)| x == y).count();
    let (old_mid, new_mid) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    // The common tail must paint under the same clips in both: each changed run opens
    // and closes its own clips.
    let balanced = |run: &[DisplayCommand]| {
        let mut depth = 0i64;
        for c in run {
            match c {
                DisplayCommand::PushClip { .. } | DisplayCommand::PushRoundedClip { .. } => depth += 1,
                DisplayCommand::PopClip => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        depth == 0
    };
    if !balanced(old_mid) || !balanced(new_mid) || old_mid.iter().chain(new_mid.iter()).any(|c| reach(c).is_none()) {
        return None;
    }
    let changed = old_mid.iter().chain(new_mid.iter());
    let h = height as f32;
    let mut rows: Vec<(u32, u32)> = Vec::new();
    for cmd in changed {
        let Some(Some((top, bottom))) = reach(cmd) else { continue };
        if !(top.is_finite() && bottom.is_finite()) {
            return None;
        }
        let y0 = ((top - scroll_y) * scale - 2.0).floor().clamp(0.0, h);
        let y1 = ((bottom - scroll_y) * scale + 2.0).ceil().clamp(0.0, h);
        if y1 > y0 {
            rows.push((y0 as u32, y1 as u32));
        }
    }
    rows.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(rows.len());
    for (y0, y1) in rows {
        match merged.last_mut() {
            Some(last) if y0 <= last.1 => last.1 = last.1.max(y1),
            _ => merged.push((y0, y1)),
        }
    }
    let total: u32 = merged.iter().map(|(a, b)| b - a).sum();
    (total < height * 2 / 3).then_some(merged)
}
