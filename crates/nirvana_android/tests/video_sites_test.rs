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
        page_title: None,
        parse_time_ms: 0.0,
        csp_policy: None,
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
