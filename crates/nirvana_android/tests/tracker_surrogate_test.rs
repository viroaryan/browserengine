//! Blocked tracker scripts run as harmless stand-ins, so pages that wait on their
//! callbacks keep working while nothing is requested from the tracker.

use nirvana_engine::engine::NirvanaEngine;

fn js(engine: &mut NirvanaEngine, expr: &str) -> String {
    engine.evaluate_js(expr).unwrap_or_default()
}

#[test]
fn blocked_analytics_script_still_calls_hit_callback() {
    let mut engine = NirvanaEngine::new(400, 400);
    engine.load_html(
        r#"<html><head>
        <script src="https://www.google-analytics.com/analytics.js"></script>
        <script>
            window.hit = 0;
            window.stub = typeof ga.create === 'function' && ga.loaded === true;
            ga('send', 'event', 'outbound', 'click', { hitCallback: function () { hit = 1; } });
        </script>
        </head><body>x</body></html>"#,
        None,
    );
    engine.render();
    engine.step_timers(20);
    assert_eq!(js(&mut engine, "window.stub"), "true");
    assert_eq!(js(&mut engine, "window.hit"), "1");
}

#[test]
fn dynamically_added_gtag_script_fires_load_and_event_callback() {
    let mut engine = NirvanaEngine::new(400, 400);
    engine.load_html(
        r#"<html><head><script>
            window.loaded = 0; window.failed = 0; window.cb = 0;
            window.dataLayer = [];
            function gtag() { dataLayer.push(arguments); }
            var s = document.createElement('script');
            s.src = 'https://www.googletagmanager.com/gtag/js?id=G-TEST';
            s.onload = function () {
                loaded = 1;
                gtag('event', 'signup', { event_callback: function () { cb = 1; } });
            };
            s.onerror = function () { failed = 1; };
            document.head.appendChild(s);
        </script></head><body>x</body></html>"#,
        None,
    );
    engine.render();
    engine.step_timers(20);
    assert_eq!(js(&mut engine, "window.loaded"), "1");
    assert_eq!(js(&mut engine, "window.failed"), "0");
    assert_eq!(js(&mut engine, "window.cb"), "1");
}

#[test]
fn blocked_adsense_push_does_not_throw() {
    let mut engine = NirvanaEngine::new(400, 400);
    engine.load_html(
        r#"<html><head>
        <script src="https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js?client=ca-pub-1"></script>
        <script>
            window.ok = 0;
            (adsbygoogle = window.adsbygoogle || []).push({});
            window.ok = adsbygoogle.loaded === true ? 1 : 0;
        </script></head><body>x</body></html>"#,
        None,
    );
    engine.render();
    assert_eq!(js(&mut engine, "window.ok"), "1");
}

#[test]
fn blocked_script_without_a_stand_in_runs_nothing() {
    let mut engine = NirvanaEngine::new(400, 400);
    engine.load_html(
        r#"<html><head><script>
            window.loaded = 0; window.failed = 0;
            var s = document.createElement('script');
            s.src = 'https://ad.doubleclick.net/ddm/adj/unknown.js';
            s.onload = function () { loaded = 1; };
            s.onerror = function () { failed = 1; };
            document.head.appendChild(s);
        </script></head><body>x</body></html>"#,
        None,
    );
    engine.render();
    engine.step_timers(20);
    assert_eq!(js(&mut engine, "window.loaded"), "0");
    assert_eq!(js(&mut engine, "window.failed"), "1");
}

#[test]
fn stand_in_lookup_matches_known_trackers_only() {
    use nirvana_adblock::script_surrogate;
    assert!(script_surrogate("www.google-analytics.com", "/analytics.js").is_some());
    assert!(script_surrogate("www.googletagmanager.com", "/gtm.js").is_some());
    assert!(script_surrogate("connect.facebook.net", "/en_US/fbevents.js").is_some());
    assert!(script_surrogate("example.com", "/analytics.js").is_none());
    assert!(script_surrogate("evilgoogle-analytics.com", "/analytics.js").is_none());
    assert!(script_surrogate("www.google-analytics.com", "/collect").is_none());
}
