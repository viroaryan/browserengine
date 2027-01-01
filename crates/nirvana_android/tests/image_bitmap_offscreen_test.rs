//! `OffscreenCanvas`, `createImageBitmap` and `ImageBitmap` are real: bitmaps are
//! snapshots the engine keeps as images, so drawing and reading them back show pixels.
use nirvana_engine::engine::NirvanaEngine;

fn eval(e: &mut NirvanaEngine, code: &str) -> String {
    e.evaluate_js(code).unwrap_or_else(|err| panic!("{code}: {err:?}"))
}

fn engine() -> NirvanaEngine {
    // A file page (not about:blank), so images load as on a real site.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("nirvana_bitmap_{}_{n}.html", std::process::id()));
    std::fs::write(
        &path,
        "<html><head><meta name=viewport content='width=device-width,initial-scale=1'><style>body{margin:0}canvas{display:block}</style></head>\
         <body><canvas id=c width=40 height=40></canvas></body></html>",
    )
    .unwrap();
    let mut e = NirvanaEngine::new(200, 200);
    e.set_background_image_loading(true);
    e.navigate(&format!("file://{}", path.display())).unwrap();
    e.render();
    eval(&mut e, "window.px = function (ctx, x, y) { return Array.from(ctx.getImageData(x, y, 1, 1).data).join(','); }; ''");
    e
}

