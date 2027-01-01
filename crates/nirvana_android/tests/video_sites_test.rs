//! Video sites: embedded players (YouTube, Vimeo ...) take up their space, paint as a
//! player card and open the video on a tap; `<video>` elements on screen are reported to the
//! app for inline playback, with what the page wants from each.

use nirvana_engine::engine::{NirvanaEngine, PreparedNavigation};
use nirvana_gfx::display_list::DisplayCommand;
use nirvana_layout::LayoutBox;
use nirvana_url::Url;

fn page(url: &str, html: &str) -> NirvanaEngine {
    let mut e = NirvanaEngine::new(400, 800);
    e.apply_prepared_navigation(PreparedNavigation {
        final_url: Url::parse(url).unwrap(),
        dom: nirvana_html::parse_html(html),
        download: None,
        page_title: None,
        parse_time_ms: 0.0,
        csp_policy: None,
        cross_origin_isolated: false,
        raw_set_cookies: Vec::new(),
        external_stylesheets: Vec::new(),
        external_stylesheet_sources: Vec::new(),
        external_stylesheet_urls: Vec::new(),
        decoded_images: Vec::new(),
        animated_images: Vec::new(),
        ordered_scripts: Vec::new(),
        prefetched_modules: Vec::new(),
        loaded_web_fonts: Vec::new(),
        blocked_delta: 0,
        budget_truncations: Vec::new(),
        http_status: 200,
        load_breakdown: String::new(),
        script_downloads: None,
        late_web_fonts: None,
    });
    e.render();
    e
}

fn boxes(e: &NirvanaEngine, tag: &str) -> Vec<(f32, f32, f32, f32)> {
    fn walk(b: &LayoutBox, e: &NirvanaEngine, tag: &str, out: &mut Vec<(f32, f32, f32, f32)>) {
        if let Some(id) = b.node_id()
            && e.dom().unwrap().tag_name(id).is_some_and(|t| t.eq_ignore_ascii_case(tag))
        {
            let c = b.dimensions.content;
            out.push((c.x(), c.y(), c.width(), c.height()));
        }
        for ch in &b.children {
            walk(ch, e, tag, out);
        }
    }
    let mut out = Vec::new();
    walk(e.layout_root().unwrap(), e, tag, &mut out);
    out
}

const EMBEDS: &str = r#"<html><head><meta name="viewport" content="width=device-width"></head><body style="margin:0">
<iframe id="yt" width="560" height="315" src="https://www.youtube.com/embed/dQw4w9WgXcQ?start=30" title="Launch video"></iframe>
<iframe id="vimeo" src="https://player.vimeo.com/video/76979871"></iframe>
<div style="position:relative;padding-bottom:56.25%;height:0"><iframe style="position:absolute;top:0;left:0;width:100%;height:100%" src="https://www.youtube-nocookie.com/embed/abcDEF12345"></iframe></div>
<lite-youtube videoid="ogfYd705cRs" style="display:block;width:320px;height:180px"></lite-youtube>
<iframe src="https://ads.example/frame.html"></iframe>
</body></html>"#;

#[test]
fn embeds_take_their_space_even_without_size_attributes() {
    let e = page("https://blog.example/post", EMBEDS);
    let frames = boxes(&e, "iframe");
    assert_eq!(frames.len(), 4, "{frames:?}");
    // 560x315 fitted to the 400px phone width, keeping 16:9.
    assert_eq!((frames[0].2, frames[0].3), (400.0, 225.0));
    // No attributes: the HTML default of 300x150 (it used to collapse to nothing).
    assert_eq!((frames[1].2, frames[1].3), (300.0, 150.0));
    // The responsive wrapper's absolutely positioned frame fills it.
    assert_eq!(frames[2].2, 400.0);
    assert!((frames[2].3 - 225.0).abs() < 0.5, "{frames:?}");
}

