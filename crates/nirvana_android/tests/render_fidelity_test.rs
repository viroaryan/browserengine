//! Pixel-level rendering fidelity tests: colour syntax, typography, generated content,
//! backgrounds and clipping must all be observable in the framebuffer.

use nirvana_core::color::Rgba;
use nirvana_engine::engine::NirvanaEngine;
use nirvana_gfx::display_list::DisplayCommand;

fn engine_with(html: &str) -> NirvanaEngine {
    let mut engine = NirvanaEngine::new(400, 300);
    engine.set_scale_factor(1.0);
    engine.load_html(html, None);
    engine.render();
    engine
}

fn pixel_at(engine: &NirvanaEngine, x: u32, y: u32) -> Rgba {
    let px = engine.pixels();
    let idx = ((y * engine.dimensions().0 + x) * 4) as usize;
    Rgba::new(px[idx], px[idx + 1], px[idx + 2], px[idx + 3])
}

fn close(a: u8, b: u8, tolerance: u8) -> bool {
    a.abs_diff(b) <= tolerance
}

fn assert_pixel(engine: &NirvanaEngine, x: u32, y: u32, expected: Rgba, what: &str) {
    let got = pixel_at(engine, x, y);
    assert!(
        close(got.r, expected.r, 6) && close(got.g, expected.g, 6) && close(got.b, expected.b, 6),
        "{what}: expected {:?} at ({x},{y}), got {got:?}",
        expected
    );
}

fn dark_pixels(engine: &NirvanaEngine) -> usize {
    engine
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|c| c[0] < 128 && c[3] > 0)
        .count()
}

#[test]
fn hex_and_named_colours_paint_exactly() {
    let engine = engine_with(
        r#"<body style="margin:0"><div style="background-color:#ff0000;height:60px"></div>
        <div style="background-color:rebeccapurple;height:60px"></div></body>"#,
    );
    assert_pixel(&engine, 10, 10, Rgba::rgb(255, 0, 0), "hex red background");
    assert_pixel(&engine, 10, 80, Rgba::rgb(102, 51, 153), "named rebeccapurple");
}

#[test]
fn modern_colour_syntaxes_are_supported() {
    let engine = engine_with(
        r#"<body style="margin:0">
        <div style="background-color:hsl(120 100% 50%);height:50px"></div>
        <div style="background-color:hwb(240 0% 0%);height:50px"></div>
        <div style="background-color:oklch(0.62 0.26 29);height:50px"></div>
        <div style="background-color:lab(50 80 70);height:50px"></div>
        </body>"#,
    );
    assert_pixel(&engine, 10, 10, Rgba::rgb(0, 255, 0), "hsl green");
    assert_pixel(&engine, 10, 60, Rgba::rgb(0, 0, 255), "hwb blue");
    let oklch = pixel_at(&engine, 10, 110);
    assert!(oklch.r > 150 && oklch.g < 120, "oklch red-ish, got {oklch:?}");
    let lab = pixel_at(&engine, 10, 160);
    assert!(lab.r > 120 && lab.g < 140, "lab warm colour, got {lab:?}");
}

#[test]
fn rgb_alpha_and_current_color_work() {
    let engine = engine_with(
        r#"<body style="margin:0;color:#0000ff">
        <div style="background-color:currentColor;height:40px"></div>
        <div style="background-color:rgb(0 0 0 / 50%);height:40px"></div>
        </body>"#,
    );
    assert_pixel(&engine, 10, 10, Rgba::rgb(0, 0, 255), "currentColor background");
    let half = pixel_at(&engine, 10, 50);
    assert!(half.r < 160 && half.r > 90, "50% alpha over white, got {half:?}");
}

