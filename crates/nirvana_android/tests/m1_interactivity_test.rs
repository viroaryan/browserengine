use nirvana_engine::NirvanaEngine;

#[test]
fn clicking_same_page_hash_anchor_scrolls_without_reloading() {
    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(
        r##"<!doctype html>
        <html><body style="margin:0">
          <a id="jump" href="#how" style="display:block; height:40px;">See how it works</a>
          <div style="height:1200px;">Spacer</div>
          <section id="how" style="height:800px;">How Section</section>
        </body></html>"##,
        None,
    );
    engine.render();

    assert_eq!(engine.scroll_offset().1, 0.0);
    let hit = engine.handle_click(50.0, 20.0).expect("anchor hit");
    assert_eq!(hit.href, None, "same-page #how jump must be handled internally without reload");
    assert!(
        engine.scroll_offset().1 >= 1200.0,
        "expected scroll_y to jump near #how section, got {}",
        engine.scroll_offset().1
    );
}

#[test]
fn clicking_inline_onclick_and_dcl_button_mutates_dom() {
    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(
        r#"<!doctype html>
        <html><body style="margin:0">
          <button id="menu" style="display:block; width:120px; height:44px;">Menu</button>
          <div id="status">closed</div>
          <script>
            document.addEventListener('DOMContentLoaded', function() {
              document.getElementById('menu').addEventListener('click', function() {
                document.getElementById('status').textContent = 'open';
              });
            });
          </script>
        </body></html>"#,
        Some("https://example.com/"),
    );
    engine.render();

    let _ = engine.handle_click(40.0, 20.0);
    let status = engine
        .evaluate_js("document.getElementById('status').textContent")
        .unwrap();
    assert_eq!(status, "open");
}

#[test]
fn clicking_form_submit_button_serializes_typed_input_into_get_url() {
    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(
        r#"<!doctype html>
        <html><body style="margin:0">
          <form action="https://example.com/search" method="get">
            <input id="q" name="q" type="text" value="" style="display:block; width:200px; height:36px;" />
            <button id="go" type="submit" style="display:block; width:120px; height:40px;">Search</button>
          </form>
        </body></html>"#,
        None,
    );
    engine.render();

    // Focus input & type query
    let _ = engine.handle_click(40.0, 18.0);
    engine.insert_text("rust browser");

    // Click submit button below input
    let hit = engine.handle_click(40.0, 56.0).expect("submit button hit");
    assert_eq!(
        hit.href.as_deref(),
        Some("https://example.com/search?q=rust+browser")
    );
}

#[test]
fn clicking_button_with_js_location_href_returns_resolved_nav_url() {
    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(
        r#"<!doctype html>
        <html><body style="margin:0">
          <button id="admin" onclick="window.location.href = 'https://www.arivna.com/admin';" style="display:block; width:120px; height:44px;">Admin</button>
        </body></html>"#,
        None,
    );
    engine.render();

    let hit = engine.handle_click(40.0, 20.0).expect("admin button hit");
    assert_eq!(hit.href.as_deref(), Some("https://www.arivna.com/admin"));
}
