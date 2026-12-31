//! Download filenames come from the server (`Content-Disposition`), the page (`<a download>`)
//! or the URL; all three are untrusted. These cover what must never reach the disk or the
//! download list as given.

use nirvana_ipc::downloads::{
    MAX_FILENAME_BYTES, is_potentially_dangerous_filename, parse_content_disposition, resolve_download_filename,
    sanitize_filename,
};

#[test]
fn directory_parts_are_dropped_from_every_source() {
    for raw in ["../../etc/passwd", "..\\..\\Windows\\win.ini", "/abs/path/x.txt", "a/b\\c.txt", "....//x.txt"] {
        let s = sanitize_filename(raw);
        assert!(!s.contains('/') && !s.contains('\\') && !s.starts_with('.'), "{raw} -> {s}");
    }
    assert_eq!(resolve_download_filename("https://a.test/dl", Some("attachment; filename=\"../../x.pdf\""), None, None), "x.pdf");
    assert_eq!(
        resolve_download_filename("https://a.test/dl", Some("attachment; filename*=UTF-8''..%2F..%2Fx.pdf"), None, None),
        "x.pdf"
    );
    assert_eq!(resolve_download_filename("https://a.test/a/..%2F..%2Fsecret.txt", None, None, None), "secret.txt");
}

#[test]
fn direction_overrides_cannot_disguise_an_extension() {
    // "invoice\u{202E}fdp.apk" shows as "invoiceapk.pdf" in a right-to-left aware list.
    for raw in ["invoice\u{202E}fdp.apk", "a\u{2066}b.apk", "x\u{200F}.apk", "y\u{2067}\u{2069}.apk", "z\u{200B}.apk"] {
        let s = sanitize_filename(raw);
        assert!(
            !s.chars().any(|c| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')),
            "{raw:?} -> {s:?}"
        );
        assert!(s.ends_with(".apk"), "{s}");
        assert!(is_potentially_dangerous_filename(&s));
    }
}

#[test]
fn a_huge_extension_still_fits_the_length_limit() {
    for raw in [format!("a.{}", "x".repeat(400)), format!("{}.pdf", "é".repeat(300)), "b".repeat(1000)] {
        let s = sanitize_filename(&raw);
        assert!(s.len() <= MAX_FILENAME_BYTES, "{} bytes", s.len());
        assert!(!s.is_empty());
    }
    assert!(sanitize_filename(&format!("{}.pdf", "é".repeat(300))).ends_with(".pdf"));
}

#[test]
fn control_and_reserved_characters_are_replaced() {
    assert_eq!(sanitize_filename("a\0b\nc\td.txt"), "a_b_c_d.txt");
    assert_eq!(sanitize_filename("q<>:\"|?*.txt"), "q_______.txt");
    assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
    assert_eq!(sanitize_filename("   "), "download");
    assert_eq!(sanitize_filename(".."), "download");
}

#[test]
fn dangerous_extensions_are_flagged_whatever_their_case() {
    for f in ["setup.EXE", "app.Apk", "x.sh", "run.ps1"] {
        assert!(is_potentially_dangerous_filename(f), "{f}");
    }
    for f in ["photo.jpg", "notes.txt", "apk", "exe"] {
        assert!(!is_potentially_dangerous_filename(f), "{f}");
    }
}

#[test]
fn content_disposition_prefers_the_extended_filename() {
    let cd = parse_content_disposition("attachment; filename=\"plain.txt\"; filename*=UTF-8''na%C3%AFve.txt").unwrap();
    assert_eq!(cd.disposition_type, "attachment");
    assert_eq!(cd.filename.as_deref(), Some("naïve.txt"));
    let cd = parse_content_disposition("inline; filename=\"a\\\"b;c.txt\"").unwrap();
    assert_eq!(cd.filename.as_deref(), Some("a\"b;c.txt"));
    // A broken extended value falls back to the plain one.
    let cd = parse_content_disposition("attachment; filename*=UTF-8''%FF%FE; filename=ok.txt").unwrap();
    assert_eq!(cd.filename.as_deref(), Some("ok.txt"));
}