/// Runs `code` (which sets `window.out`) and the timers and promises it waits on.
fn settle(e: &mut NirvanaEngine, code: &str) -> String {
    eval(e, &format!("window.out = 'pending'; (async function () {{ {code} }})().catch(function (err) {{ window.out = 'error: ' + err.name + ' ' + err.message; }}); ''"));
    for _ in 0..200 {
        e.step_timers(16);
        // Image loads (a blob URL's too) finish in frames.
        e.render();
        if eval(e, "String(window.out)") != "pending" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    eval(e, "String(window.out)")
}

#[test]
fn offscreen_canvas_draws_into_a_page_canvas() {
    let mut e = engine();
    let got = settle(&mut e, "
        var off = new OffscreenCanvas(20, 20), o = off.getContext('2d');
        o.fillStyle = 'rgb(255,0,0)'; o.fillRect(0, 0, 20, 20);
        var ctx = document.getElementById('c').getContext('2d');
        ctx.drawImage(off, 10, 10);
        window.out = [px(ctx, 15, 15), px(ctx, 5, 5), off.width, String(off), 'transferControlToOffscreen' in document.getElementById('c')].join(' | ');");
    assert_eq!(got, "255,0,0,255 | 0,0,0,0 | 20 | [object OffscreenCanvas] | false");
}

#[test]
fn image_bitmaps_are_snapshots() {
    let mut e = engine();
    let got = settle(&mut e, "
        var off = new OffscreenCanvas(10, 10), o = off.getContext('2d');
        o.fillStyle = 'rgb(0,0,255)'; o.fillRect(0, 0, 10, 10);
        var bm = await createImageBitmap(off);
        // Changing the source afterwards leaves the bitmap as it was.
        o.fillStyle = 'rgb(0,255,0)'; o.fillRect(0, 0, 10, 10);
        var ctx = document.getElementById('c').getContext('2d');
        ctx.drawImage(bm, 0, 0);
        ctx.drawImage(off, 20, 0);
        var sizes = bm.width + 'x' + bm.height;
        bm.close();
        var threw = 'no';
        try { ctx.drawImage(bm, 0, 0); } catch (err) { threw = err.name; }
        window.out = [px(ctx, 5, 5), px(ctx, 25, 5), sizes, bm.width, threw, bm instanceof ImageBitmap].join(' | ');");
    assert_eq!(got, "0,0,255,255 | 0,255,0,255 | 10x10 | 0 | InvalidStateError | true");
}

#[test]
fn bitmaps_from_image_data_and_canvas_crops_with_resize() {
    let mut e = engine();
    let got = settle(&mut e, "
        var d = new ImageData(2, 2);
        for (var i = 0; i < 16; i += 4) { d.data[i] = 200; d.data[i + 3] = 255; }
        var big = await createImageBitmap(d, { resizeWidth: 8, resizeHeight: 8, resizeQuality: 'pixelated' });
        var src = document.createElement('canvas'); src.width = 20; src.height = 20;
        var s = src.getContext('2d');
        s.fillStyle = 'rgb(0,0,0)'; s.fillRect(0, 0, 20, 20);
        s.fillStyle = 'rgb(255,255,0)'; s.fillRect(10, 10, 10, 10);
        var crop = await createImageBitmap(src, 10, 10, 10, 10);
        var ctx = document.getElementById('c').getContext('2d');
        ctx.drawImage(big, 0, 0);
        ctx.drawImage(crop, 20, 20);
        var bad = 'no';
        try { await createImageBitmap(src, 0, 0, 0, 5); } catch (err) { bad = err.name; }
        window.out = [big.width, px(ctx, 7, 7), crop.width, px(ctx, 21, 21), px(ctx, 29, 29), bad].join(' | ');");
    assert_eq!(got, "8 | 200,0,0,255 | 10 | 255,255,0,255 | 255,255,0,255 | RangeError");
}

#[test]
fn transfer_and_convert_to_blob() {
    let mut e = engine();
    let got = settle(&mut e, "
        var off = new OffscreenCanvas(4, 4), o = off.getContext('2d');
        o.fillStyle = 'rgb(9,9,9)'; o.fillRect(0, 0, 4, 4);
        var blob = await off.convertToBlob();
        var bm = off.transferToImageBitmap();
        var ctx = document.getElementById('c').getContext('2d');
        ctx.drawImage(bm, 0, 0);
        ctx.drawImage(off, 10, 0);
        window.out = [blob.type, blob.size > 50, px(ctx, 1, 1), px(ctx, 11, 1)].join(' | ');");
    assert_eq!(got, "image/png | true | 9,9,9,255 | 0,0,0,0");
}

#[test]
fn a_buffer_canvas_made_later_still_shows_in_the_first_frame() {
    // The page canvas gets its context before the buffer canvas exists, so it comes
    // first in page order; the engine now paints the buffer first.
    let mut e = engine();
    eval(&mut e, "
        var ctx = document.getElementById('c').getContext('2d');
        var buf = document.createElement('canvas'); buf.width = 40; buf.height = 40;
        var b = buf.getContext('2d'); b.fillStyle = 'rgb(0,200,0)'; b.fillRect(0, 0, 40, 40);
        ctx.drawImage(buf, 0, 0); ''");
    e.render();
    let px = e.pixels();
    let i = (20 * 200 + 20) * 4;
    assert_eq!(&px[i..i + 3], &[0, 200, 0], "the buffer's pixels are on screen in the first frame");
}

#[test]
fn bitmap_from_a_blob() {
    let mut e = engine();
    let got = settle(&mut e, "
        var off = new OffscreenCanvas(6, 6), o = off.getContext('2d');
        o.fillStyle = 'rgb(255,128,0)'; o.fillRect(0, 0, 6, 6);
        var blob = await off.convertToBlob();
        var bm = await createImageBitmap(blob);
        var ctx = document.getElementById('c').getContext('2d');
        ctx.drawImage(bm, 0, 0);
        window.out = [bm.width, px(ctx, 2, 2)].join(' | ');");
    assert_eq!(got, "6 | 255,128,0,255");
}

#[test]
fn blob_url_images_load() {
    // Before: an <img> with a blob: URL (an upload preview, a generated image) never
    // loaded; it fired `error` and showed nothing.
    let mut e = engine();
    let got = settle(&mut e, "
        var off = new OffscreenCanvas(5, 3); off.getContext('2d').fillRect(0, 0, 5, 3);
        var blob = await off.convertToBlob();
        var img = document.createElement('img');
        await new Promise(function (ok, bad) { img.onload = ok; img.onerror = function () { bad(new Error('img error')); }; img.src = URL.createObjectURL(blob); document.body.appendChild(img); });
        window.out = img.naturalWidth + 'x' + img.naturalHeight;");
    assert_eq!(got, "5x3");
}
