//! The window's `load` event fires after the page's first layout, as in browsers, so
//! `load` handlers that measure or scroll the page see real geometry.

use nirvana_engine::engine::NirvanaEngine;

fn page(script: &str) -> String {
    format!(
        r#"<!DOCTYPE html><style>html {{ min-height: 100%; padding-bottom: 100px }} body {{ margin: 0 }} #box {{ width: 100px; height: 100px }}</style><div id="box"></div><script>window.__log = []; {script}</script>"#
    )
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).expect("script runs")
}

#[test]
fn load_handlers_see_the_laid_out_page() {
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(
        &page("addEventListener('load', function () { var s = document.scrollingElement; __log.push(s.scrollHeight + 'x' + s.clientHeight, document.getElementById('box').offsetHeight); });"),
        None,
    );
    e.render();
    assert_eq!(js(&mut e, "__log.join(' ')"), "700x600 100");
}

#[test]
fn a_load_handler_can_scroll_the_page() {
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(
        &page("addEventListener('load', function () { var s = document.scrollingElement; s.scrollTop = (s.scrollHeight - s.clientHeight) / 2; });"),
        None,
    );
    e.render();
    assert_eq!(js(&mut e, "String(scrollY)"), "50");
}

#[test]
fn ready_states_follow_the_lifecycle_and_load_fires_once() {
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(
        &page(
            "__log.push(document.readyState);
             document.addEventListener('DOMContentLoaded', function () { __log.push('dcl:' + document.readyState); });
             addEventListener('load', function () { __log.push('load:' + document.readyState); });",
        ),
        None,
    );
    // Reading from the page before any frame was drawn still lays it out and fires load.
    assert_eq!(js(&mut e, "__log.join(' ')"), "loading dcl:interactive load:complete");
    e.render();
    e.render();
    e.step_timers(16);
    assert_eq!(js(&mut e, "__log.filter(function (x) { return x.indexOf('load:') === 0; }).length"), "1");
}

#[test]
fn a_load_handler_that_changes_the_page_is_drawn() {
    let mut e = NirvanaEngine::new(200, 200);
    e.load_html(
        &page("addEventListener('load', function () { document.getElementById('box').style.background = 'rgb(0, 128, 0)'; });"),
        None,
    );
    e.render();
    let px = e.pixels();
    let at = (50 * 200 + 50) * 4;
    assert_eq!(&px[at..at + 3], &[0, 128, 0], "the box is green on screen");
}
