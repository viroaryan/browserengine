//! What streaming players (Shaka Player, dash.js) need from the page: a MediaSource
//! attached through a `<source>` child and `load()`, and DASH manifests read as XML.

use nirvana_engine::engine::NirvanaEngine;

fn page(body: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(&format!("<!doctype html><html><body>{body}</body></html>"), None);
    e
}

fn js(e: &mut NirvanaEngine, expr: &str) -> String {
    e.evaluate_js(expr).unwrap_or_else(|err| format!("error: {err}"))
}

#[test]
fn a_media_source_given_through_a_source_child_and_load_opens() {
    // Shaka Player's MediaSourceEngine.createMediaSource does exactly this.
    let mut e = page(
        r#"<video id=v muted></video><script>
        var ms = new MediaSource(); window.opened = 0;
        ms.addEventListener('sourceopen', function () { window.opened++; });
        var v = document.getElementById('v'), s = document.createElement('source');
        s.src = URL.createObjectURL(ms); v.appendChild(s); v.load();
        window.url = s.src; window.ms = ms;
        </script>"#,
    );
    for _ in 0..5 {
        e.step_timers(20);
    }
    assert_eq!(js(&mut e, "String(window.opened)"), "1");
    assert_eq!(js(&mut e, "window.ms.readyState"), "open");
    assert_eq!(js(&mut e, "document.getElementById('v').currentSrc === window.url"), "true");
    // A source buffer can be added once open.
    assert_eq!(js(&mut e, "window.ms.addSourceBuffer('video/mp4; codecs=\"avc1.64001e\"') ? 'sb' : 'none'"), "sb");
}

const MPD: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:xlink="http://www.w3.org/1999/xlink" type="static" mediaPresentationDuration="PT12.0S">
  <!-- comment -->
  <Period id="0"><AdaptationSet contentType="video">
    <Representation id="0" mimeType="video/webm" codecs="vp09.00.21.08" bandwidth="500000">
      <SegmentTemplate media="v_$Number$.webm" initialization="init.webm" startNumber="1"/>
      <BaseURL>https://cdn.example/a&amp;b/</BaseURL>
    </Representation>
  </AdaptationSet></Period>
</MPD>"#;

#[test]
fn an_xml_manifest_keeps_its_names_and_namespaces() {
    let mut e = page("");
    let setup = format!("window.d = new DOMParser().parseFromString({}, 'text/xml'); 'ok'", serde_json_string(MPD));
    assert_eq!(js(&mut e, &setup), "ok");
    assert_eq!(js(&mut e, "d.documentElement.tagName + ' ' + d.documentElement.localName"), "MPD MPD");
    assert_eq!(js(&mut e, "d.documentElement.namespaceURI"), "urn:mpeg:dash:schema:mpd:2011");
    assert_eq!(js(&mut e, "d.getElementsByTagName('parsererror').length + ''"), "0");
    assert_eq!(js(&mut e, "d.getElementsByTagName('Period')[0].firstElementChild.nodeName"), "AdaptationSet");
    assert_eq!(
        js(&mut e, "d.getElementsByTagNameNS('urn:mpeg:dash:schema:mpd:2011', 'SegmentTemplate')[0].getAttribute('media')"),
        "v_$Number$.webm"
    );
    assert_eq!(js(&mut e, "d.getElementsByTagName('BaseURL')[0].textContent"), "https://cdn.example/a&b/");
    assert_eq!(js(&mut e, "d.getElementsByTagName('period').length + ''"), "0", "XML names are case-sensitive");
    let ser = js(&mut e, "new XMLSerializer().serializeToString(d.getElementsByTagName('SegmentTemplate')[0])");
    assert!(ser.starts_with("<SegmentTemplate "), "{ser}");
    // Malformed XML gives a parsererror document, as browsers do.
    assert_eq!(js(&mut e, "new DOMParser().parseFromString('<a><b></a>', 'text/xml').getElementsByTagName('parsererror').length + ''"), "1");
}

/// `text` as a JavaScript string literal.
fn serde_json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
