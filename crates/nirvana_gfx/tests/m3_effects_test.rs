use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_css::parser::parse_css;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::canvas::Canvas;
use nirvana_html::parse_html;
use nirvana_layout::layout_document;
use nirvana_style::compute::compute_styles;

#[test]
fn overflow_hidden_with_border_radius_clips_child_corners() {
    let dom = parse_html(
        r#"<html><body style="margin:0; background:#ffffff;">
          <div style="width:100px; height:100px; border-radius:40px; overflow:hidden; background:#ffffff;">
            <div style="width:100px; height:100px; background:#ff0000;"></div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(120.0, 120.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);

    let mut canvas = Canvas::new(120, 120);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);

    // Center must be red, but outer corner (2, 2) must be clipped away -> stays white!
    assert_eq!(canvas.pixel_at(50, 50), Rgba::new(255, 0, 0, 255));
    assert_eq!(canvas.pixel_at(2, 2), Rgba::WHITE);
}

#[test]
fn backdrop_filter_blur_smooths_sharp_edge_behind_translucent_header() {
    let dom = parse_html(
        r#"<html><body style="margin:0; background:#ffffff;">
          <div style="position:relative; width:120px; height:120px;">
            <div style="width:60px; height:120px; background:#000000;"></div>
            <div style="position:absolute; top:0; left:0; width:120px; height:60px; background:rgba(255,255,255,0.2); backdrop-filter:blur(8px);"></div>
          </div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(120.0, 120.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);

    let mut canvas = Canvas::new(120, 120);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);

    // At the black/white boundary x=59, y=30 behind blur(8px), pixel must be blended gray (not pure 0 or 255)
    let edge = canvas.pixel_at(59, 30);
    assert!(
        edge.r > 60 && edge.r < 220,
        "expected frosted-glass blurred transition at edge, got {:?}",
        edge
    );
}

#[test]
fn css_transform_translate_shifts_painted_box() {
    let dom = parse_html(
        r#"<html><body style="margin:0; background:#ffffff;">
          <div style="width:30px; height:30px; background:#0000ff; transform: translate(50px, 40px);"></div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(120.0, 120.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);

    let mut canvas = Canvas::new(120, 120);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);

    assert_eq!(canvas.pixel_at(10, 10), Rgba::WHITE);
    assert_eq!(canvas.pixel_at(65, 55), Rgba::new(0, 0, 255, 255));
}

#[test]
fn tiled_radial_gradient_renders_repeating_dot_grid() {
    let dom = parse_html(
        r#"<html><body style="margin:0; background:#ffffff;">
          <div style="width:100px; height:100px; background-image: radial-gradient(#000000 0%, #ffffff 60%); background-size: 20px 20px; background-repeat: repeat;"></div>
        </body></html>"#,
    );
    let sheet = parse_css("");
    let styles = compute_styles(&dom, &[&sheet]);
    let root = layout_document(&dom, &styles, Size::new(100.0, 100.0)).unwrap();
    let list = build_display_list(&root, &styles, &dom);

    let mut canvas = Canvas::new(100, 100);
    canvas.clear_with_color(Rgba::WHITE);
    canvas.render_display_list(&list);

    // Centers of tile (0,0) -> (10,10) and tile (2,2) -> (50,50) must both be dark dots; tile corner (0,0) is light
    assert!(canvas.pixel_at(10, 10).r < 60, "tile(0,0) center {:?}", canvas.pixel_at(10, 10));
    assert!(canvas.pixel_at(50, 50).r < 60, "tile(2,2) center {:?}", canvas.pixel_at(50, 50));
    assert!(canvas.pixel_at(0, 0).r > 200, "tile corner {:?}", canvas.pixel_at(0, 0));
}

#[test]
fn font_face_at_rule_parses_family_weight_style_and_urls() {
    let sheet = parse_css(
        r#"
        @font-face {
            font-family: "Inter";
            font-weight: 700;
            font-style: italic;
            src: url("/fonts/inter-bold-italic.ttf") format("truetype");
        }
        "#,
    );
    assert_eq!(sheet.font_faces.len(), 1);
    let ff = &sheet.font_faces[0];
    assert_eq!(ff.family, "Inter");
    assert_eq!(ff.weight, 700);
    assert!(ff.italic);
    assert_eq!(ff.src_urls, vec!["/fonts/inter-bold-italic.ttf".to_string()]);
}
