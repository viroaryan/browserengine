//! `element.click()` runs the element's activation behaviour, as browsers do. It used to
//! fire the click event only, so `checkbox.click()`, `label.click()`, `summary.click()`,
//! `link.click()` and `submitButton.click()` did nothing.

use nirvana_engine::engine::NirvanaEngine;

fn page(body: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(&format!("<html><body style='margin:0'>{body}</body></html>"), None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap().trim_matches('"').to_string()
}

#[test]
fn checkbox_and_radio_toggle_with_events_and_a_cancelled_click_undoes_it() {
    let mut e = page(
        "<input id=c type=checkbox><input id=r1 type=radio name=g checked><input id=r2 type=radio name=g>\
         <input id=d type=checkbox disabled>",
    );
    let r = js(
        &mut e,
        "var c = document.getElementById('c'), log = [];\
         c.addEventListener('click', function () { log.push('click:' + c.checked); });\
         c.addEventListener('input', function () { log.push('input'); });\
         c.addEventListener('change', function () { log.push('change'); });\
         c.click(); log.join()",
    );
    assert_eq!(r, "click:true,input,change", "handlers see the new state, then input and change");
    let r = js(
        &mut e,
        "var c2 = document.getElementById('c'); var stop = function (ev) { ev.preventDefault(); };\
         c2.addEventListener('click', stop); c2.click(); c2.removeEventListener('click', stop); String(c2.checked)",
    );
    assert_eq!(r, "true", "a cancelled click puts the box back as it was");
    let r = js(
        &mut e,
        "var r1 = document.getElementById('r1'), r2 = document.getElementById('r2'); r2.click(); var a = r1.checked + ',' + r2.checked;\
         var stop = function (ev) { ev.preventDefault(); }; r1.addEventListener('click', stop); r1.click();\
         a + '|' + r1.checked + ',' + r2.checked",
    );
    assert_eq!(r, "false,true|false,true", "a cancelled radio click restores the group");
    assert_eq!(js(&mut e, "var n = 0, d = document.getElementById('d'); d.addEventListener('click', function () { n++; }); d.click(); n + ',' + d.checked"), "0,false");
}

#[test]
fn label_clicks_its_control_and_summary_toggles_details() {
    let mut e = page(
        "<label id=l1 for=a>A</label><input id=a type=checkbox>\
         <label id=l2><span id=inside>B</span><input id=b type=checkbox></label>\
         <details id=dt><summary id=s1>one</summary><summary id=s2>two</summary>body</details>",
    );
    let r = js(
        &mut e,
        "document.getElementById('l1').click(); document.getElementById('inside').click();\
         [document.getElementById('a').checked, document.getElementById('b').checked,\
          document.getElementById('l1').control.id, document.getElementById('l2').control.id].join()",
    );
    assert_eq!(r, "true,true,a,b");
    // Clicking the control inside its label toggles it once, not twice.
    assert_eq!(js(&mut e, "document.getElementById('b').click(); String(document.getElementById('b').checked)"), "false");
    let r = js(
        &mut e,
        "var dt = document.getElementById('dt'); document.getElementById('s1').click(); var a = dt.open;\
         document.getElementById('s2').click(); a + ',' + dt.open",
    );
    assert_eq!(r, "true,true", "only the first summary toggles");
}

#[test]
fn submit_reset_and_links() {
    let mut e = page(
        "<form id=f onsubmit='window.sub = (window.sub || 0) + 1; return false'><input id=t value=v>\
         <button id=go>Go</button><input id=rs type=reset><button id=plain type=button>x</button></form>\
         <p>x</p>",
    );
    let r = js(
        &mut e,
        "document.getElementById('go').click(); document.getElementById('plain').click();\
         var t = document.getElementById('t'); t.value = 'changed'; document.getElementById('rs').click();\
         [window.sub, t.value].join()",
    );
    assert_eq!(r, "1,v", "the submit button submits once, the reset button resets");
}

#[test]
fn a_link_click_navigates_and_a_fragment_link_stays_on_the_page() {
    let dir = std::env::temp_dir().join("nirvana_click_activation_test");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("links.html");
    std::fs::write(
        &path,
        "<!DOCTYPE html><html><body><a id=frag href='#part'>to part</a>\
         <a id=out href='https://example.com/next'><span id=inner>go</span></a>\
         <a id=dl href='https://example.com/file.zip' download>dl</a>\
         <div style='height:3000px'></div><p id=part>p</p></body></html>",
    )
    .expect("write page");
    let url = format!("file:///{}", path.to_string_lossy().replace('\\', "/").trim_start_matches('/'));
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&url).expect("navigate");
    js(&mut e, "document.getElementById('frag').click(); 1");
    assert_eq!(e.take_script_navigation(), None, "a fragment stays on the page");
    // Another site's file: the `download` attribute is ignored and the link followed, as
    // in browsers (the server's headers decide whether it is saved).
    js(&mut e, "document.getElementById('dl').click(); 1");
    assert_eq!(e.take_script_navigation().as_deref(), Some("https://example.com/file.zip"));
    js(&mut e, "document.getElementById('inner').click(); 1");
    assert_eq!(e.take_script_navigation().as_deref(), Some("https://example.com/next"), "a click inside a link follows it");
}

#[test]
fn onclick_attributes_run_for_script_clicks_and_taps_once() {
    let mut e = page("<div id=a onclick='window.n = (window.n || 0) + 1' style='height:40px'>x</div>\
                      <form id=f onsubmit='window.s = 1; return false'><button id=b>b</button></form>");
    assert_eq!(js(&mut e, "typeof document.getElementById('a').onclick"), "function");
    assert_eq!(js(&mut e, "document.getElementById('a').click(); String(window.n)"), "1");
    e.handle_click(20.0, 15.0);
    assert_eq!(js(&mut e, "String(window.n)"), "2", "a tap runs it once");
    // A property set by script replaces the attribute's code.
    assert_eq!(js(&mut e, "var a = document.getElementById('a'); a.onclick = function () { window.n = 100; }; a.click(); String(window.n)"), "100");
    assert_eq!(js(&mut e, "a.onclick = null; window.n = 0; a.click(); String(window.n)"), "0");
    assert_eq!(js(&mut e, "a.setAttribute('onclick', 'window.n = 7'); a.click(); String(window.n)"), "7", "a new attribute brings it back");
    assert_eq!(js(&mut e, "document.getElementById('b').click(); String(window.s)"), "1", "onsubmit runs for a script submit");
}
