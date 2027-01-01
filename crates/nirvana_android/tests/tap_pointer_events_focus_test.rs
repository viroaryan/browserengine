//! Taps on real-site patterns: `pointer-events: auto` turns taps back on under a
//! `pointer-events: none` ancestor or rule (YouTube's top bar), and a tapped button whose
//! handler focuses a text box leaves the focus there (YouTube's search button).

use nirvana_engine::engine::NirvanaEngine;

const PAGE: &str = r#"<html><head><style>
  body { margin: 0 }
  .bar { position: fixed; top: 0; left: 0; right: 0; height: 50px; pointer-events: none }
  .bar.on { pointer-events: auto }
  .overlay { position: fixed; top: 60px; left: 0; width: 200px; height: 50px; pointer-events: none }
  .overlay button { pointer-events: auto; width: 100px; height: 50px }
  #open { display: block; margin-top: 130px; width: 150px; height: 40px }
  #q { display: block; width: 150px; height: 30px }
</style></head><body>
  <div class="bar on" id="bar"><span style="display:block;width:100px;height:50px" id="inbar">bar</span></div>
  <div class="overlay"><button id="ob">ob</button></div>
  <button id="open">open search</button>
  <input id="q">
  <script>
    document.getElementById('open').addEventListener('click', function () { document.getElementById('q').focus(); });
  </script>
</body></html>"#;

fn engine() -> NirvanaEngine {
    // Scale 1: screen pixels are CSS pixels.
    let mut e = NirvanaEngine::new(400, 400);
    e.load_html(PAGE, None);
    e.render();
    e
}

fn id_at(e: &mut NirvanaEngine, x: f32, y: f32) -> String {
    e.evaluate_js(&format!("(function(){{var n=document.elementFromPoint({x},{y}); return n ? n.id || n.tagName : 'null'}})()"))
        .unwrap()
        .trim_matches('"')
        .to_string()
}

#[test]
fn pointer_events_auto_turns_taps_back_on() {
    let mut e = engine();
    assert_eq!(id_at(&mut e, 20.0, 20.0), "inbar", "a later rule's `auto` wins over `none`");
    assert_eq!(id_at(&mut e, 20.0, 80.0), "ob", "`auto` under a `none` ancestor takes taps");
    assert_ne!(id_at(&mut e, 150.0, 80.0), "ob");
    e.evaluate_js("document.getElementById('bar').style.pointerEvents = 'auto'").unwrap();
    e.render();
    assert_eq!(id_at(&mut e, 20.0, 20.0), "inbar", "inline `auto` too");
    let hit = e.handle_click(20.0, 20.0).expect("tap lands");
    assert_eq!(hit.tag, "span");
}

#[test]
fn focus_a_tap_handler_gives_is_kept() {
    let mut e = engine();
    let hit = e.handle_click(50.0, 150.0).expect("tap lands on the button");
    assert_eq!(hit.tag, "button");
    e.render();
    assert_eq!(e.evaluate_js("document.activeElement.id").unwrap().trim_matches('"'), "q");
    assert!(e.is_input_focused(), "the engine's caret is in the box the handler focused");
    e.insert_text("rust");
    assert_eq!(e.evaluate_js("document.getElementById('q').value").unwrap().trim_matches('"'), "rust");
    // A tap on something that moves no focus still blurs the box.
    e.handle_click(300.0, 300.0);
    assert!(!e.is_input_focused());
}
