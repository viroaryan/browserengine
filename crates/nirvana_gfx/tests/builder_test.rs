use nirvana_core::color::Rgba;
use nirvana_core::geometry::Size;
use nirvana_gfx::builder::build_display_list;
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_html::parse_html;
use nirvana_layout::layout::layout_document;
use nirvana_style::compute::compute_styles;

#[test]
fn test_build_display_list_painting_order() {
    let html = r#"
        <div style="background-color: #ff0000; border: 2px; padding: 10px;">
            <p style="background-color: #00ff00;">Text content</p>
        </div>
    "#;
    let dom = parse_html(html);
    let style_tree = compute_styles(&dom, &[]);
    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();

    let display_list = build_display_list(&layout_root, &style_tree, &dom);

    // Filter commands by color
    let red = Rgba::new(255, 0, 0, 255);
    let green = Rgba::new(0, 255, 0, 255);

    // Parent background must precede child background in the display list
    let red_idx = display_list
        .commands
        .iter()
        .position(|cmd| matches!(cmd, DisplayCommand::SolidColor { color, .. } if color == &red))
        .expect("parent red background emitted");

    let green_idx = display_list
        .commands
        .iter()
        .position(|cmd| matches!(cmd, DisplayCommand::SolidColor { color, .. } if color == &green))
        .expect("child green background emitted");

    assert!(
        red_idx < green_idx,
        "Parent background must be painted before child background"
    );

    // Text content must be emitted
    assert!(display_list.commands.iter().any(|cmd| {
        matches!(cmd, DisplayCommand::Text { text, .. } if text.contains("Text content"))
    }));
}

#[test]
fn test_text_inherits_parent_computed_color() {
    let html = r#"<p style="color: #0000ff;">Blue Text</p>"#;
    let dom = parse_html(html);
    let style_tree = compute_styles(&dom, &[]);
    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();

    let display_list = build_display_list(&layout_root, &style_tree, &dom);

    let blue = Rgba::new(0, 0, 255, 255);
    let has_blue_text = display_list.commands.iter().any(|cmd| {
        matches!(cmd, DisplayCommand::Text { text, color, .. } if text == "Blue Text" && color == &blue)
    });
    assert!(has_blue_text, "Text node must inherit parent computed color");
}

#[test]
fn test_background_covers_border_box() {
    let html = r#"<div style="background-color: #ff0000; width: 100px; height: 100px; padding: 10px; border: 5px solid;"></div>"#;
    let dom = parse_html(html);
    let style_tree = compute_styles(&dom, &[]);
    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();

    let display_list = build_display_list(&layout_root, &style_tree, &dom);

    let red = Rgba::new(255, 0, 0, 255);
    let bg_cmd = display_list
        .commands
        .iter()
        .find(|cmd| matches!(cmd, DisplayCommand::SolidColor { color, .. } if color == &red))
        .expect("red background command");

    if let DisplayCommand::SolidColor { rect, .. } = bg_cmd {
        // border-box width = 100 (content) + 20 (padding) + 10 (border) = 130
        // border-box height = 100 (content) + 20 (padding) + 10 (border) = 130
        assert_eq!(rect.width(), 130.0);
        assert_eq!(rect.height(), 130.0);
    }
}

#[test]
fn test_placeholder_opacity_zero_hides_placeholder_text() {
    let html = r#"
        <input id="hidden_ph" placeholder="hidden@example.com">
        <input id="colored_ph" placeholder="visible@example.com">
    "#;
    let css = r#"
        #hidden_ph::placeholder { opacity: 0; }
        #colored_ph::placeholder { color: #123456; }
    "#;
    let dom = parse_html(html);
    let sheet = nirvana_css::parser::parse_css(css);
    let style_tree = compute_styles(&dom, &[&sheet]);
    let layout_root = layout_document(&dom, &style_tree, Size::new(800.0, 600.0)).unwrap();
    let display_list = build_display_list(&layout_root, &style_tree, &dom);

    assert!(
        !display_list.commands.iter().any(|cmd| {
            matches!(cmd, DisplayCommand::Text { text, .. } if text == "hidden@example.com")
        }),
        "::placeholder with opacity: 0 must not emit placeholder text"
    );
    assert!(
        display_list.commands.iter().any(|cmd| {
            matches!(cmd, DisplayCommand::Text { text, color, .. }
                if text == "visible@example.com" && *color == Rgba::new(0x12, 0x34, 0x56, 255))
        }),
        "::placeholder color must apply to rendered placeholder text"
    );
}
