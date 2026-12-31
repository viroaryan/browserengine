//! Canvas pixel read-back. `getImageData` used to return transparent pixels whatever was
//! drawn, `putImageData` did nothing and `toDataURL` gave "data:,". They now go through
//! the engine's canvas renderer, and a canvas that drew another origin's image can't be read.

use std::io::{Read, Write};

use nirvana_engine::engine::NirvanaEngine;

/// Serves `page` at `/` (404 for anything else) until the test ends.
fn serve(page: String) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            s.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
            let mut data = Vec::new();
            let mut buf = [0u8; 2048];
            while let Ok(n) = s.read(&mut buf) {
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let line = String::from_utf8_lossy(&data).lines().next().unwrap_or("").to_string();
            let resp = if line.starts_with("GET / ") {
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len())
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
            };
            let _ = s.write_all(resp.as_bytes());
        }
    });
    port
}

fn page() -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 300);
    e.load_html("<html><body><canvas id=c width=40 height=30></canvas></body></html>", None);
    e.render();
    e
}

fn js(e: &mut NirvanaEngine, code: &str) -> String {
    let out = e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err}"));
    out.trim_matches('"').to_string()
}

#[test]
fn get_image_data_reads_what_was_drawn() {
    let mut e = page();
    let px = js(
        &mut e,
        "var x = document.getElementById('c').getContext('2d');
         x.fillStyle = 'rgb(255,0,0)'; x.fillRect(10, 10, 20, 10);
         x.fillStyle = 'rgba(0,0,255,0.5)'; x.fillRect(0, 0, 5, 5);
         var a = x.getImageData(15, 15, 1, 1).data, b = x.getImageData(2, 25, 1, 1).data,
             c = x.getImageData(1, 1, 1, 1).data;
         [a[0],a[1],a[2],a[3], b[3], c[2], c[3]].join(',')",
    );
    let v: Vec<i32> = px.split(',').map(|s| s.parse().unwrap()).collect();
    assert_eq!(&v[..5], &[255, 0, 0, 255, 0], "{px}");
    assert!((v[5] - 255).abs() <= 1 && (v[6] - 128).abs() <= 1, "straight alpha for half-blue: {px}");
}

#[test]
fn get_image_data_outside_the_canvas_and_bad_sizes() {
    let mut e = page();
    let out = js(
        &mut e,
        "var x = document.getElementById('c').getContext('2d');
         x.fillStyle = '#0f0'; x.fillRect(0, 0, 40, 30);
         var d = x.getImageData(38, 28, 4, 4);
         var err = ''; try { x.getImageData(0, 0, 0, 5); } catch (e) { err = e.name; }
         var neg = x.getImageData(10, 10, -2, -2);
         [d.width, d.height, d.data[1], d.data[3], d.data[(3*4+3)*4+3], err, neg.width, neg.data[1]].join(',')",
    );
    assert_eq!(out, "4,4,255,255,0,IndexSizeError,2,255");
}

#[test]
fn put_image_data_round_trips_and_honours_the_dirty_rect() {
    let mut e = page();
    let out = js(
        &mut e,
        "var x = document.getElementById('c').getContext('2d');
         var img = x.createImageData(4, 4);
         for (var i = 0; i < img.data.length; i += 4) { img.data[i] = 10; img.data[i+1] = 200; img.data[i+2] = 30; img.data[i+3] = 255; }
         x.setTransform(2, 0, 0, 2, 50, 50); x.globalAlpha = 0.1; // ignored by putImageData
         x.putImageData(img, 5, 5);
         x.putImageData(img, 20, 20, 1, 1, 2, 2);
         var a = x.getImageData(5, 5, 1, 1).data, b = x.getImageData(20, 20, 1, 1).data,
             c = x.getImageData(21, 21, 1, 1).data, d = x.getImageData(23, 23, 1, 1).data;
         [a[0],a[1],a[2],a[3], b[3], c[1], d[3]].join(',')",
    );
    assert_eq!(out, "10,200,30,255,0,200,0");
}

#[test]
fn to_data_url_is_a_real_png() {
    let mut e = page();
    let out = js(
        &mut e,
        "var c = document.getElementById('c'), x = c.getContext('2d');
         x.fillRect(0, 0, 10, 10); c.toDataURL('image/jpeg').slice(0, 40)",
    );
    assert!(out.starts_with("data:image/png;base64,iVBORw0KGgo"), "{out}");
}

#[test]
fn another_origins_image_taints_the_canvas() {
    // The page is on 127.0.0.1; `localhost` on the same port is another origin.
    let port = serve(String::new());
    let html = format!(
        "<html><body><img id=far src='http://localhost:{port}/pic.png'><img id=near src='/local.png'>\
         <canvas id=c width=40 height=30></canvas></body></html>"
    );
    let port = serve(html);
    let mut e = NirvanaEngine::new(400, 300);
    e.navigate(&format!("http://127.0.0.1:{port}/")).expect("page loads");
    let out = js(
        &mut e,
        "var c = document.getElementById('c'), x = c.getContext('2d');
         x.drawImage(document.getElementById('near'), 0, 0);
         var ok = x.getImageData(0, 0, 1, 1).width;
         x.drawImage(document.getElementById('far'), 0, 0);
         var r = [];
         try { x.getImageData(0, 0, 1, 1); r.push('read'); } catch (e) { r.push(e.name); }
         try { c.toDataURL(); r.push('url'); } catch (e) { r.push(e.name); }
         var p = document.createElement('canvas').getContext('2d');
         p.fillStyle = p.createPattern(document.getElementById('far'), 'repeat');
         try { p.getImageData(0, 0, 1, 1); r.push('pattern'); } catch (e) { r.push(e.name); }
         ok + ',' + r.join(',')",
    );
    assert_eq!(out, "1,SecurityError,SecurityError,SecurityError");
}
