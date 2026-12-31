//! `visualViewport` is a real `VisualViewport` EventTarget that follows the viewport and
//! gets `resize` when it changes (rotation, the keyboard opening). Before, it was a plain
//! object whose `addEventListener` dropped the listener, so pages that place a toolbar
//! above the keyboard by listening to it never heard anything.

use nirvana_engine::engine::NirvanaEngine;

#[test]
fn visual_viewport_follows_the_viewport_and_fires_resize() {
    let mut engine = NirvanaEngine::new(400, 600);
    engine.load_html(
        r#"<!DOCTYPE html><body style="margin:0"><div style="height:2000px"></div><script>
        var vv = window.visualViewport, sizes = [], handler = 0;
        vv.addEventListener('resize', function () { sizes.push(vv.width + 'x' + vv.height); });
        vv.onresize = function () { handler++; };
        </script></body>"#,
        None,
    );
    engine.render();
    let js = |e: &mut NirvanaEngine, c: &str| e.evaluate_js(c).unwrap().trim_matches('"').to_string();
    assert_eq!(
        js(&mut engine, "[vv instanceof VisualViewport, vv instanceof EventTarget, vv.scale, vv.offsetTop, vv.width === innerWidth, vv.height === innerHeight].join()"),
        "true,true,1,0,true,true"
    );
    let before = js(&mut engine, "vv.height");
    // The keyboard opens: the view gets shorter.
    engine.resize(400, 350);
    engine.render();
    engine.step_timers(16);
    let after = js(&mut engine, "vv.height");
    assert!(after.parse::<f32>().unwrap() < before.parse::<f32>().unwrap(), "{before} -> {after}");
    assert_eq!(js(&mut engine, "sizes.length + ',' + handler"), "1,1");
    assert_eq!(js(&mut engine, "sizes[0] === innerWidth + 'x' + innerHeight"), "true");
    assert_eq!(js(&mut engine, "try { new VisualViewport(); 'no' } catch (e) { e.name }"), "TypeError");
}
