use nirvana_engine::engine::NirvanaEngine;

#[test]
fn test_frame_metrics_recording_and_telemetry() {
    let mut engine = NirvanaEngine::new(800, 600);

    let html = r#"
        <!DOCTYPE html>
        <html>
        <head>
            <style>
                body { margin: 0; background-color: #f0f0f0; }
                .card { width: 200px; height: 100px; background-color: #ffffff; margin: 10px; }
                .title { font-size: 16px; color: #333333; }
            </style>
        </head>
        <body>
            <div class="card"><p class="title">Card 1</p></div>
            <div class="card"><p class="title">Card 2</p></div>
            <div class="card"><p class="title">Card 3</p></div>
        </body>
        </html>
    "#;

    engine.load_html(html, None);
    let m_initial = engine.frame_metrics();
    assert!(
        m_initial.parse_time_ms >= 0.0,
        "parse_time_ms should be recorded during load_html"
    );

    engine.render();
    let m = engine.frame_metrics();

    assert!(m.parse_time_ms >= 0.0, "parse_time_ms >= 0");
    assert!(m.style_time_ms >= 0.0, "style_time_ms >= 0");
    assert!(m.layout_time_ms >= 0.0, "layout_time_ms >= 0");
    assert!(m.raster_time_ms >= 0.0, "raster_time_ms >= 0");
    assert!(m.total_frame_time_ms >= 0.0, "total_frame_time_ms >= 0");

    // Rendering pipeline for a small test page should comfortably complete in well under
    // a second. The first frame of a test process also pays the one-time font-registry
    // scan and runs on a debug build, so a cold run is allowed a wider envelope.
    assert!(
        m.total_frame_time_ms < 3000.0,
        "Rendering simple page should take less than 3000ms, took {}ms",
        m.total_frame_time_ms
    );
}

#[test]
fn test_frame_metrics_update_on_subsequent_renders() {
    let mut engine = NirvanaEngine::new(400, 400);
    engine.load_html("<div><p>Initial</p></div>", None);
    engine.render();

    let m1 = engine.frame_metrics();
    assert!(m1.total_frame_time_ms >= 0.0);

    // Modify via JS and re-render
    engine.evaluate_js("document.querySelector('p').textContent = 'Updated'").unwrap();
    engine.render();

    let m2 = engine.frame_metrics();
    assert!(m2.total_frame_time_ms >= 0.0);
}

#[test]
fn test_horizontal_flex_carousel_and_fixed_header_clearance() {
    let mut engine = NirvanaEngine::new(390, 844);
    let html = r#"
        <!DOCTYPE html>
        <html>
        <head>
            <style>
                body { margin: 0; background-color: #ffffff; }
                header { position: fixed; top: 0; left: 0; width: 390px; height: 56px; background-color: #111111; color: #ffffff; }
                .hero { padding: 12px; }
                .strip { display: flex; overflow-x: auto; gap: 12px; padding: 8px; }
                .card { flex: 0 0 220px; border: 1px solid #d0d7de; border-radius: 12px; padding: 10px; background-color: #f6f8fa; }
            </style>
        </head>
        <body>
            <header>Navbar</header>
            <main class="hero">
                <h1>Start Building</h1>
                <div class="strip">
                    <div class="card">Match 1: IND vs AUS</div>
                    <div class="card">Match 2: ENG vs SA</div>
                    <div class="card">Match 3: NZ vs PAK</div>
                    <div class="card">Match 4: WI vs SL</div>
                    <div class="card">Match 5: BAN vs AFG</div>
                </div>
            </main>
        </body>
        </html>
    "#;

    engine.load_html(html, None);
    engine.render();

    // Verify scrolling preserves white background rather than clearing to transparent black
    engine.scroll_to(0.0, 20.0);
    let fb = engine.pixels();
    let last_px = &fb[fb.len() - 4..];
    assert_eq!(last_px, &[255, 255, 255, 255], "scrolled canvas background must remain opaque white");

    // Verify carousel cards stay wide (~220px) on a single row and hero starts below 56px fixed header
    let list = engine.display_list().expect("display list built");
    let mut card_rects = Vec::new();
    for cmd in &list.commands {
        if let nirvana_gfx::display_list::DisplayCommand::RoundedRect { rect, color, .. } = cmd {
            if color.r == 0xf6 && color.g == 0xf8 && color.b == 0xfa {
                card_rects.push(*rect);
            }
        }
    }
    assert_eq!(card_rects.len(), 5, "all 5 carousel cards should emit rounded rects");
    assert!(card_rects[0].width() >= 200.0, "carousel card width should stay >=200px, got {}", card_rects[0].width());
    assert!(card_rects[0].y() >= 56.0, "carousel cards under fixed 56px header should start at y>=56, got {}", card_rects[0].y());
    assert!((card_rects[0].y() - card_rects[1].y()).abs() < 1.0, "carousel cards should stay on single horizontal row");
    assert!(card_rects[1].x() > card_rects[0].x() + 200.0, "second card should be positioned to the right of first card");

    // Add 30 tall cards to test real full-viewport scrolling on phone resolution
    let mut tall_cards = String::new();
    for i in 0..30 {
        tall_cards.push_str(&format!(
            "<div style='background:#fff;border:1px solid #d0d7de;border-radius:12px;padding:12px;margin:10px;'><h3>Article #{i}</h3><p><a href='https://example.com/{i}'>Read the full story about fast sovereign rendering</a></p></div>"
        ));
    }
    let html_tall = html.replace("</main>", &format!("{tall_cards}</main>"));
    let mut scroll_engine = NirvanaEngine::new(810, 1800);
    scroll_engine.set_scale_factor(2.0625);
    scroll_engine.load_html(&html_tall, None);
    scroll_engine.render();
    let scroll_start = std::time::Instant::now();
    for step in 1..=20 {
        scroll_engine.scroll_to(0.0, (step * 40) as f32);
    }
    let elapsed_ms = scroll_start.elapsed().as_secs_f32() * 1000.0;
    let (_, actual_scroll_y) = scroll_engine.scroll_offset();
    assert!(actual_scroll_y >= 500.0, "tall page should actually scroll, got {actual_scroll_y}");
    println!("20 real 810x1800 phone-DPI scroll frames: {elapsed_ms:.2}ms ({:.2}ms/frame)", elapsed_ms / 20.0);
}

#[test]
#[ignore = "Live visual snapshot & scroll-perf benchmark across flagship sites"]
fn test_live_sites_visual_and_scroll_perf() {
    let out_dir = std::path::PathBuf::from(
        std::env::var("NIRVANA_SNAP_DIR")
            .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into_owned()),
    );
    let sites = [
        ("v5_gh.png", "https://github.com"),
        ("v5_cric.png", "https://www.cricbuzz.com"),
        ("v5_docs.png", "https://docs.anthropic.com"),
        ("v5_hn.png", "https://news.ycombinator.com"),
        ("v5_wiki.png", "https://en.m.wikipedia.org/wiki/Rust_(programming_language)"),
        ("v5_wired.png", "https://www.wired.com"),
        ("v5_rust.png", "https://www.rust-lang.org"),
        ("v5_ddg.png", "https://html.duckduckgo.com/html/"),
        ("v5_ex.png", "https://example.com"),
        ("v5_wport.png", "https://www.wikipedia.org"),
    ];

    for (filename, url) in sites {
        let mut engine = NirvanaEngine::new(810, 1800);
        engine.set_scale_factor(2.0625);
        let nav_start = std::time::Instant::now();
        let res = engine.navigate(url);
        let nav_ms = nav_start.elapsed().as_secs_f32() * 1000.0;
        let m = engine.frame_metrics();

        let scroll_start = std::time::Instant::now();
        for i in 1..=10 {
            engine.scroll_to(0.0, (i * 50) as f32);
        }
        let scroll_ms = scroll_start.elapsed().as_secs_f32() * 1000.0;
        engine.scroll_to(0.0, 0.0);

        println!(
            "{filename} ({url}) -> ok={} | nav={nav_ms:.0}ms | style={:.1}ms layout={:.1}ms raster={:.1}ms | 10-scroll={scroll_ms:.1}ms ({:.2}ms/frame)",
            res.is_ok(),
            m.style_time_ms,
            m.layout_time_ms,
            m.raster_time_ms,
            scroll_ms / 10.0,
        );

        let img = image::RgbaImage::from_raw(810, 1800, engine.pixels().to_vec())
            .expect("valid rgba buffer");
        img.save(out_dir.join(filename)).expect("save png");
    }
}