#[test]
fn body_background_reaches_the_canvas_edge() {
    let engine = engine_with(r#"<body style="background-color:#123456"><p>x</p></body>"#);
    assert_pixel(&engine, 395, 295, Rgba::rgb(0x12, 0x34, 0x56), "canvas edge");
}

#[test]
fn gradients_are_painted_left_to_right() {
    let engine = engine_with(
        r#"<body style="margin:0"><div style="background-image:linear-gradient(to right,#ff0000,#0000ff);height:80px"></div></body>"#,
    );
    let left = pixel_at(&engine, 4, 40);
    let right = pixel_at(&engine, 396, 40);
    assert!(left.r > right.r, "left side must be redder: {left:?} vs {right:?}");
    assert!(right.b > left.b, "right side must be bluer: {left:?} vs {right:?}");
}

#[test]
fn bold_text_renders_heavier_than_regular() {
    let regular = engine_with(
        r#"<body style="margin:0;font:16px sans-serif"><p style="font-weight:400">Nirvana engine weight test</p></body>"#,
    );
    let bold = engine_with(
        r#"<body style="margin:0;font:16px sans-serif"><p style="font-weight:700">Nirvana engine weight test</p></body>"#,
    );
    let (r, b) = (dark_pixels(&regular), dark_pixels(&bold));
    assert!(r > 0, "regular text must paint ink");
    assert!(
        b as f32 > r as f32 * 1.08,
        "bold text must be visibly heavier: regular={r} bold={b}"
    );
}

#[test]
fn font_family_serif_differs_from_sans_serif() {
    let sans = engine_with(
        r#"<body style="margin:0;font:20px sans-serif">Handgloves 12345</body>"#,
    );
    let serif = engine_with(
        r#"<body style="margin:0;font:20px serif">Handgloves 12345</body>"#,
    );
    assert_ne!(
        sans.pixels().to_vec(),
        serif.pixels().to_vec(),
        "serif and sans-serif must not rasterize identically"
    );
}

#[test]
fn generated_content_and_list_markers_paint() {
    let engine = engine_with(
        r#"<body style="margin:0"><div class="tag">Label</div>
        <ul><li>first</li><li>second</li></ul>
        <style>.tag::before { content: "★ " }</style></body>"#,
    );
    let texts: Vec<String> = engine
        .display_list()
        .map(|list| {
            list.commands
                .iter()
                .filter_map(|c| match c {
                    DisplayCommand::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    assert!(
        texts.iter().any(|t| t.contains('★')),
        "::before content must be painted, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.trim() == "•"),
        "list marker must be painted, got {texts:?}"
    );
    // Ordered list markers increment.
    let ordered = engine_with(r#"<body style="margin:0"><ol><li>a</li><li>b</li></ol></body>"#);
    let markers: Vec<String> = ordered
        .display_list()
        .map(|list| {
            list.commands
                .iter()
                .filter_map(|c| match c {
                    // A decimal marker is the number, its suffix and a space ("1. ").
                    DisplayCommand::Text { text, .. } if text.trim_end().ends_with('.') => Some(text.trim_end().to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(markers, vec!["1.".to_string(), "2.".to_string()]);
}

#[test]
fn text_transform_and_letter_spacing_change_output() {
    let plain = engine_with(r#"<body style="margin:0;font-size:20px">abc def</body>"#);
    let upper = engine_with(
        r#"<body style="margin:0;font-size:20px;text-transform:uppercase">abc def</body>"#,
    );
    assert_ne!(plain.pixels().to_vec(), upper.pixels().to_vec());

    let spaced = engine_with(
        r#"<body style="margin:0;font-size:20px;letter-spacing:4px">abc def</body>"#,
    );
    assert_ne!(plain.pixels().to_vec(), spaced.pixels().to_vec());
}

#[test]
fn overflow_hidden_clips_children() {
    let engine = engine_with(
        r#"<body style="margin:0"><div style="overflow:hidden;height:40px;background:#fff">
        <div style="background:#ff0000;height:200px"></div></div>
        <div style="background:#00ff00;height:40px"></div></body>"#,
    );
    // Inside clipped box: red.
    assert_pixel(&engine, 10, 10, Rgba::rgb(255, 0, 0), "top of overflowing child");
    // Below the 40px clip the following sibling shows through instead of the red child.
    let below = pixel_at(&engine, 10, 50);
    assert!(below.g > 180 && below.r < 90, "green sibling below clip, got {below:?}");
}

#[test]
fn white_space_pre_preserves_spaces() {
    let spaces = engine_with(
        r#"<body style="margin:0;font:16px monospace"><pre>a    b</pre></body>"#,
    );
    assert!(dark_pixels(&spaces) > 0, "pre text must paint");
    let width_of = |html: &str| -> f32 {
        let engine = engine_with(html);
        let mut max_right = 0.0f32;
        fn walk(b: &nirvana_layout::box_type::LayoutBox, max_right: &mut f32) {
            for run in &b.text_runs {
                *max_right = max_right.max(run.rect.right());
            }
            for c in &b.children {
                walk(c, max_right);
            }
        }
        if let Some(root) = engine.layout_root() {
            walk(root, &mut max_right);
        }
        max_right
    };
    let wide = width_of(r#"<body style="margin:0;font:16px monospace"><pre>a    b</pre></body>"#);
    let narrow = width_of(r#"<body style="margin:0;font:16px monospace"><div>a    b</div></body>"#);
    assert!(wide > narrow, "preserved spaces must be wider: {wide} vs {narrow}");
}

#[test]
fn box_shadow_paints_outside_the_border_box() {
    let engine = engine_with(
        r#"<body style="margin:0;background:#ffffff">
        <div style="background:#ff0000;height:40px;box-shadow:0 0 10px rgba(0,0,0,0.8)"></div>
        </body>"#,
    );
    // Just below the element the shadow must darken the white canvas.
    let below = pixel_at(&engine, 200, 48);
    assert!(below.r < 250 && below.g < 250, "shadow under box, got {below:?}");
}

#[test]
fn box_shadow_layers_render_like_a_browser() {
    let engine = engine_with(
        r#"<body style="margin:0;background:#ffffff">
        <div style="position:absolute;left:40px;top:40px;width:100px;height:60px;background:#ffffff;
                    box-shadow:0 0 0 4px #0000ff, 0 20px 10px -5px rgba(255,0,0,1)"></div>
        <div style="position:absolute;left:220px;top:40px;width:100px;height:100px;background:#ffffff;
                    border:2px solid #000000;box-shadow:inset 0 0 12px #00aa00"></div>
        </body>"#,
    );
    // The 4px blue ring hugs the box crisply, on top of the red drop shadow.
    assert_pixel(&engine, 38, 70, Rgba::rgb(0, 0, 255), "ring on the left");
    assert_pixel(&engine, 90, 102, Rgba::rgb(0, 0, 255), "ring at the bottom");
    assert_pixel(&engine, 33, 70, Rgba::rgb(255, 255, 255), "nothing past the ring");
    // The red shadow is pushed 20px down and pulled in 5px by the negative spread.
    let below = pixel_at(&engine, 90, 112);
    assert!(below.r > 200 && below.g < 200, "red shadow under the box, got {below:?}");
    assert_pixel(&engine, 90, 30, Rgba::rgb(255, 255, 255), "no red shadow above");
    // The box itself still shows its own background.
    assert_pixel(&engine, 90, 70, Rgba::rgb(255, 255, 255), "box background");
    // Inset: green inside the edge of the padding box, clear in the middle, none outside.
    let edge = pixel_at(&engine, 224, 92);
    assert!(edge.g > edge.r + 40, "inset shadow at the inner edge, got {edge:?}");
    assert_pixel(&engine, 272, 92, Rgba::rgb(255, 255, 255), "inset centre");
    assert_pixel(&engine, 214, 92, Rgba::rgb(255, 255, 255), "no inset shadow outside");
}

#[test]
fn fixed_positioning_stays_anchored_while_scrolling() {
    let mut engine = NirvanaEngine::new(300, 300);
    engine.set_scale_factor(1.0);
    engine.load_html(
        r#"<body style="margin:0">
        <div style="position:fixed;top:0;left:0;width:300px;height:20px;background:#ff0000"></div>
        <div style="height:2000px;background:#00ff00"></div></body>"#,
        None,
    );
    engine.render();
    assert_pixel(&engine, 150, 10, Rgba::rgb(255, 0, 0), "fixed bar before scroll");
    engine.scroll_by(0.0, 500.0);
    assert_pixel(&engine, 150, 10, Rgba::rgb(255, 0, 0), "fixed bar after scroll");
}