#[test]
fn a_tap_on_an_embed_opens_the_video() {
    let e = page("https://blog.example/post", EMBEDS);
    let hit = e.hit_test(100.0, 100.0).expect("hit");
    assert_eq!(hit.tag, "embed");
    assert_eq!(hit.href.as_deref(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=30s"));
    let info = hit.text.unwrap();
    assert!(info.contains(r#""provider":"YouTube""#) && info.contains(r#""title":"Launch video""#), "{info}");

    let vimeo = boxes(&e, "iframe")[1];
    let hit = e.hit_test(vimeo.0 + 20.0, vimeo.1 + 20.0).unwrap();
    assert_eq!(hit.href.as_deref(), Some("https://vimeo.com/76979871"));

    let lite = boxes(&e, "lite-youtube")[0];
    let hit = e.hit_test(lite.0 + 20.0, lite.1 + 20.0).unwrap();
    assert_eq!(hit.tag, "embed");
    assert_eq!(hit.href.as_deref(), Some("https://www.youtube.com/watch?v=ogfYd705cRs"));

    // A frame that isn't a video player is not an embed.
    let ad = boxes(&e, "iframe")[3];
    assert_ne!(e.hit_test(ad.0 + 10.0, ad.1 + 10.0).unwrap().tag, "embed");
}

#[test]
fn embeds_paint_as_a_player_card() {
    let e = page("https://blog.example/post", EMBEDS);
    let list = e.display_list().expect("painted");
    let labels: Vec<&str> = list
        .commands
        .iter()
        .filter_map(|c| match c {
            DisplayCommand::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(labels.iter().any(|t| t.starts_with("YouTube · Launch video")), "{labels:?}");
    assert!(labels.contains(&"Vimeo"), "{labels:?}");
}

const VIDEOS: &str = r#"<html><head><meta name="viewport" content="width=device-width"></head><body style="margin:0">
<video id="hero" autoplay muted loop playsinline src="/media/hero.mp4" poster="/media/hero.jpg" style="display:block;width:400px;height:225px"></video>
<video id="clip" controls style="display:block;width:400px;height:225px"><source src="https://cdn.example/clip.webm" type="video/webm"></video>
<div style="height:2000px"></div>
<video id="far" autoplay muted src="far.mp4" style="display:block;width:400px;height:225px"></video>
</body></html>"#;

fn layer<'a>(json: &'a str, src: &str) -> Option<&'a str> {
    let at = json.find(&format!(r#""src":"{src}""#))?;
    let start = json[..at].rfind('{')?;
    let end = at + json[at..].find('}')?;
    Some(&json[start..=end])
}

#[test]
fn on_screen_videos_are_reported_for_inline_playback() {
    let mut e = page("https://site.example/home", VIDEOS);
    let json = e.video_layers_json();
    let hero = layer(&json, "https://site.example/media/hero.mp4").expect("hero on screen");
    assert!(hero.contains(r#""want":true"#) && hero.contains(r#""muted":true"#) && hero.contains(r#""loop":true"#), "{hero}");
    assert!(hero.contains(r#""poster":"https://site.example/media/hero.jpg""#), "{hero}");
    assert!(hero.contains(r#""x":0.0,"y":0.0,"w":400.0,"h":225.0"#), "{hero}");
    let clip = layer(&json, "https://cdn.example/clip.webm").expect("clip on screen");
    assert!(clip.contains(r#""want":false"#) && clip.contains(r#""controls":true"#), "{clip}");
    assert!(layer(&json, "https://site.example/far.mp4").is_none(), "off-screen video isn't reported");

    // The page pauses the hero: it no longer wants to play.
    e.evaluate_js("document.getElementById('hero').pause()").unwrap();
    let json = e.video_layers_json();
    assert!(layer(&json, "https://site.example/media/hero.mp4").unwrap().contains(r#""want":false"#));

    // Scrolled down, the far video shows up and the top ones are gone.
    e.scroll_to(0.0, 2300.0);
    let json = e.video_layers_json();
    assert!(layer(&json, "https://site.example/far.mp4").is_some(), "{json}");
    assert!(layer(&json, "https://site.example/media/hero.mp4").is_none(), "{json}");
}

#[test]
fn the_player_clock_reaches_the_page() {
    let mut e = page("https://site.example/home", VIDEOS);
    e.evaluate_js("window.ev = []; const v = document.getElementById('hero'); ['play','playing','timeupdate'].forEach(t => v.addEventListener(t, () => ev.push(t)));").unwrap();
    // The app's inline player reports it playing at 2.5s, naming the absolute address the
    // engine gave it.
    assert_eq!(
        e.evaluate_js("__nirvanaMediaTick(-1, 2.5, true, false, 'https://site.example/media/hero.mp4')").unwrap(),
        "true"
    );
    assert_eq!(e.evaluate_js("document.getElementById('hero').currentTime").unwrap(), "2.5");
    assert_eq!(e.evaluate_js("document.getElementById('hero').paused").unwrap(), "false");
    assert!(e.evaluate_js("ev.join()").unwrap().contains("playing"));
}

#[test]
fn layers_carry_page_positions_so_players_follow_a_scroll() {
    let mut e = page("https://site.example/home", VIDEOS);
    e.scroll_to(0.0, 100.0);
    let json = e.video_layers_json();
    assert!(json.starts_with(r#"{"scale":1.0000,"sx":0.00,"sy":100.00,"layers":["#), "{json}");
    let hero = layer(&json, "https://site.example/media/hero.mp4").expect("hero still partly on screen");
    // Screen position is the page position less the scroll; the page position stays put.
    assert!(hero.contains(r#""y":-100.0"#) && hero.contains(r#""dx":0.00,"dy":0.00"#), "{hero}");
    assert!(hero.contains(r#""ready":true"#), "a plain file is always ready: {hero}");
}

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(body);
    b
}

/// A fragmented MP4 video: an init segment (track 1, 1000 ticks a second) and one
/// two-second fragment.
fn fmp4() -> Vec<u8> {
    let tkhd = [&[0u8; 4][..], &[0u8; 8], &1u32.to_be_bytes(), &[0u8; 64]].concat();
    let mdhd = [&[0u8; 4][..], &[0u8; 8], &1000u32.to_be_bytes(), &0u32.to_be_bytes(), &[0u8; 4]].concat();
    let trak = mp4_box(b"trak", &[mp4_box(b"tkhd", &tkhd), mp4_box(b"mdia", &mp4_box(b"mdhd", &mdhd))].concat());
    let init = [mp4_box(b"ftyp", b"isom\0\0\0\0isomiso6"), mp4_box(b"moov", &trak)].concat();
    let tfhd = [&0x08u32.to_be_bytes()[..], &1u32.to_be_bytes(), &1000u32.to_be_bytes()].concat();
    let tfdt = [&[0u8; 4][..], &0u32.to_be_bytes()].concat();
    let trun = [&0u32.to_be_bytes()[..], &2u32.to_be_bytes()].concat();
    let traf = mp4_box(b"traf", &[mp4_box(b"tfhd", &tfhd), mp4_box(b"tfdt", &tfdt), mp4_box(b"trun", &trun)].concat());
    let frag = [mp4_box(b"moof", &traf), mp4_box(b"mdat", &[0u8; 32])].concat();
    [init, frag].concat()
}

#[test]
fn a_streaming_player_is_reported_once_it_has_video() {
    let mut e = page(
        "https://site.example/feed",
        r#"<html><head><meta name="viewport" content="width=device-width"></head><body style="margin:0">
<video id="feed" autoplay muted playsinline style="display:block;width:400px;height:225px"></video></body></html>"#,
    );
    e.evaluate_js(
        "window.ms = new MediaSource(); const v = document.getElementById('feed'); v.src = URL.createObjectURL(ms);\
         ms.addEventListener('sourceopen', () => { window.sb = ms.addSourceBuffer('video/mp4; codecs=\"avc1.42E01E\"'); });",
    )
    .unwrap();
    for _ in 0..5 {
        e.step_timers(16);
    }
    let json = e.video_layers_json();
    let at = json.find(r#""src":"mse:"#).unwrap_or_else(|| panic!("streaming video listed: {json}"));
    let feed = &json[json[..at].rfind('{').unwrap()..];
    assert!(feed.contains(r#""ready":false"#), "nothing appended yet: {feed}");

    let bytes = fmp4().iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    e.evaluate_js(&format!("sb.appendBuffer(new Uint8Array([{bytes}]))")).unwrap();
    for _ in 0..5 {
        e.step_timers(16);
    }
    assert_eq!(e.evaluate_js("sb.buffered.length ? sb.buffered.end(0) : -1").unwrap(), "2");
    let json = e.video_layers_json();
    let at = json.find(r#""src":"mse:"#).expect("still listed");
    let feed = &json[json[..at].rfind('{').unwrap()..];
    assert!(feed.contains(r#""ready":true,"vtrack":0,"vmime":"video/mp4; codecs=\"avc1.42E01E\"""#), "{feed}");
    assert!(feed.contains(r#""want":true"#) && feed.contains(r#""muted":true"#), "{feed}");
}
