//! `getBoundingClientRect()` after transforms (CSSOM View 6.1): the rectangle is the
//! smallest one holding the transformed border box, with ancestors' transforms applied.

use nirvana_engine::engine::NirvanaEngine;

fn engine(body: &str) -> NirvanaEngine {
    let html = format!(r#"<!DOCTYPE html><style>body {{ margin: 0 }} div {{ box-sizing: border-box }}</style>{body}"#);
    let mut e = NirvanaEngine::new(800, 600);
    e.load_html(&html, None);
    e.render();
    e
}

fn rect(e: &mut NirvanaEngine, id: &str) -> Vec<f32> {
    let s = e
        .evaluate_js(&format!(
            "var r = document.getElementById('{id}').getBoundingClientRect(); [r.left, r.top, r.width, r.height].join()"
        ))
        .expect("script runs");
    s.split(',').map(|v| v.parse::<f32>().expect("number")).collect()
}

fn close(got: &[f32], want: &[f32]) {
    assert_eq!(got.len(), want.len());
    for (g, w) in got.iter().zip(want) {
        assert!((g - w).abs() < 0.5, "got {got:?}, want {want:?}");
    }
}

#[test]
fn translate_moves_the_rect() {
    let mut e = engine(r#"<div id="a" style="width: 100px; height: 50px; transform: translate(30px, 20px)"></div>"#);
    close(&rect(&mut e, "a"), &[30.0, 20.0, 100.0, 50.0]);
}

#[test]
fn scale_grows_about_the_origin() {
    let mut e = engine(r#"<div id="a" style="margin: 100px; width: 100px; height: 100px; transform: scale(2)"></div>"#);
    close(&rect(&mut e, "a"), &[50.0, 50.0, 200.0, 200.0]);
    let mut e = engine(
        r#"<div id="a" style="margin: 100px; width: 100px; height: 100px; transform: scale(2); transform-origin: 0 0"></div>"#,
    );
    close(&rect(&mut e, "a"), &[100.0, 100.0, 200.0, 200.0]);
}

#[test]
fn rotation_reports_the_bounding_box() {
    let mut e = engine(r#"<div id="a" style="margin: 100px; width: 100px; height: 100px; transform: rotate(45deg)"></div>"#);
    let d = 100.0 * std::f32::consts::SQRT_2;
    close(&rect(&mut e, "a"), &[150.0 - d / 2.0, 150.0 - d / 2.0, d, d]);
}

#[test]
fn ancestor_transforms_apply_to_descendants() {
    let mut e = engine(
        r#"<div id="outer" style="width: 200px; height: 200px; transform: translateX(50px)">
             <div id="inner" style="margin-left: 10px; width: 20px; height: 20px; transform: translateY(5px)"></div>
           </div>"#,
    );
    close(&rect(&mut e, "outer"), &[50.0, 0.0, 200.0, 200.0]);
    close(&rect(&mut e, "inner"), &[60.0, 5.0, 20.0, 20.0]);
}

#[test]
fn a_transform_set_by_script_is_seen_at_once() {
    let mut e = engine(r#"<div id="a" style="width: 100px; height: 100px"></div>"#);
    let got = e
        .evaluate_js(
            "var a = document.getElementById('a'); a.style.transform = 'translate(7px, 9px) scale(0.5)'; var r = a.getBoundingClientRect(); [r.left, r.top, r.width, r.height].join()",
        )
        .expect("script runs");
    let v: Vec<f32> = got.split(',').map(|x| x.parse().unwrap()).collect();
    close(&v, &[32.0, 34.0, 50.0, 50.0]);
}

#[test]
fn untransformed_boxes_keep_their_layout_rect() {
    let mut e = engine(
        r#"<div id="t" style="width: 50px; height: 50px; transform: translateX(100px)"></div><div id="plain" style="width: 40px; height: 30px"></div>"#,
    );
    close(&rect(&mut e, "plain"), &[0.0, 50.0, 40.0, 30.0]);
}
