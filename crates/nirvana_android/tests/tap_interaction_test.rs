//! What a tap does on a real touch screen: the full pointer/touch/mouse event sequence with
//! coordinates, sticky `:hover` (so CSS dropdown menus open), `:focus-within` and `:target`.

use nirvana_engine::engine::NirvanaEngine;

const W: u32 = 400;
const H: u32 = 300;

fn px(engine: &NirvanaEngine, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    let p = engine.pixels();
    [p[i], p[i + 1], p[i + 2], p[i + 3]]
}

fn is_red(p: [u8; 4]) -> bool {
    p[0] > 180 && p[1] < 80 && p[2] < 80
}

fn is_green(p: [u8; 4]) -> bool {
    p[1] > 150 && p[0] < 80 && p[2] < 80
}

#[test]
fn css_hover_menu_opens_on_tap_and_closes_on_tap_elsewhere() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        r#"<!DOCTYPE html><html><head><style>
        html, body { margin: 0; }
        .menu { width: 100px; height: 40px; background: rgb(0, 0, 200); }
        .menu .dropdown { display: none; width: 150px; height: 80px; background: rgb(220, 20, 20); }
        .menu:hover .dropdown { display: block; }
        .other { margin-top: 150px; width: 100px; height: 40px; background: rgb(200, 200, 0); }
        </style></head><body>
        <div class="menu">Menu<div class="dropdown">items</div></div>
        <div class="other">x</div>
        </body></html>"#,
        None,
    );
    engine.render();
    assert!(!is_red(px(&engine, 120, 60)), "dropdown hidden before the tap");

    engine.handle_click(50.0, 20.0);
    assert!(is_red(px(&engine, 120, 60)), "tapping the menu must open its :hover dropdown");

    engine.handle_click(50.0, 280.0);
    assert!(!is_red(px(&engine, 120, 60)), "tapping elsewhere closes it");
}

#[test]
fn tap_dispatches_pointer_touch_and_mouse_events_with_coordinates() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        r#"<!DOCTYPE html><html><head><style>
        html, body { margin: 0; }
        #b { width: 200px; height: 100px; background: rgb(0, 0, 255); }
        </style></head><body><div id="b"></div><div id="log"></div>
        <script>
          var seen = [];
          var b = document.getElementById('b');
          ['pointerdown','touchstart','pointerup','touchend','mousedown','mouseup','click'].forEach(function (t) {
            b.addEventListener(t, function (e) {
              var x = e.clientX;
              if (t === 'touchstart') x = e.touches[0].clientX;
              if (t === 'touchend') x = e.changedTouches[0].clientX + (e.touches.length * 1000);
              seen.push(t + ':' + Math.round(x));
            });
          });
          b.addEventListener('click', function () {
            document.getElementById('log').setAttribute('data-seen', seen.join(','));
            b.style.background = 'rgb(0, 200, 0)';
          });
        </script></body></html>"#,
        None,
    );
    engine.render();
    engine.handle_click(30.0, 40.0);
    engine.render();
    let seen = engine
        .evaluate_js("document.getElementById('log').getAttribute('data-seen')")
        .unwrap_or_default();
    assert_eq!(
        seen,
        "pointerdown:30,touchstart:30,pointerup:30,touchend:30,mousedown:30,mouseup:30,click:30"
    );
    assert!(is_green(px(&engine, 30, 40)));
}

#[test]
fn cancelling_touchstart_suppresses_click() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        r#"<!DOCTYPE html><html><head><style>
        html, body { margin: 0; }
        #b { width: 200px; height: 100px; background: rgb(0, 0, 255); }
        </style></head><body><div id="b"></div>
        <script>
          var b = document.getElementById('b');
          b.addEventListener('touchstart', function (e) { e.preventDefault(); });
          b.addEventListener('click', function () { b.style.background = 'rgb(200, 0, 0)'; });
        </script></body></html>"#,
        None,
    );
    engine.render();
    engine.handle_click(30.0, 40.0);
    engine.render();
    assert!(!is_red(px(&engine, 30, 40)), "a cancelled touch must not click");
}

#[test]
fn focus_within_styles_the_form_while_typing() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        r#"<!DOCTYPE html><html><head><style>
        html, body { margin: 0; }
        form { padding: 10px; background: rgb(240, 240, 240); }
        form:focus-within { background: rgb(0, 180, 0); }
        input { display: block; width: 150px; height: 30px; }
        </style></head><body><form><input></form></body></html>"#,
        None,
    );
    engine.render();
    assert!(!is_green(px(&engine, 300, 5)));
    engine.handle_click(40.0, 25.0);
    assert!(engine.is_input_focused());
    assert!(is_green(px(&engine, 300, 5)), "form:focus-within must apply while the input is focused");
    engine.blur();
    assert!(!is_green(px(&engine, 300, 5)));
}

#[test]
fn fragment_link_sets_target() {
    let mut engine = NirvanaEngine::new(W, H);
    engine.load_html(
        r##"<!DOCTYPE html><html><head><style>
        html, body { margin: 0; }
        a { display: block; height: 40px; }
        #sec { height: 60px; background: rgb(0, 0, 200); }
        #sec:target { background: rgb(0, 190, 0); }
        </style></head><body><a href="#sec">go</a><div id="sec"></div>
        <div style="height: 2000px"></div></body></html>"##,
        None,
    );
    engine.render();
    engine.handle_click(10.0, 20.0);
    engine.render();
    let shot = engine.pixels().to_vec();
    let green_rows = (0..H)
        .filter(|&y| {
            let i = ((y * W + 50) * 4) as usize;
            shot[i + 1] > 150 && shot[i] < 80 && shot[i + 2] < 80
        })
        .count();
    assert!(green_rows > 20, ":target section must be painted green, got {green_rows} rows");
}
