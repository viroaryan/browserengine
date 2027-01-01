//! CSS transitions and animations tell page scripts what happened, as browsers do:
//! `transitionend` says which property finished (menus and sliders wait for
//! `e.propertyName === 'transform'`), `transitionrun` / `transitionstart` /
//! `transitioncancel` fire at their moments, and `getComputedStyle` reports the timing
//! (Vue's `<Transition>` reads `transition-duration` to know how long to wait).

use nirvana_engine::engine::NirvanaEngine;

fn page(body: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.load_html(&format!("<!DOCTYPE html><html><body>{body}</body></html>"), None);
    e.render();
    e
}

fn run(e: &mut NirvanaEngine, ms: u32) {
    for _ in 0..(ms / 16) {
        e.step_timers(16);
        e.render();
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}

const BOX: &str = r#"<style>#b { width: 50px; height: 50px; opacity: 1;
  transition: opacity 150ms linear, transform 100ms ease-out 50ms; }
  #b.go { opacity: 0.2; transform: translateX(40px); }</style>
<div id="b"></div><script>
  window.seen = [];
  ['transitionrun', 'transitionstart', 'transitionend', 'transitioncancel'].forEach(function (t) {
    document.addEventListener(t, function (e) {
      seen.push(e.type + ':' + e.propertyName + ':' + (e instanceof TransitionEvent) + ':' + e.elapsedTime + ':' + e.bubbles);
    });
  });
</script>"#;

#[test]
fn transition_events_name_their_property_and_fire_in_order() {
    let mut e = page(BOX);
    e.evaluate_js("document.getElementById('b').className = 'go'").unwrap();
    e.render();
    run(&mut e, 700);
    let seen = e.evaluate_js("seen.join(' | ')").unwrap();
    for want in [
        "transitionrun:opacity:true:0:true",
        "transitionstart:opacity:true:0:true",
        "transitionend:opacity:true:0.15:true",
        "transitionrun:transform:true:0:true",
        "transitionstart:transform:true:0:true",
        "transitionend:transform:true:0.1:true",
    ] {
        assert!(seen.contains(want), "missing {want} in {seen}");
    }
    let pos = |s: &str| seen.find(s).unwrap();
    // The transform transition waits 50 ms before it starts.
    assert!(pos("transitionrun:transform") < pos("transitionstart:transform"), "{seen}");
    assert!(!seen.contains("transitioncancel"), "{seen}");
}

#[test]
fn a_transition_sent_back_midway_is_cancelled() {
    let mut e = page(BOX);
    e.evaluate_js("document.getElementById('b').className = 'go'").unwrap();
    e.render();
    run(&mut e, 64);
    e.evaluate_js("document.getElementById('b').className = ''").unwrap();
    e.render();
    run(&mut e, 500);
    let seen = e.evaluate_js("seen.join(' | ')").unwrap();
    assert!(seen.contains("transitioncancel:opacity:true:"), "{seen}");
}

#[test]
fn animation_events_name_their_animation() {
    let mut e = page(
        r#"<style>@keyframes pop { from { opacity: 0 } to { opacity: 1 } }
        #a { animation: pop 80ms 2; }</style><div id="a"></div><script>
        window.seen = [];
        ['animationstart', 'animationiteration', 'animationend'].forEach(function (t) {
          document.addEventListener(t, function (e) { seen.push(e.type + ':' + e.animationName + ':' + (e instanceof AnimationEvent) + ':' + e.elapsedTime); });
        });</script>"#,
    );
    run(&mut e, 500);
    let seen = e.evaluate_js("seen.join(' | ')").unwrap();
    assert!(seen.contains("animationstart:pop:true:0"), "{seen}");
    assert!(seen.contains("animationiteration:pop:true:0.08"), "{seen}");
    assert!(seen.contains("animationend:pop:true:0.16"), "{seen}");
}

#[test]
fn computed_style_reports_transition_and_animation_timing() {
    let mut e = page(
        r#"<style>@keyframes spin { to { transform: rotate(1turn) } }
        #t { transition: opacity .15s, transform 300ms cubic-bezier(0.2, 0, 0, 1) 50ms; }
        #a { animation: spin 2s linear infinite alternate both; }</style>
        <div id="t"></div><div id="a"></div><div id="n"></div>"#,
    );
    let got = e
        .evaluate_js(
            "var t = getComputedStyle(document.getElementById('t')), a = getComputedStyle(document.getElementById('a')), n = getComputedStyle(document.getElementById('n'));
             [t.transitionProperty, t.transitionDuration, t.transitionDelay, t.transitionTimingFunction,
              a.animationName, a.animationDuration, a.animationIterationCount, a.animationDirection, a.animationFillMode,
              a.animationTimingFunction, a.animationPlayState, n.transitionDuration, n.transitionProperty, n.animationName].join(' | ')",
        )
        .unwrap();
    assert_eq!(
        got,
        "opacity, transform | 0.15s, 0.3s | 0s, 0.05s | ease, cubic-bezier(0.2, 0, 0, 1) | spin | 2s | infinite | alternate | both | linear | running | 0s | all | none"
    );
}
