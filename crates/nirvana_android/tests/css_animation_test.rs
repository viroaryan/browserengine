//! CSS Animations (`@keyframes`, `animation-*`) and CSS Transitions, end to end: the
//! engine samples them on each frame of its animation clock.

use nirvana_engine::engine::NirvanaEngine;

fn engine(html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(200, 200);
    e.load_html(html, None);
    e.render();
    e
}

fn px(e: &NirvanaEngine, x: u32, y: u32) -> (u8, u8, u8) {
    let i = ((y * 200 + x) * 4) as usize;
    let p = e.pixels();
    (p[i], p[i + 1], p[i + 2])
}

fn width(e: &mut NirvanaEngine, id: &str) -> f32 {
    e.evaluate_js(&format!("document.getElementById('{id}').getBoundingClientRect().width"))
        .expect("script runs")
        .parse()
        .unwrap()
}

/// Moves the animation clock on by `ms` in 16 ms frames, rendering each one.
fn run(e: &mut NirvanaEngine, ms: u64) {
    let mut left = ms;
    while left > 0 {
        let step = left.min(16);
        e.step_timers(step);
        e.advance_animations();
        e.render();
        left -= step;
    }
}

fn near(a: u8, b: u8, tol: u8) -> bool {
    a.abs_diff(b) <= tol
}

const BOX: &str = "body{margin:0;background:#fff} #b{width:100px;height:100px}";

#[test]
fn paused_negative_delay_samples_the_middle_of_a_fade() {
    let e = engine(&format!(
        "<style>{BOX} #b{{background:#f00;animation:fade 1s linear -0.5s paused}} @keyframes fade{{from{{opacity:0}}to{{opacity:1}}}}</style><div id=b></div>"
    ));
    let (r, g, b) = px(&e, 50, 50);
    assert!(r == 255 && near(g, 128, 4) && near(b, 128, 4), "{r} {g} {b}");
}

#[test]
fn opacity_fade_moves_with_the_clock() {
    let mut e = engine(&format!(
        "<style>{BOX} #b{{background:#000;animation:fade 1000ms linear}} @keyframes fade{{from{{opacity:0}}to{{opacity:1}}}}</style><div id=b></div>"
    ));
    assert!(near(px(&e, 50, 50).0, 255, 4), "starts transparent: {:?}", px(&e, 50, 50));
    assert!(e.has_active_animations());
    run(&mut e, 496);
    let g = px(&e, 50, 50).0;
    assert!(near(g, 128, 8), "half way: {g}");
    run(&mut e, 600);
    // Over: back to the element's own opacity (1, black).
    assert!(near(px(&e, 50, 50).0, 0, 4), "after: {:?}", px(&e, 50, 50));
    run(&mut e, 32);
    assert!(!e.has_active_animations());
}

#[test]
fn width_animation_lays_out_each_frame() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:0;animation:grow 1s linear forwards} @keyframes grow{to{width:100px}}</style><div id=b></div>",
    );
    assert!(width(&mut e, "b").abs() < 0.5);
    run(&mut e, 256);
    let w = width(&mut e, "b");
    assert!((w - 25.6).abs() < 2.0, "quarter: {w}");
    run(&mut e, 1000);
    // `forwards` holds the last keyframe.
    assert_eq!(width(&mut e, "b"), 100.0);
}

#[test]
fn without_fill_the_element_returns_to_its_own_value() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:40px;animation:grow 100ms linear} @keyframes grow{from{width:0}to{width:100px}}</style><div id=b></div>",
    );
    run(&mut e, 64);
    assert!(width(&mut e, "b") > 50.0);
    run(&mut e, 64);
    assert_eq!(width(&mut e, "b"), 40.0);
}

#[test]
fn delay_with_backwards_fill_shows_the_first_keyframe() {
    let none = engine(
        "<style>body{margin:0} #b{height:10px;width:40px;animation:grow 100ms 1s} @keyframes grow{from{width:10px}to{width:100px}}</style><div id=b></div>",
    );
    let mut none = none;
    assert_eq!(width(&mut none, "b"), 40.0);
    let mut back = engine(
        "<style>body{margin:0} #b{height:10px;width:40px;animation:grow 100ms 1s backwards} @keyframes grow{from{width:10px}to{width:100px}}</style><div id=b></div>",
    );
    assert_eq!(width(&mut back, "b"), 10.0);
}

