use nirvana_engine::engine::NirvanaEngine;
use nirvana_font::{resolve_font, DEFAULT_FONT_BYTES};
use nirvana_net::sandbox::{RequestKind, SandboxCounters, SecurityGate};
use nirvana_net::security::CspPolicy;
use nirvana_url::Url;

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[test]
fn engine_registers_inline_data_font_face_and_renders() {
    let b64 = encode_base64(DEFAULT_FONT_BYTES);
    let html = format!(
        r#"<!doctype html><html><head><style>
        @font-face {{
            font-family: "NirvanaM4WebFont";
            font-weight: 700;
            src: url("data:font/ttf;base64,{b64}");
        }}
        h1 {{ font-family: "NirvanaM4WebFont", sans-serif; font-weight: 700; font-size: 28px; }}
        </style></head><body><h1>Webfont Title</h1></body></html>"#
    );

    let mut engine = NirvanaEngine::new(390, 640);
    engine.load_html(&html, None);
    engine.render();

    let resolved = resolve_font(&["NirvanaM4WebFont".to_string()], 700, false);
    assert_eq!(resolved.face.family, "NirvanaM4WebFont");
    assert_eq!(resolved.face.weight, 700);
    assert!(!resolved.synthetic_bold);
}

#[test]
fn font_src_csp_policy_enforces_sandbox_boundaries() {
    let doc = Url::parse("https://example.com/page.html").unwrap();
    let policy = CspPolicy::parse("default-src 'none'; font-src 'self' https://fonts.example;").unwrap();
    let gate = SecurityGate::new(&doc, Some(policy), SandboxCounters::default());

    assert!(
        gate.check(
            RequestKind::Font,
            &Url::parse("https://fonts.example/inter.ttf").unwrap()
        )
        .is_ok()
    );
    assert!(
        gate.check(
            RequestKind::Font,
            &Url::parse("https://evil.example/evil.ttf").unwrap()
        )
        .is_err()
    );
    assert!(
        gate.check(
            RequestKind::Font,
            &Url::parse("data:font/ttf;base64,AAAA").unwrap()
        )
        .is_err()
    );

    let open = SecurityGate::new(&doc, None, SandboxCounters::default());
    assert!(
        open.check(
            RequestKind::Font,
            &Url::parse("data:font/ttf;base64,AAAA").unwrap()
        )
        .is_ok()
    );
}
