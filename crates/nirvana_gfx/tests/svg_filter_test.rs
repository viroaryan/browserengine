//! SVG `<filter>` elements used by CSS `filter: url(#id)`.

use nirvana_gfx::svg_filter;

fn dom(html: &str) -> nirvana_dom::DomTree {
    nirvana_html::parse_html(html)
}

#[test]
fn reads_a_filter_element() {
    let d = dom("<div></div><svg height=0><filter id=f><feColorMatrix type=identity/></filter></svg>");
    let f = svg_filter::from_dom(&d, "f", (100.0, 100.0)).expect("filter");
    assert_eq!(f.primitives.len(), 1);
    assert!(f.outset > 9.0 && f.outset < 11.0, "{}", f.outset);
}

#[test]
fn identity_keeps_the_pixels() {
    let d = dom("<svg><filter id=f><feColorMatrix type=identity/></filter></svg>");
    let f = svg_filter::from_dom(&d, "f", (4.0, 4.0)).unwrap();
    let (w, h) = (8u32, 8u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 2..6 {
        for x in 2..6 {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&[0, 128, 0, 255]);
        }
    }
    let before = px.clone();
    svg_filter::apply(&mut px, w, h, &f, (2.0, 2.0, 4.0, 4.0), 1.0);
    let diff = before.iter().zip(&px).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
    assert!(diff <= 1, "max channel change {diff}");
}

fn run(filter_html: &str, w: u32, h: u32, fill: [u8; 4], bbox: (f32, f32, f32, f32)) -> Vec<u8> {
    let d = dom(filter_html);
    let f = svg_filter::from_dom(&d, "f", (bbox.2, bbox.3)).expect("filter");
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in bbox.1 as u32..(bbox.1 + bbox.3) as u32 {
        for x in bbox.0 as u32..(bbox.0 + bbox.2) as u32 {
            let i = ((y * w + x) * 4) as usize;
            px[i..i + 4].copy_from_slice(&fill);
        }
    }
    svg_filter::apply(&mut px, w, h, &f, bbox, 1.0);
    px
}

fn at(px: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

#[test]
fn flood_fills_the_filter_region() {
    let px = run(
        "<svg><filter id=f><feFlood flood-color=blue flood-opacity=1 /></filter></svg>",
        20,
        20,
        [255, 0, 0, 255],
        (5.0, 5.0, 10.0, 10.0),
    );
    // The default region reaches 10% past the box on every side.
    assert_eq!(at(&px, 20, 4, 4), [0, 0, 255, 255]);
    assert_eq!(at(&px, 20, 10, 10), [0, 0, 255, 255]);
    assert_eq!(at(&px, 20, 1, 1)[3], 0, "outside the region stays clear");
}

#[test]
fn offset_moves_and_source_alpha_is_black() {
    let px = run(
        "<svg><filter id=f x=0 y=0 width=2 height=2><feOffset in=SourceAlpha dx=3 dy=0 /></filter></svg>",
        20,
        10,
        [0, 200, 0, 255],
        (2.0, 2.0, 4.0, 4.0),
    );
    assert_eq!(at(&px, 20, 2, 3)[3], 0, "the original spot is empty");
    assert_eq!(at(&px, 20, 6, 3), [0, 0, 0, 255]);
}

#[test]
fn composite_in_and_merge_combine_results() {
    let px = run(
        "<svg><filter id=f color-interpolation-filters=sRGB>\
           <feFlood flood-color=red result=r />\
           <feComposite in=r in2=SourceGraphic operator=in result=c />\
           <feMerge><feMergeNode in=SourceGraphic /><feMergeNode in=c /></feMerge>\
         </filter></svg>",
        20,
        20,
        [0, 0, 255, 255],
        (5.0, 5.0, 10.0, 10.0),
    );
    assert_eq!(at(&px, 20, 8, 8), [255, 0, 0, 255], "red clipped to the source, drawn on top");
    assert_eq!(at(&px, 20, 4, 4)[3], 0, "outside the source the flood was cut away");
}

#[test]
fn a_missing_or_wrong_element_is_no_filter() {
    let d = dom("<div id=f></div>");
    assert!(svg_filter::from_dom(&d, "f", (10.0, 10.0)).is_none());
    assert!(svg_filter::from_dom(&d, "nope", (10.0, 10.0)).is_none());
}