#[test]
fn tailwind_spin_rotates_a_bar() {
    // `animate-spin`, sampled a quarter turn in.
    let e = engine(
        "<style>body{margin:0;background:#fff} #s{position:absolute;left:50px;top:90px;width:100px;height:20px;background:#0a0;\
         animation:spin 1s linear -0.25s infinite paused} @keyframes spin{to{transform:rotate(360deg)}}</style><div id=s></div>",
    );
    // A vertical bar now: green above the centre, white at the old ends.
    assert_eq!(px(&e, 100, 60), (0, 170, 0));
    assert_eq!(px(&e, 55, 100), (255, 255, 255));
}

#[test]
fn tailwind_pulse_dims_half_way() {
    let mut e = engine(&format!(
        "<style>{BOX} #b{{background:#000;animation:pulse 2s cubic-bezier(.4,0,.6,1) infinite}} @keyframes pulse{{50%{{opacity:.5}}}}</style><div id=b></div>"
    ));
    run(&mut e, 1008);
    let v = px(&e, 50, 50).0;
    assert!(near(v, 128, 8), "{v}");
    // It keeps running.
    assert!(e.has_active_animations());
}

#[test]
fn steps_jump_in_whole_steps() {
    let e = engine(&format!(
        "<style>{BOX} #b{{animation:c 1s steps(2,end) -0.6s paused}} @keyframes c{{from{{background-color:#000}}to{{background-color:#fff}}}}</style><div id=b></div>"
    ));
    let v = px(&e, 50, 50).0;
    assert!(near(v, 128, 2), "{v}");
    let e = engine(&format!(
        "<style>{BOX} #b{{animation:c 1s step-end -0.9s paused}} @keyframes c{{from{{background-color:#000}}to{{background-color:#fff}}}}</style><div id=b></div>"
    ));
    assert_eq!(px(&e, 50, 50), (0, 0, 0));
}

#[test]
fn alternate_runs_the_second_iteration_backwards() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;animation:g 100ms linear -150ms 2 alternate paused} @keyframes g{from{width:0}to{width:100px}}</style><div id=b></div>",
    );
    assert!((width(&mut e, "b") - 50.0).abs() < 0.5);
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;animation:g 100ms linear -175ms 2 alternate paused} @keyframes g{from{width:0}to{width:100px}}</style><div id=b></div>",
    );
    assert!((width(&mut e, "b") - 25.0).abs() < 0.5);
}

#[test]
fn keyframe_timing_function_eases_its_own_segment() {
    // ease-in from 0% to 100%, sampled half way: ease-in(0.5) is about 0.315.
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;animation:g 1s linear -0.5s paused} @keyframes g{from{width:0;animation-timing-function:ease-in}to{width:100px}}</style><div id=b></div>",
    );
    let w = width(&mut e, "b");
    assert!((w - 31.5).abs() < 1.0, "{w}");
}

#[test]
fn important_declarations_beat_animations() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:40px!important;animation:g 1s -0.5s paused} @keyframes g{from{width:0}to{width:100px}}</style><div id=b></div>",
    );
    assert_eq!(width(&mut e, "b"), 40.0);
}

#[test]
fn animated_colour_is_inherited_by_children() {
    let e = engine(
        "<style>body{margin:0;background:#fff} #p{color:#000;animation:c 1s linear -0.5s paused} #k{width:100px;height:100px;background:currentColor}\
         @keyframes c{from{color:#000}to{color:#fff}}</style><div id=p><div id=k></div></div>",
    );
    let v = px(&e, 50, 50).0;
    assert!(near(v, 128, 2), "{v}");
}

#[test]
fn unknown_or_none_names_do_nothing() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:40px;animation:nope 1s -0.5s paused} #c{height:10px;width:30px;animation:none}</style><div id=b></div><div id=c></div>",
    );
    assert_eq!(width(&mut e, "b"), 40.0);
    assert_eq!(width(&mut e, "c"), 30.0);
    assert!(!e.has_active_animations());
}

#[test]
fn later_animation_wins_and_lists_repeat() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;animation-name:a,b;animation-duration:1s;animation-delay:-0.5s;animation-play-state:paused;animation-timing-function:linear}\
         @keyframes a{from{width:0}to{width:100px}} @keyframes b{from{width:0}to{width:50px}}</style><div id=b></div>",
    );
    assert!((width(&mut e, "b") - 25.0).abs() < 0.5);
}

#[test]
fn keyframes_inside_media_and_prefixed() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;-webkit-animation:g 1s linear -0.5s paused} @media (min-width:1px){@-webkit-keyframes g{from{width:0}to{width:80px}}}</style><div id=b></div>",
    );
    assert!((width(&mut e, "b") - 40.0).abs() < 0.5);
}

