//! Scriptlet defusers injected into pages to prevent anti-adblock traps and script errors.

/// Generates a sovereign JavaScript defuser script injected before page scripts execute.
pub fn generate_defuser_script() -> &'static str {
    r#"
    (function() {
        // Google Analytics stubs. Pages pass a callback (`hitCallback`, `event_callback`)
        // and wait for it before following a link or sending a form, so call it back.
        var callBack = function(args) {
            for (var i = 0; i < args.length; i++) {
                var a = args[i];
                if (a && typeof a === 'object') {
                    if (typeof a.hitCallback === 'function') { setTimeout(a.hitCallback, 1); }
                    if (typeof a.event_callback === 'function') { setTimeout(a.event_callback, 1); }
                }
            }
        };
        window.ga = window.ga || function() { callBack(arguments); };
        window.gtag = window.gtag || function() { callBack(arguments); };
        window._gaq = window._gaq || [];
        if (!window._gaq.push) { window._gaq.push = function() {}; }
        window.google_tag_manager = window.google_tag_manager || {};

        // No-op Facebook Pixel stubs
        window.fbq = window.fbq || function() {};

        // Anti-adblock detection neutralizers
        window.__adblocker = false;
        window.canRunAds = true;
        window.isAdBlockActive = false;
    })();
    "#
}
