//! Media Queries 4 evaluation: nesting, `not`, `and`/`or`, user preferences.

use nirvana_css::parser::media_text_matches as m;

#[test]
fn media_queries_follow_level_4_grammar_and_user_preferences() {
    // One test: the colour-scheme flag is process-wide.
    nirvana_css::set_prefers_dark(false);
    assert!(m(""));
    assert!(m("screen"));
    assert!(!m("print"));
    assert!(m("screen and (max-width: 600px)"));
    assert!(!m("screen and (min-width: 768px)"));
    assert!(m("not print"));
    assert!(!m("(prefers-color-scheme: dark)"));
    assert!(m("(prefers-color-scheme: light)"));
    assert!(!m("(prefers-contrast: more)"));
    assert!(m("(prefers-contrast: no-preference)"));
    assert!(m("(not (prefers-color-scheme: dark)) and (not (prefers-contrast: more))"));
    assert!(m("(prefers-color-scheme: dark) or (max-width: 600px)"));
    assert!(m("print, screen"));

    nirvana_css::set_prefers_dark(true);
    // lobste.rs system-system.css
    assert!(m("(prefers-color-scheme: dark) and (not (prefers-contrast: more))"));
    assert!(!m("(prefers-color-scheme: dark) and (prefers-contrast: more)"));
    assert!(!m("(not (prefers-color-scheme: dark)) and (prefers-contrast: more)"));
    assert!(!m("(prefers-color-scheme: light)"));
    nirvana_css::set_prefers_dark(false);
}
