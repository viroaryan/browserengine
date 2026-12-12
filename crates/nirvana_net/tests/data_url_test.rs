//! data: URLs follow the fetch standard's processor and the infra standard's
//! forgiving-base64 decode, and decode multi-megabyte images quickly.

use nirvana_net::handler::{forgiving_base64_decode, process_data_url};

fn ok(payload: &str) -> (Vec<u8>, String) {
    process_data_url(payload).unwrap_or_else(|e| panic!("{payload:?} failed: {e:?}"))
}

#[test]
fn mime_types_and_plain_bodies() {
    assert_eq!(ok(",X"), (b"X".to_vec(), "text/plain;charset=US-ASCII".to_string()));
    assert_eq!(ok("text/html,<b>x</b>"), (b"<b>x</b>".to_vec(), "text/html".to_string()));
    assert_eq!(ok(" image/png ,a").1, "image/png");
    assert_eq!(ok(";charset=utf-8,x").1, "text/plain;charset=utf-8");
    assert_eq!(ok("nonsense,x").1, "text/plain;charset=US-ASCII");
    assert_eq!(ok(",a%20b%2Cc").0, b"a b,c");
    // A % that doesn't start two hex digits stays as it is.
    assert_eq!(ok(",%+1%zz%4").0, b"%+1%zz%4");
    assert!(process_data_url("text/plain").is_err(), "no comma is a failure");
}

#[test]
fn base64_marker_forms() {
    assert_eq!(ok("text/plain;base64,SGVsbG8="), (b"Hello".to_vec(), "text/plain".to_string()));
    assert_eq!(ok(";base64,WA").0, b"X");
    assert_eq!(ok(";BASE64,WA==").0, b"X");
    assert_eq!(ok("; base64,WA").0, b"X");
    assert_eq!(ok(";base64,WA%3D%3D").0, b"X", "percent-decoding comes first");
    assert_eq!(ok(";base64,WA").1, "text/plain;charset=US-ASCII");
    // Not the marker: no semicolon before the word.
    assert_eq!(ok("base64,WA").0, b"WA");
    assert!(process_data_url(";base64,W").is_err());
    assert!(process_data_url(";base64,W*A=").is_err());
}

#[test]
fn forgiving_base64_matches_the_standard() {
    let cases: &[(&str, Option<&[u8]>)] = &[
        ("", Some(b"")),
        ("abcd", Some(&[0x69, 0xb7, 0x1d])),
        (" abcd", Some(&[0x69, 0xb7, 0x1d])),
        ("abcd ", Some(&[0x69, 0xb7, 0x1d])),
        ("\tab\ncd\x0c\r", Some(&[0x69, 0xb7, 0x1d])),
        ("ab", Some(&[0x69])),
        ("abc", Some(&[0x69, 0xb7])),
        ("ab==", Some(&[0x69])),
        ("abc=", Some(&[0x69, 0xb7])),
        ("ab=", None),
        ("abc==", None),
        ("abcd=", None),
        ("abcd===", None),
        ("a", None),
        ("abcde", None),
        ("=", None),
        ("==", None),
        ("ab\u{0}d", None),
        ("ab-d", None),
        ("ab_d", None),
        ("abé", None),
        ("/+/+", Some(&[0xff, 0xef, 0xfe])),
        ("YQ", Some(b"a")),
        ("YR", Some(b"a")),
    ];
    for (input, want) in cases {
        let got = forgiving_base64_decode(input.as_bytes());
        assert_eq!(got.as_deref(), *want, "input {input:?}");
    }
}

#[test]
fn round_trips_every_length_and_byte() {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    fn encode(data: &[u8]) -> String {
        let mut s = String::new();
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= c.len() {
                    s.push(ALPHA[(n >> (18 - 6 * i) & 63) as usize] as char);
                } else {
                    s.push('=');
                }
            }
        }
        s
    }
    let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    for len in 0..300 {
        let data = &bytes[len % 7..len % 7 + len];
        let enc = encode(data);
        assert_eq!(forgiving_base64_decode(enc.as_bytes()).as_deref(), Some(data), "len {len}");
        let spaced: String = enc.chars().flat_map(|c| [c, ' ']).collect();
        assert_eq!(forgiving_base64_decode(spaced.as_bytes()).as_deref(), Some(data));
    }
}

#[test]
fn a_twenty_megabyte_image_decodes_quickly() {
    let body = "QUJD".repeat(5_000_000);
    let payload = format!("image/png;base64,{body}");
    let start = std::time::Instant::now();
    let (bytes, mime) = ok(&payload);
    let took = start.elapsed();
    assert_eq!(mime, "image/png");
    assert_eq!(bytes.len(), 15_000_000);
    assert!(bytes.chunks(3).all(|c| c == b"ABC"));
    // The byte-at-a-time decoder took several hundred milliseconds here.
    assert!(took.as_millis() < 2000, "took {took:?}");
}
