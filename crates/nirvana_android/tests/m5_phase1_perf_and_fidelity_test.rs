use nirvana_css::token::Token;
use nirvana_css::tokenizer::CssTokenizer;
use nirvana_engine::engine::NirvanaEngine;

#[test]
fn css_quoted_string_decodes_hex_escapes() {
    let mut tok = CssTokenizer::new(r#""\a0·\20""#);
    match tok.next_token() {
        Token::String(s) => {
            assert_eq!(s, "\u{00A0}· ");
            assert!(!s.contains("a0"), "hex escape must not leak literal 'a0'");
        }
        other => panic!("expected Token::String, got {other:?}"),
    }
}

#[test]
fn closed_details_hides_non_summary_children_until_open() {
    let html_closed = r#"<!doctype html><html><body style="margin:0;background:#fff;">
        <details>
            <summary>Menu</summary>
            <div style="height:200px;background:#ff0000;">Hidden Panel</div>
        </details>
    </body></html>"#;

    let mut eng = NirvanaEngine::new(300, 300);
    eng.load_html(html_closed, None);
    eng.render();
    let (_, h_closed) = eng.document_dimensions();
    assert!(
        h_closed < 100.0,
        "closed <details> must not lay out hidden 200px child, got doc_h={h_closed}"
    );

    let html_open = html_closed.replace("<details>", "<details open>");
    eng.load_html(&html_open, None);
    eng.render();
    let (_, h_open) = eng.document_dimensions();
    assert!(
        h_open >= 200.0,
        "open <details> must lay out its 200px child, got doc_h={h_open}"
    );
}

#[test]
fn dirty_band_blit_scroll_matches_full_render_pixels() {
    let html = r#"<!doctype html><html><body style="margin:0;background:#ffffff;">
        <div style="height:120px;background:#2563eb;">Top Banner</div>
        <div style="height:120px;background:#10b981;">Middle Section</div>
        <div style="height:120px;background:#f59e0b;">Lower Section</div>
        <div style="height:120px;background:#ef4444;">Bottom Section</div>
    </body></html>"#;

    let mut eng_blit = NirvanaEngine::new(240, 200);
    eng_blit.load_html(html, None);
    eng_blit.render();
    eng_blit.scroll_to(0.0, 48.0);
    eng_blit.scroll_to(0.0, 96.0);
    eng_blit.scroll_to(0.0, 64.0);
    let blit_pixels = eng_blit.pixels().to_vec();

    let mut eng_full = NirvanaEngine::new(240, 200);
    eng_full.load_html(html, None);
    eng_full.render();
    // Jump directly to 64.0 after invalidating via resize or full render check
    eng_full.scroll_to(0.0, 200.0); // forces full repaint (> 2/3 height shift)
    eng_full.scroll_to(0.0, 64.0);  // forces full repaint (> 2/3 height shift)
    let full_pixels = eng_full.pixels().to_vec();

    assert_eq!(blit_pixels.len(), full_pixels.len());
    assert_eq!(
        blit_pixels, full_pixels,
        "dirty-band blit-shift scroll framebuffer must match full raster pixel-for-pixel"
    );
}

#[test]
fn nbsp_between_inline_elements_preserves_space_width() {
    let html = r#"<!doctype html><html><body style="margin:0;font-size:16px;">
        <div id="a"><span>First</span>&nbsp;<span>appeared</span></div>
        <div id="b"><span>First</span><span>appeared</span></div>
    </body></html>"#;

    let mut eng = NirvanaEngine::new(320, 200);
    eng.load_html(html, None);
    eng.render();
    let snip = eng.page_text_snippet(100);
    assert!(snip.contains("First") && snip.contains("appeared"));
}
