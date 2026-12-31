#![no_main]
use libfuzzer_sys::fuzz_target;

// A whole page through the pipeline: HTML and CSS (split at the first NUL byte) parsed,
// styled, laid out, turned into a display list and painted on a small canvas.
fuzz_target!(|data: &[u8]| {
    if data.len() > 16_384 {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else { return };
    let (html, css) = text.split_once('\0').unwrap_or((text, ""));
    let (dom, _truncated) = nirvana_html::parse_html_with_limit(html, 2_000);
    let sheet = nirvana_css::parser::parse_css(css);
    let styles = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    let viewport = nirvana_core::geometry::Size::new(360.0, 640.0);
    let Some(root) = nirvana_layout::layout_document(&dom, &styles, viewport) else { return };
    let list = nirvana_gfx::builder::build_display_list(&root, &styles, &dom);
    let mut canvas = nirvana_gfx::canvas::Canvas::new(180, 320);
    canvas.render_display_list(&list);
});
