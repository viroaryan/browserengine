#![no_main]
use libfuzzer_sys::fuzz_target;

// SVG from a page or an <img>: the whole-document decoder and rasterizer, then the path
// and transform parsers and the path flattener on the input as an attribute value.
fuzz_target!(|data: &[u8]| {
    use nirvana_gfx::paint_controls_svg::{Transform2D, flatten_svg_path, parse_svg_path_data};
    if data.len() > 65_536 {
        return;
    }
    let _ = nirvana_gfx::svg::decode_svg(data);
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let transform = Transform2D::parse_svg_transform(text).unwrap_or(Transform2D::IDENTITY);
    if let Ok(cmds) = parse_svg_path_data(text) {
        let _ = flatten_svg_path(&cmds, &transform, 0.25);
    }
});
