use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

#[test]
fn sticky_top_header_stays_pinned_while_scrolling_within_parent() {
    let dom = parse_html(
        r#"<html><body style="margin:0; background:#ffffff;">
          <div style="height:1200px;">
            <header style="position:sticky; top:0; height:40px; background:#fe4101;"></header>
            <div style="height:1000px; background:#ffffff;"></div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(200.0, 200.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);

    // At scroll_y = 0, header is orange at y=20
    let mut c0 = Canvas::new(200, 200);
    c0.clear_with_color(Rgba::WHITE);
    c0.render_display_list_with_offset(&list, 0.0, 0.0);
    assert_eq!(c0.pixel_at(50, 20), Rgba::new(0xFE, 0x41, 0x01, 255));

    // At scroll_y = 400 (base_y = -400), sticky header MUST STILL be pinned at y=20!
    let mut c400 = Canvas::new(200, 200);
    c400.clear_with_color(Rgba::WHITE);
    c400.render_display_list_with_offset(&list, 0.0, -400.0);
    assert_eq!(
        c400.pixel_at(50, 20),
        Rgba::new(0xFE, 0x41, 0x01, 255),
        "sticky top:0 header must stay pinned at viewport top when scrolled to y=400"
    );
}