#[test]
fn css_variables_in_keyframes_resolve_on_the_element() {
    // Tailwind's `animate-in` style: the keyframe reads the element's custom properties.
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;--to:120px;animation:g 1s linear -0.5s paused} @keyframes g{from{width:0}to{width:var(--to)}}</style><div id=b></div>",
    );
    assert!((width(&mut e, "b") - 60.0).abs() < 0.5);
}

#[test]
fn slide_in_from_off_screen_stays_drawn() {
    // A fixed drawer animating in from translateX(-100%) is drawn while it moves.
    let e = engine(
        "<style>body{margin:0;background:#fff} #d{position:fixed;left:0;top:0;width:100px;height:100px;background:#00f;transform:translateX(-100%);\
         animation:in 1s linear forwards -2s paused} @keyframes in{from{transform:translateX(-100%)}to{transform:translateX(0)}}</style><div id=d></div>",
    );
    assert_eq!(px(&e, 50, 50), (0, 0, 255));
}

#[test]
fn pseudo_element_spinner_animates() {
    let e = engine(
        "<style>body{margin:0;background:#fff} #l::after{content:'';display:block;width:100px;height:100px;background:#000;animation:f 1s linear -0.5s paused}\
         @keyframes f{from{opacity:0}to{opacity:1}}</style><div id=l></div>",
    );
    let v = px(&e, 50, 50).0;
    assert!(near(v, 128, 4), "{v}");
}

#[test]
fn transition_eases_a_class_change() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:100px;transition:width 1s linear} #b.big{width:200px}</style><div id=b></div>",
    );
    e.evaluate_js("document.getElementById('b').className='big'").unwrap();
    e.render();
    assert!(width(&mut e, "b") < 105.0);
    run(&mut e, 496);
    let w = width(&mut e, "b");
    assert!((w - 150.0).abs() < 3.0, "half way: {w}");
    run(&mut e, 600);
    assert_eq!(width(&mut e, "b"), 200.0);
}

#[test]
fn transition_on_colour_and_reversal() {
    let mut e = engine(&format!(
        "<style>{BOX} #b{{background-color:#000;transition:background-color 200ms linear}} #b.on{{background-color:#fff}}</style><div id=b></div>"
    ));
    e.evaluate_js("document.getElementById('b').className='on'").unwrap();
    e.render();
    run(&mut e, 96);
    let mid = px(&e, 50, 50).0;
    assert!(mid > 90 && mid < 160, "{mid}");
    // Going back starts from where it is now, not from white.
    e.evaluate_js("document.getElementById('b').className=''").unwrap();
    e.render();
    let back = px(&e, 50, 50).0;
    assert!(back.abs_diff(mid) < 30, "{back} vs {mid}");
    run(&mut e, 400);
    assert_eq!(px(&e, 50, 50), (0, 0, 0));
}

#[test]
fn no_transition_without_a_duration_or_on_other_properties() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:100px;transition:opacity 1s} #b.big{width:200px}</style><div id=b></div>",
    );
    e.evaluate_js("document.getElementById('b').className='big'").unwrap();
    e.render();
    assert_eq!(width(&mut e, "b"), 200.0);
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:100px;transition:width 0s} #b.big{width:200px}</style><div id=b></div>",
    );
    e.evaluate_js("document.getElementById('b').className='big'").unwrap();
    e.render();
    assert_eq!(width(&mut e, "b"), 200.0);
}

#[test]
fn transition_all_with_delay_waits() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:100px;transition:all 100ms linear 100ms} #b.big{width:200px}</style><div id=b></div>",
    );
    e.evaluate_js("document.getElementById('b').className='big'").unwrap();
    e.render();
    run(&mut e, 64);
    assert_eq!(width(&mut e, "b"), 100.0);
    run(&mut e, 96);
    let w = width(&mut e, "b");
    assert!(w > 140.0 && w < 175.0, "{w}");
    run(&mut e, 200);
    assert_eq!(width(&mut e, "b"), 200.0);
}

#[test]
fn animation_events_reach_scripts() {
    let mut e = engine(
        "<style>#b{width:10px;height:10px;animation:g 50ms} @keyframes g{to{width:20px}}</style><div id=b></div>\
         <script>window.log=[];var b=document.getElementById('b');\
         b.addEventListener('animationstart',function(){log.push('start')});\
         b.addEventListener('animationend',function(){log.push('end')});</script>",
    );
    run(&mut e, 160);
    assert_eq!(e.evaluate_js("log.join(',')").unwrap(), "start,end");
}

