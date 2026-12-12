use nirvana_gfx::decode_image;

#[test]
fn test_decode_svg_shapes_and_paths() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <rect x="4" y="4" width="56" height="56" rx="8" fill="#1f883d"/>
        <circle cx="32" cy="32" r="16" fill="#ffffff"/>
        <path d="M24 32 L30 38 L42 26" stroke="#1f883d" stroke-width="4" fill="none"/>
    </svg>"##;
    let decoded = decode_image(svg).expect("SVG should decode cleanly");
    assert_eq!(decoded.width, 64);
    assert_eq!(decoded.height, 64);
    assert!(decoded.rgba_pixels.iter().any(|&b| b > 0));
}

fn px(img: &nirvana_gfx::image::DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    [img.rgba_pixels[i], img.rgba_pixels[i + 1], img.rgba_pixels[i + 2], img.rgba_pixels[i + 3]]
}

fn near(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 3)
}

#[test]
fn style_attribute_fill_is_applied() {
    // Inkscape writes every paint into `style`; ignoring it painted logos black.
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <rect width="64" height="64" style="fill:#0f80cc;stroke:none"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 32, 32), [0x0f, 0x80, 0xcc, 255]), "{:?}", px(&img, 32, 32));
}

#[test]
fn style_attribute_beats_presentation_attribute() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <rect width="64" height="64" fill="red" style="fill: rgb(0, 128, 0)"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 10, 10), [0, 128, 0, 255]));
}

#[test]
fn style_element_class_rules_apply() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <style>.a { fill: navy } #b{fill:#ff0000}</style>
        <rect class="a" width="32" height="64"/>
        <rect id="b" class="a" x="32" width="32" height="64"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 10, 32), [0, 0, 128, 255]));
    assert!(near(px(&img, 50, 32), [255, 0, 0, 255]), "id beats class");
}

#[test]
fn mm_units_size_the_image() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="25.4mm" height="12.7mm" viewBox="0 0 2 1">
        <rect width="2" height="1" fill="black"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert_eq!((img.width, img.height), (96, 48));
}

#[test]
fn linear_gradient_interpolates() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="10">
        <defs><linearGradient id="g"><stop offset="0" style="stop-color:#000000"/>
        <stop offset="1" stop-color="#ffffff"/></linearGradient></defs>
        <rect width="100" height="10" fill="url(#g)"/></svg>"##;
    let img = decode_image(svg).unwrap();
    let left = px(&img, 2, 5)[0];
    let mid = px(&img, 50, 5)[0];
    let right = px(&img, 97, 5)[0];
    assert!(left < 30 && right > 225, "{left} {right}");
    assert!((100..160).contains(&mid), "{mid}");
}

#[test]
fn gradient_href_template_supplies_stops() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="10">
        <defs><linearGradient id="stops"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="red"/></linearGradient>
        <linearGradient id="g" xlink:href="#stops" x1="0" y1="0" x2="100" y2="0" gradientUnits="userSpaceOnUse"/></defs>
        <rect width="100" height="10" style="fill:url(#g)"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 50, 5), [255, 0, 0, 255]));
}

#[test]
fn clip_path_limits_painting() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <defs><clipPath id="c"><rect width="32" height="64"/></clipPath></defs>
        <g clip-path="url(#c)"><rect width="64" height="64" fill="blue"/></g></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 10, 32), [0, 0, 255, 255]));
    assert_eq!(px(&img, 50, 32)[3], 0, "outside the clip stays transparent");
}

#[test]
fn use_references_symbol() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <symbol id="s" viewBox="0 0 10 10"><rect width="10" height="10" fill="lime"/></symbol>
        <use href="#s" x="32" width="32" height="32"/></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(near(px(&img, 48, 16), [0, 255, 0, 255]));
    assert_eq!(px(&img, 10, 10)[3], 0);
    assert_eq!(px(&img, 48, 48)[3], 0);
}

#[test]
fn display_none_hides_subtree() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <g style="display:none"><rect width="64" height="64" fill="black"/></g></svg>"##;
    let img = decode_image(svg).unwrap();
    assert!(img.rgba_pixels.iter().all(|&b| b == 0));
}

#[test]
fn rasterize_svg_dom_resolves_external_symbol_sprite() {
    let html = r##"<html><body>
      <svg style="display:none"><defs><symbol id="ext-box" viewBox="0 0 10 10"><rect width="10" height="10" fill="#00ff00"/></symbol></defs></svg>
      <svg id="icon" width="32" height="32"><use href="#ext-box" width="32" height="32"/></svg>
    </body></html>"##;
    let dom = nirvana_html::parse_html(html);
    let mut stack = vec![dom.root_id()];
    let mut icon_id = None;
    while let Some(id) = stack.pop() {
        if dom.get_attribute(id, "id") == Some("icon") {
            icon_id = Some(id);
            break;
        }
        for c in dom.children(id) {
            stack.push(c);
        }
    }
    let img = nirvana_gfx::svg::rasterize_svg_dom(
        &dom,
        icon_id.unwrap(),
        32.0,
        32.0,
        nirvana_core::color::Rgba::new(0, 0, 0, 255),
    )
    .expect("external symbol SVG should rasterize");
    assert!(near(px(&img, img.width / 2, img.height / 2), [0, 255, 0, 255]));
}

#[test]
fn rasterize_svg_dom_styled_applies_resolved_stop_color() {
    let html = r#"<html><body>
        <svg id="gsvg" width="20" height="20" viewBox="0 0 20 20">
            <defs>
                <linearGradient id="gr" x1="0" y1="0" x2="0" y2="1">
                    <stop id="s0" offset="0" stop-color="var(--tint)"/>
                    <stop id="s1" offset="1" stop-color="var(--tint)"/>
                </linearGradient>
            </defs>
            <rect width="20" height="20" fill="url(#gr)"/>
        </svg>
    </body></html>"#;
    let dom = nirvana_html::parse_html(html);
    let svg_id = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("gsvg")).unwrap();
    let s0_id = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("s0")).unwrap();
    let s1_id = dom.nodes().find(|&id| dom.get_attribute(id, "id") == Some("s1")).unwrap();
    let img = nirvana_gfx::svg::rasterize_svg_dom_styled(
        &dom,
        svg_id,
        20.0,
        20.0,
        nirvana_core::color::Rgba::new(0, 0, 0, 255),
        &|nid| {
            if nid == s0_id || nid == s1_id {
                (None, None, Some("rgba(0,128,255,1)".to_string()))
            } else {
                (None, None, None)
            }
        },
    )
    .expect("styled gradient SVG should rasterize");
    assert!(near(px(&img, img.width / 2, img.height / 2), [0, 128, 255, 255]));
}

#[test]
fn svg_image_paints_root_background() {
    // `<img src="x.svg">` shows the root element's CSS background, as browsers do.
    let svg = br##"<svg style="background: green" xmlns="http://www.w3.org/2000/svg" width="100" height="100"></svg>"##;
    let img = decode_image(svg).unwrap();
    assert_eq!((img.width, img.height), (100, 100));
    assert!(near(px(&img, 50, 50), [0, 128, 0, 255]));
}

#[test]
fn svg_image_with_one_side_and_no_viewbox_uses_default_object_size() {
    let w_only = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100"></svg>"##;
    let img = decode_image(w_only).unwrap();
    assert_eq!((img.width, img.height), (100, 150));
    let h_only = br##"<svg xmlns="http://www.w3.org/2000/svg" height="100"></svg>"##;
    let img = decode_image(h_only).unwrap();
    assert_eq!((img.width, img.height), (300, 100));
}
