//! Line boxes align their items on the baseline (CSS 2.1 §10.8): images sit on the
//! baseline with the strut's descent below them, inline-blocks align by their last
//! line, and `vertical-align` moves boxes to the line's top, bottom or middle.

use nirvana_core::geometry::Size;
use nirvana_dom::DomTree;
use nirvana_html::parse_html;
use nirvana_layout::box_type::LayoutBox;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

fn layout(html: &str) -> (DomTree, LayoutBox) {
    let dom = parse_html(html);
    let styles = compute_styles(&dom, &[]);
    let root = layout_document(&dom, &styles, Size::new(800.0, 600.0)).expect("layout");
    (dom, root)
}

fn find<'a>(dom: &DomTree, b: &'a LayoutBox, id: &str) -> Option<&'a LayoutBox> {
    if b.node_id().is_some_and(|n| dom.get_attribute(n, "id") == Some(id)) {
        return Some(b);
    }
    b.children.iter().find_map(|c| find(dom, c, id))
}

fn text_run_baseline(b: &LayoutBox) -> Option<f32> {
    let run = b.text_runs.first().or_else(|| b.children.iter().find_map(|c| c.text_runs.first()))?;
    let face = &run.font.face.font;
    let (a, d) = (face.ascent(run.font_size), face.descent(run.font_size));
    let half = (run.rect.height() - (a - d).max(run.font_size)) * 0.5;
    Some(run.rect.y() + half + a)
}

#[test]
fn an_image_sits_on_the_baseline_with_the_descent_below() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=d style="font-size:16px; line-height:20px">
        <span id=t>Text</span><img id=i width=40 height=40></div>"#,
    );
    let d = find(&dom, &root, "d").unwrap();
    let img = find(&dom, &root, "i").unwrap();
    let t = find(&dom, &root, "t").unwrap();
    let base = text_run_baseline(t).expect("text baseline");
    let img_bottom = img.dimensions.margin_box().bottom();
    assert!((img_bottom - base).abs() < 0.6, "image bottom {img_bottom} on the baseline {base}");
    // The line is taller than the image: the strut's descent hangs below it.
    let h = d.dimensions.content.height();
    assert!(h > 40.5 && h < 50.0, "line holds the image and the descent: {h}");
}

#[test]
fn quirks_mode_drops_the_strut_from_lines_without_text() {
    let (dom, root) = layout(r#"<body style="margin:0"><div id=d style="line-height:20px"><img width=40 height=40></div>"#);
    let d = find(&dom, &root, "d").unwrap();
    assert!((d.dimensions.content.height() - 40.0).abs() < 0.6, "{}", d.dimensions.content.height());
    let (dom, root) = layout(r#"<!DOCTYPE html><body style="margin:0"><div id=d style="line-height:20px"><img width=40 height=40></div>"#);
    let d = find(&dom, &root, "d").unwrap();
    assert!(d.dimensions.content.height() > 40.5, "standards mode keeps the strut: {}", d.dimensions.content.height());
}

#[test]
fn vertical_align_top_bottom_and_middle() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=d style="font-size:16px; line-height:20px">
        x<img id=big width=10 height=60><img id=top width=10 height=10 style="vertical-align:top"><img id=bot width=10 height=10 style="vertical-align:bottom"><img id=mid width=10 height=10 style="vertical-align:middle"></div>"#,
    );
    let d = find(&dom, &root, "d").unwrap();
    let line_top = d.dimensions.content.y();
    let line_bottom = line_top + d.dimensions.content.height();
    let top = find(&dom, &root, "top").unwrap().dimensions.margin_box();
    let bot = find(&dom, &root, "bot").unwrap().dimensions.margin_box();
    let mid = find(&dom, &root, "mid").unwrap().dimensions.margin_box();
    let big = find(&dom, &root, "big").unwrap().dimensions.margin_box();
    assert!((top.y() - line_top).abs() < 0.6, "top-aligned at the line top");
    assert!((bot.bottom() - line_bottom).abs() < 0.6, "bottom-aligned at the line bottom");
    // Middle: centred half an x-height (about a quarter em) above the baseline, which is
    // the big image's bottom.
    let centre = mid.y() + mid.height() * 0.5;
    assert!(centre < big.bottom() - 2.0 && centre > big.bottom() - 6.0, "middle centred above the baseline: {mid:?} vs {big:?}");
}

#[test]
fn sub_and_super_move_off_the_baseline() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="font-size:16px; line-height:30px">
        <span id=n>a</span><span id=sub style="vertical-align:sub">b</span><span id=sup style="vertical-align:super">c</span></div>"#,
    );
    let n = text_run_baseline(find(&dom, &root, "n").unwrap()).unwrap();
    let sub = text_run_baseline(find(&dom, &root, "sub").unwrap()).unwrap();
    let sup = text_run_baseline(find(&dom, &root, "sup").unwrap()).unwrap();
    assert!(sub > n + 1.0, "sub is lowered: {sub} vs {n}");
    assert!(sup < n - 1.0, "super is raised: {sup} vs {n}");
}

#[test]
fn an_inline_block_aligns_by_its_last_line() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="font-size:16px; line-height:20px">
        <span id=t>out</span><span id=ib style="display:inline-block">one<br><span id=last>two</span></span></div>"#,
    );
    let outer = text_run_baseline(find(&dom, &root, "t").unwrap()).unwrap();
    let last = text_run_baseline(find(&dom, &root, "last").unwrap()).unwrap();
    assert!((outer - last).abs() < 0.6, "the line's text shares the inline-block's last baseline: {outer} vs {last}");
}

#[test]
fn explicit_zero_line_height_is_not_normal() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=d style="line-height:0"><img width=40 height=1 style="vertical-align:top"></div>"#,
    );
    let d = find(&dom, &root, "d").unwrap();
    assert!(d.dimensions.content.height() <= 1.01, "the strut has no height: {}", d.dimensions.content.height());
}

#[test]
fn a_zero_line_height_break_keeps_the_strut_in_standards_mode() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div style="font-size:20px; line-height:20px"><br style="line-height:0"><span id=x>X</span></div>"#,
    );
    let x = find(&dom, &root, "x").unwrap();
    let y = x.text_runs.first().or_else(|| x.children.iter().find_map(|c| c.text_runs.first())).unwrap().rect.y();
    assert!((y - 20.0).abs() < 0.6, "the second line starts one strut down: {y}");
}

#[test]
fn baseline_shift_center_centres_in_the_line() {
    let (dom, root) = layout(
        r#"<!DOCTYPE html><body style="margin:0"><div id=d style="font-size:16px; line-height:20px">
        x<img width=10 height=80><img id=c width=10 height=20 style="baseline-shift:center"></div>"#,
    );
    let d = find(&dom, &root, "d").unwrap();
    let c = find(&dom, &root, "c").unwrap().dimensions.margin_box();
    let mid_line = d.dimensions.content.y() + d.dimensions.content.height() * 0.5;
    assert!((c.y() + c.height() * 0.5 - mid_line).abs() < 0.6, "centred: {c:?} in line middle {mid_line}");
}
