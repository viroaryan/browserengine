//! Generic families must resolve to the same faces Chrome uses on this platform.
//! These checks run only where the platform's stock fonts are installed.

use nirvana_font::resolve_font;

#[cfg(target_os = "windows")]
fn family(css: &str, weight: u16, italic: bool) -> (String, u16, bool) {
    let r = resolve_font(&[css.to_string()], weight, italic);
    (r.face.family.clone(), r.face.weight, r.face.italic)
}

#[cfg(target_os = "windows")]
fn has(file: &str) -> bool {
    std::path::Path::new(r"C:\Windows\Fonts").join(file).exists()
}

#[cfg(target_os = "windows")]
#[test]
fn windows_generics_match_chrome() {
    if has("times.ttf") {
        assert_eq!(family("serif", 400, false).0, "Times New Roman");
        assert_eq!(family("Times", 400, false).0, "Times New Roman", "Times substitutes");
        let bold_italic = family("serif", 700, true);
        assert_eq!(bold_italic, ("Times New Roman".to_string(), 700, true), "timesbi.ttf");
        assert!(family("serif", 400, true).2, "timesi.ttf provides a real italic");
    }
    if has("arial.ttf") {
        assert_eq!(family("sans-serif", 400, false).0, "Arial");
        assert_eq!(family("Helvetica", 400, false).0, "Arial", "Helvetica substitutes");
        assert!(family("Arial", 400, true).2, "ariali.ttf provides a real italic");
    }
    if has("consola.ttf") {
        assert_eq!(family("monospace", 400, false).0, "Consolas");
    }
    if has("cour.ttf") {
        assert_eq!(family("Courier New", 400, false).0, "Courier New");
        assert_eq!(family("Courier", 700, false).1, 700, "courbd.ttf");
    }
}

#[test]
fn unknown_family_still_resolves() {
    let r = resolve_font(&["NoSuchFamilyAnywhere".to_string()], 400, false);
    assert!(!r.face.family.is_empty());
}
