//! SVG `<text>` draws its glyphs: chart labels, titles and `<tspan>` pieces in their own
//! paint, placed by `x`/`y`/`dy` and moved by `text-anchor`.

use nirvana_gfx::decode_image;
use nirvana_gfx::image::DecodedImage;

/// The columns (x ranges) holding pixels of colour `(r, g, b)`, as (min, max).
fn ink_span(img: &DecodedImage, rgb: [u8; 3]) -> Option<(u32, u32)> {
    let mut span: Option<(u32, u32)> = None;
    for y in 0..img.height {
        for x in 0..img.width {
            let i = ((y * img.width + x) * 4) as usize;
            let p = &img.rgba_pixels[i..i + 4];
            let near = p[3] > 100 && p[..3].iter().zip(rgb).all(|(a, b)| (*a as i32 - b as i32).abs() < 60);
            if near {
                span = Some(span.map_or((x, x), |(a, b)| (a.min(x), b.max(x))));
            }
        }
    }
    span
}

fn svg(body: &str) -> DecodedImage {
    let src = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60" viewBox="0 0 200 60">{body}</svg>"#);
    decode_image(src.as_bytes()).expect("svg decodes")
}

#[test]
fn text_draws_in_its_fill() {
    let img = svg(r#"<text x="10" y="40" font-size="24" fill="rgb(200,0,0)">Sales</text>"#);
    let (x0, x1) = ink_span(&img, [200, 0, 0]).expect("the text draws");
    assert!(x0 >= 9 * img.width / 200 && x1 > x0 + 20, "glyphs from x=10 on, got {x0}..{x1}");
}

#[test]
fn text_anchor_end_puts_the_text_before_x() {
    let img = svg(r#"<text x="190" y="40" font-size="24" text-anchor="end" fill="rgb(0,0,200)">1,000</text>"#);
    let (_, x1) = ink_span(&img, [0, 0, 200]).expect("the text draws");
    let scale = img.width as f32 / 200.0;
    assert!((x1 as f32) <= 191.0 * scale && (x1 as f32) > 180.0 * scale, "text ends at x=190, got {x1}");
}

#[test]
fn a_tspan_keeps_its_own_fill_and_follows_the_text_before_it() {
    let img = svg(r#"<text x="10" y="40" font-size="20" fill="rgb(0,0,200)">Year <tspan fill="rgb(200,0,0)">2026</tspan></text>"#);
    let (_, blue_end) = ink_span(&img, [0, 0, 200]).expect("blue text");
    let (red_start, _) = ink_span(&img, [200, 0, 0]).expect("red tspan");
    assert!(red_start > blue_end, "the tspan follows the text: blue ends {blue_end}, red starts {red_start}");
}

#[test]
fn hidden_text_draws_nothing() {
    let img = svg(r#"<text x="10" y="40" font-size="24" fill="rgb(200,0,0)" visibility="hidden">Sales</text>"#);
    assert!(ink_span(&img, [200, 0, 0]).is_none());
}
