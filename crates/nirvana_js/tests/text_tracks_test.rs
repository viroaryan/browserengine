//! Text tracks for script: `<track>` loads WebVTT, `addTextTrack` / `VTTCue` work, and the
//! active cues follow `currentTime` with `enter`, `exit` and `cuechange`. Before,
//! `textTracks` was always an empty array and `addTextTrack` returned a dead object.

use nirvana_js::{JsRuntime, StorageBackend};
use nirvana_net::cookie::CookieJar;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::time::{Duration, Instant};

const VTT: &str = "WEBVTT\n\nNOTE a comment\n\nintro\n00:00:01.000 --> 00:00:03.500 align:start line:10%\nHello <b>there</b>\n\n00:00:03.000 --> 00:00:05.000\nSecond\nline two\n";

fn serve() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = req.split(' ').nth(1).unwrap_or("").to_string();
            let (status, body) = if path == "/subs.vtt" { ("200 OK", VTT) } else { ("404 Not Found", "") };
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: text/vtt\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    port
}

fn page(port: u16) -> JsRuntime {
    let mut rt = JsRuntime::with_storage_and_cookies(
        Rc::new(RefCell::new(StorageBackend::new())),
        &format!("http://127.0.0.1:{port}"),
        Rc::new(RefCell::new(CookieJar::new())),
        &format!("http://127.0.0.1:{port}/watch"),
    );
    rt.bind_dom(Rc::new(RefCell::new(nirvana_html::parse_html(
        "<video id=v src=/movie.mp4><track id=en src=/subs.vtt kind=subtitles srclang=en label=English default><track id=bad src=/none.vtt kind=captions></video>",
    ))))
    .unwrap();
    rt
}

fn wait(rt: &mut JsRuntime, cond: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let _ = rt.pump_network();
        let _ = rt.step_timers(16);
        let out = rt.eval(cond).unwrap_or_default().trim_matches('"').to_string();
        if out != "false" && !out.is_empty() {
            return out;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    "timeout".into()
}

fn eval(rt: &mut JsRuntime, code: &str) -> String {
    rt.eval(code).unwrap_or_else(|e| panic!("{code}: {e}")).trim_matches('"').to_string()
}

#[test]
fn track_elements_load_webvtt_and_cues_follow_the_clock() {
    let port = serve();
    let mut rt = page(port);
    eval(&mut rt, "var v = document.getElementById('v'), en = document.getElementById('en'), log = [];
        en.addEventListener('load', function () { log.push('load'); });
        document.getElementById('bad').addEventListener('error', function () { log.push('bad-error'); });");
    assert_eq!(
        eval(&mut rt, "var tt = v.textTracks; [tt.length, tt[0].kind, tt[0].language, tt[0].label, tt[0].mode, tt[1].mode, en.track === tt[0]].join()"),
        "2,subtitles,en,English,showing,disabled,true"
    );
    assert_eq!(wait(&mut rt, "en.readyState === 2 && log.join()"), "load");
    assert_eq!(
        eval(&mut rt, "var t = en.track, c = t.cues; [c.length, c[0].id, c[0].startTime, c[0].endTime, c[0].align, c[0].line, c[1].text.split('\\n').length, c.getCueById('intro') === c[0]].join()"),
        "2,intro,1,3.5,start,10,2,true"
    );
    eval(&mut rt, "var t = en.track, ev = []; t.oncuechange = function () { var ids = []; for (var i = 0; i < t.activeCues.length; i++) ids.push(t.activeCues[i].id || 'x'); ev.push('change:' + ids.join('+')); };
        t.cues[0].onenter = function () { ev.push('enter-intro'); }; t.cues[0].onexit = function () { ev.push('exit-intro'); };");
    eval(&mut rt, "v.currentTime = 2;");
    eval(&mut rt, "v.currentTime = 3.2;");
    eval(&mut rt, "v.currentTime = 4;");
    assert_eq!(eval(&mut rt, "ev.join(' ')"), "enter-intro change:intro change:intro+x exit-intro change:x");
    // A track that can't load reports error; disabled tracks have no cue lists.
    eval(&mut rt, "document.getElementById('bad').track.mode = 'hidden';");
    assert_eq!(wait(&mut rt, "log.indexOf('bad-error') >= 0"), "true");
    assert_eq!(eval(&mut rt, "en.track.mode = 'disabled'; String(en.track.cues) + ',' + String(en.track.activeCues)"), "null,null");
}

#[test]
fn script_tracks_and_cues() {
    let port = serve();
    let mut rt = page(port);
    assert_eq!(
        eval(&mut rt, "var v = document.getElementById('v'); var t = v.addTextTrack('metadata', 'chapters', 'hi');
          t.addCue(new VTTCue(5, 6, 'b')); t.addCue(new VTTCue(1, 2, 'a'));
          [v.textTracks.length, t.mode, t.cues.length, t.cues[0].text, t.cues[0].track === t, t.cues[0] instanceof TextTrackCue].join()"),
        "3,hidden,2,a,true,true"
    );
    assert_eq!(eval(&mut rt, "var c = t.cues[0]; t.removeCue(c); try { t.removeCue(c); 'no' } catch (e) { e.name + ',' + t.cues.length }"), "NotFoundError,1");
    assert_eq!(eval(&mut rt, "try { v.addTextTrack('bogus'); 'no' } catch (e) { e.name }"), "TypeError");
    assert_eq!(eval(&mut rt, "__nirvanaParseVtt('not vtt') === null"), "true");
}