#[test]
fn transitionend_reaches_scripts() {
    let mut e = engine(
        "<style>#b{width:10px;height:10px;transition:width 50ms} #b.w{width:20px}</style><div id=b></div>\
         <script>window.n=0;document.getElementById('b').addEventListener('transitionend',function(){n++});</script>",
    );
    e.evaluate_js("document.getElementById('b').className='w'").unwrap();
    e.render();
    run(&mut e, 160);
    assert_eq!(e.evaluate_js("String(n)").unwrap(), "1");
}

#[test]
fn removing_the_animation_stops_it() {
    let mut e = engine(
        "<style>body{margin:0} #b{height:10px;width:40px} .a{animation:g 1s infinite} @keyframes g{to{width:100px}}</style><div id=b class=a></div>",
    );
    run(&mut e, 100);
    assert!(e.has_active_animations());
    e.evaluate_js("document.getElementById('b').className=''").unwrap();
    e.render();
    assert_eq!(width(&mut e, "b"), 40.0);
    run(&mut e, 16);
    assert!(!e.has_active_animations());
}

#[test]
fn many_animated_elements_style_in_parallel() {
    // Enough elements for the parallel style path; every one animates.
    let mut html = String::from("<style>body{margin:0} .d{height:1px;animation:g 1s linear -0.5s paused} @keyframes g{from{width:0}to{width:100px}}</style>");
    for i in 0..400 {
        html.push_str(&format!("<section><div class=d id=d{i}></div><p></p><p></p><p></p></section>"));
    }
    let mut e = NirvanaEngine::new(200, 200);
    e.load_html(&html, None);
    e.render();
    assert!((width(&mut e, "d0") - 50.0).abs() < 0.5);
    assert!((width(&mut e, "d399") - 50.0).abs() < 0.5);
}

#[test]
fn inherited_delay_reaches_a_pseudo_element() {
    let e = engine(
        "<style>body{margin:0;background:#fff} div:after{content:'';display:block;width:100px;height:100px;background:#f00;\
         animation:x 50s linear infinite,bg 100s step-end infinite;animation-play-state:paused;animation-delay:inherit}\
         @keyframes bg{50%{background:#0f0}}</style><div style='animation-delay:-50s'></div>",
    );
    assert_eq!(px(&e, 50, 50), (0, 255, 0));
}

#[test]
fn display_none_keyframe_keeps_the_element_shown_while_running() {
    let e = engine(&format!(
        "<style>{BOX} #b{{background:#0f0;animation:d 1s -0.5s paused}} @keyframes d{{0%{{display:none}}100%{{display:block}}}}</style><div id=b></div>"
    ));
    assert_eq!(px(&e, 50, 50), (0, 255, 0));
    // An element animated to `display: none` is hidden only at the end.
    let e = engine(&format!(
        "<style>{BOX} #b{{background:#0f0;animation:d 1s -0.5s paused}} @keyframes d{{to{{display:none}}}}</style><div id=b></div>"
    ));
    assert_eq!(px(&e, 50, 50), (0, 255, 0));
}

#[test]
fn quoted_names_and_reserved_words() {
    let mut e = engine(
        "<style>body{margin:0} div{height:10px;width:10px;animation:1s -0.5s linear paused} @keyframes \"none\"{to{width:110px}} @keyframes default{to{width:200px}}</style>\
         <div id=a style=\"animation-name:'none'\"></div><div id=b style='animation-name:default'></div><div id=c style='animation-name:none'></div>",
    );
    assert!((width(&mut e, "a") - 60.0).abs() < 0.5);
    assert_eq!(width(&mut e, "b"), 10.0);
    assert_eq!(width(&mut e, "c"), 10.0);
}

#[test]
fn iteration_events_and_restarting_an_ended_animation() {
    let mut e = engine(
        "<style>#b{width:10px;height:10px;animation:g 40ms 3} @keyframes g{to{width:20px}}</style><div id=b></div>\
         <script>window.log=[];var b=document.getElementById('b');\
         ['animationstart','animationiteration','animationend'].forEach(function(t){b.addEventListener(t,function(){log.push(t.slice(9))})});</script>",
    );
    run(&mut e, 200);
    assert_eq!(e.evaluate_js("log.join(',')").unwrap(), "start,iteration,iteration,end");
    // A longer delay brings the finished animation back: it starts again.
    e.evaluate_js("b.style.animationDuration='10s'").unwrap();
    e.render();
    run(&mut e, 32);
    assert_eq!(e.evaluate_js("log.join(',')").unwrap(), "start,iteration,iteration,end,start");
}
