//! A long press on a picture offers to save it, open it or copy its address: the engine
//! finds the picture under the finger (also inside a link, also a lazily loaded one) at
//! its whole address, and "Save image" hands it to the app like a download.

use nirvana_engine::engine::NirvanaEngine;
use std::io::{Read, Write};
use std::net::TcpListener;

const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";

fn page() -> String {
    format!(
        r#"<!doctype html><body style="margin:0">
<img id="cat" src="/pics/cat.jpg" style="display:block;width:200px;height:100px">
<a href="/post"><img id="dot" src="data:image/png;base64,{PNG_1X1}" style="display:block;width:200px;height:100px"></a>
<img id="lazy" src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" data-src="big/photo" style="display:block;width:200px;height:100px">
<p id="text" style="font:20px sans-serif">Just text</p>
</body>"#
    )
}

fn serve() -> String {
    let html = page();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", html.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(html.as_bytes());
        }
    });
    format!("http://{addr}")
}

fn engine() -> (NirvanaEngine, String) {
    let origin = serve();
    let mut e = NirvanaEngine::new(400, 800);
    e.navigate(&format!("{origin}/gallery/today")).unwrap();
    e.render();
    (e, origin)
}

/// The screen point in the middle of element `id`.
fn centre(e: &mut NirvanaEngine, id: &str) -> (f32, f32) {
    let v = e.evaluate_js(&format!("(function(){{var b=document.getElementById('{id}').getBoundingClientRect();return (b.left+b.width/2)+','+(b.top+b.height/2);}})()")).unwrap();
    let (x, y) = v.trim_matches('"').split_once(',').unwrap();
    let s = e.render_scale();
    (x.parse::<f32>().unwrap() * s, y.parse::<f32>().unwrap() * s)
}

#[test]
fn the_picture_under_the_finger_is_found_at_its_whole_address() {
    let (mut e, origin) = engine();
    let (x, y) = centre(&mut e, "cat");
    assert_eq!(e.image_address_at(x, y), Some(format!("{origin}/pics/cat.jpg")));
    let (x, y) = centre(&mut e, "dot");
    assert!(e.image_address_at(x, y).unwrap().starts_with("data:image/png;base64,"), "a picture inside a link");
    let (x, y) = centre(&mut e, "lazy");
    assert_eq!(e.image_address_at(x, y), Some(format!("{origin}/gallery/big/photo")), "the real picture, not the placeholder");
    let (x, y) = centre(&mut e, "text");
    assert_eq!(e.image_address_at(x, y), None);
}

#[test]
fn save_image_offers_the_file() {
    let (mut e, origin) = engine();
    assert!(e.save_image(&format!("{origin}/pics/cat.jpg")));
    assert_eq!(
        e.take_script_download().unwrap(),
        format!(r#"{{"url":"{origin}/pics/cat.jpg","filename":"cat.jpg","mime":"image/jpeg","size":-1,"inline":false}}"#)
    );
    assert!(e.save_image(&format!("{origin}/gallery/big/photo")));
    assert!(e.take_script_download().unwrap().contains(r#""filename":"image""#), "no extension: saved as image");

    let data = format!("data:image/png;base64,{PNG_1X1}");
    assert!(e.save_image(&data));
    assert_eq!(e.take_script_download().unwrap(), r#"{"url":"","filename":"image.png","mime":"image/png","size":70,"inline":true}"#);
    let bytes = e.take_script_download_bytes().unwrap();
    assert_eq!(&bytes[..4], b"\x89PNG");
    assert!(!e.save_image("javascript:alert(1)"));
}
