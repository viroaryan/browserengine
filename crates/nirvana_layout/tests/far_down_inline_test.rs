//! Inline layout a billion pixels down a page, where an f32 has no room for a line's height.

fn layout(html: &str) {
    let dom = nirvana_html::parse_html(html);
    let sheet = nirvana_css::parser::parse_css("");
    let styles = nirvana_style::compute::compute_styles(&dom, &[&sheet]);
    nirvana_layout::layout::layout_document(&dom, &styles, nirvana_core::geometry::Size::new(412.0, 800.0)).unwrap();
}

#[test]
fn nested_inline_wrappers_far_down_the_page_agree_on_their_bounds() {
    // At y = 1e9 an 18px run ends where it starts. The fast path for a nested wrapper
    // skipped it, but the full walk still counted it, so the debug check that both give
    // the same box fired (seed 57761 of the pipeline stress test).
    layout(
        r#"<div style="height:1e9px"></div><dd style="letter-spacing: -100px;">Hello world<b style="white-space: nowrap;"><code>こんにちは<span>こんにちは</span></code></b></dd>"#,
    );
}
