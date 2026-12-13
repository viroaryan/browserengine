use std::collections::HashMap;

use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, Namespace, NodeId, QuirksMode};
use nirvana_html::streaming::{
    CharsetSource, CrossOriginMode, DomPatch, FetchPriority, IncrementalDecoder, PreloadScanner,
    ResourceKind, ScriptKind, StepResult, StreamingHtmlParser, StreamingParserOptions,
    TextEncoding, apply_dom_patches, parse_srcset,
};

fn collect_text(tree: &DomTree, id: NodeId, out: &mut String) {
    if let Some(node) = tree.get_node(id) {
        if let NodeData::Text(ref t) = node.data {
            out.push_str(t);
        }
    }
    for child in tree.children(id) {
        collect_text(tree, child, out);
    }
}

fn find_first_tag(tree: &DomTree, tag: &str) -> Option<NodeId> {
    tree.nodes()
        .find(|&id| tree.tag_name(id).is_some_and(|t| t == tag))
}

fn collect_tags(tree: &DomTree, tag: &str) -> Vec<NodeId> {
    tree.nodes()
        .filter(|&id| tree.tag_name(id).is_some_and(|t| t == tag))
        .collect()
}

#[test]
fn split_utf8_one_byte_at_a_time() {
    let html = "<!DOCTYPE html><html><head><title>Café 🚀 日本語</title></head><body><p id=\"g\">Héllo 🌍 &amp; &#x2764; — naïve</p></body></html>";
    let mut parser = StreamingHtmlParser::new(StreamingParserOptions {
        scripting: false,
        ..Default::default()
    });
    for byte in html.as_bytes() {
        let step = parser.push_bytes(&[*byte]);
        assert_eq!(step, StepResult::NeedMoreInput);
    }
    assert_eq!(parser.finish(), StepResult::Finished);
    assert_eq!(parser.encoding(), TextEncoding::Utf8);
    assert_eq!(parser.dom().quirks_mode(), QuirksMode::NoQuirks);

    let title_id = find_first_tag(parser.dom(), "title").expect("title");
    let mut title_text = String::new();
    collect_text(parser.dom(), title_id, &mut title_text);
    assert_eq!(title_text, "Café 🚀 日本語");

    let p_id = find_first_tag(parser.dom(), "p").expect("p");
    assert_eq!(parser.dom().get_attribute(p_id, "id"), Some("g"));
    let mut p_text = String::new();
    collect_text(parser.dom(), p_id, &mut p_text);
    assert_eq!(p_text, "Héllo 🌍 & ❤ — naïve");
}

#[test]
fn bom_sniffing_utf8_utf16le_utf16be() {
    // UTF-8 BOM
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"<!doctype html><p>bom-utf8</p>");
    let mut p = StreamingHtmlParser::default();
    p.push_bytes(&bytes[..2]);
    p.push_bytes(&bytes[2..]);
    assert_eq!(p.finish(), StepResult::Finished);
    assert_eq!(p.encoding(), TextEncoding::Utf8);
    assert_eq!(p.charset_source(), CharsetSource::Bom);
    let pid = find_first_tag(p.dom(), "p").unwrap();
    let mut txt = String::new();
    collect_text(p.dom(), pid, &mut txt);
    assert_eq!(txt, "bom-utf8");

    // UTF-16LE BOM with surrogate pair (🚀 = U+1F680 -> 0xD83D 0xDE80)
    let src = "<!doctype html><p>hi🚀</p>";
    let mut le_bytes = vec![0xFF, 0xFE];
    for u in src.encode_utf16() {
        le_bytes.extend_from_slice(&u.to_le_bytes());
    }
    let mut p_le = StreamingHtmlParser::default();
    for chunk in le_bytes.chunks(3) {
        p_le.push_bytes(chunk);
    }
    assert_eq!(p_le.finish(), StepResult::Finished);
    assert_eq!(p_le.encoding(), TextEncoding::Utf16Le);
    assert_eq!(p_le.charset_source(), CharsetSource::Bom);
    let mut le_txt = String::new();
    collect_text(p_le.dom(), find_first_tag(p_le.dom(), "p").unwrap(), &mut le_txt);
    assert_eq!(le_txt, "hi🚀");

    // UTF-16BE BOM
    let mut be_bytes = vec![0xFE, 0xFF];
    for u in src.encode_utf16() {
        be_bytes.extend_from_slice(&u.to_be_bytes());
    }
    let mut p_be = StreamingHtmlParser::default();
    for chunk in be_bytes.chunks(5) {
        p_be.push_bytes(chunk);
    }
    assert_eq!(p_be.finish(), StepResult::Finished);
    assert_eq!(p_be.encoding(), TextEncoding::Utf16Be);
    assert_eq!(p_be.charset_source(), CharsetSource::Bom);
    let mut be_txt = String::new();
    collect_text(p_be.dom(), find_first_tag(p_be.dom(), "p").unwrap(), &mut be_txt);
    assert_eq!(be_txt, "hi🚀");
}

#[test]
fn meta_charset_windows_1252_prescan() {
    let mut raw = Vec::new();
    raw.extend_from_slice(b"<!doctype html><html><head><meta charset=\"windows-1252\"></head><body><p>");
    // 0x80 = Euro sign (€), 0x93 = left double quote (“), 0x94 = right double quote (”), 0xE9 = é
    raw.extend_from_slice(&[0x80, b'1', b'0', b' ', 0x93, b'c', b'a', b'f', 0xE9, 0x94]);
    raw.extend_from_slice(b"</p></body></html>");

    let mut parser = StreamingHtmlParser::default();
    for chunk in raw.chunks(7) {
        parser.push_bytes(chunk);
    }
    assert_eq!(parser.finish(), StepResult::Finished);
    assert_eq!(parser.encoding(), TextEncoding::Windows1252);
    assert_eq!(parser.charset_source(), CharsetSource::MetaTag);

    let pid = find_first_tag(parser.dom(), "p").unwrap();
    let mut txt = String::new();
    collect_text(parser.dom(), pid, &mut txt);
    assert_eq!(txt, "€10 “café”");
}

#[test]
fn meta_http_equiv_content_type_prescan() {
    let mut raw = Vec::new();
    raw.extend_from_slice(
        b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=ISO-8859-1\"></head><body><p>",
    );
    raw.push(0xE9); // é
    raw.extend_from_slice(b"</p></body></html>");

    let mut parser = StreamingHtmlParser::default();
    parser.push_bytes(&raw);
    assert_eq!(parser.finish(), StepResult::Finished);
    assert_eq!(parser.encoding(), TextEncoding::Windows1252);
    assert_eq!(parser.charset_source(), CharsetSource::MetaTag);

    let mut txt = String::new();
    collect_text(parser.dom(), find_first_tag(parser.dom(), "p").unwrap(), &mut txt);
    assert_eq!(txt, "é");
}

#[test]
fn cross_chunk_crlf_and_invalid_utf8_recovery() {
    let mut dec = IncrementalDecoder::new();
    let mut out = String::new();
    // Invalid byte 0xFF inside UTF-8 + split \r\n across chunks.
    dec.push_bytes(b"<!doctype html><body>a\r", &mut out);
    dec.push_bytes(&[b'\n', b'b', 0xFF, b'c', b'\r'], &mut out);
    dec.push_bytes(b"d", &mut out);
    dec.finish(&mut out);
    assert_eq!(out, "<!doctype html><body>a\nb\u{FFFD}c\nd");
}

#[test]
fn speculative_preload_scanner_discovers_all_resource_types() {
    let html = r#"<!doctype html>
    <html>
      <head>
        <base href="https://cdn.example.com/">
        <link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
        <link rel="stylesheet" href="/app.css" media="screen" fetchpriority="high">
        <link rel="preload" as="font" href="/inter.woff2" crossorigin="anonymous">
        <link rel="modulepreload" href="/mod.mjs">
        <script src="/blocking.js" integrity="sha256-abc"></script>
        <script type="module" src="/esm.js"></script>
      </head>
      <body>
        <img src="/hero.jpg" srcset="/hero-1x.jpg 1x, /hero-2x.jpg 2x" fetchpriority="high">
        <iframe src="/embed.html"></iframe>
        <template><img src="/ignored-in-template.png"></template>
        <noscript><img src="/ignored-in-noscript.png"></noscript>
      </body>
    </html>"#;

    let mut scanner = PreloadScanner::new(true);
    for chunk in html.as_bytes().chunks(13) {
        scanner.push_str(std::str::from_utf8(chunk).unwrap());
    }
    scanner.finish();
    let resources = scanner.drain_resources();

    assert_eq!(scanner.base_href(), Some("https://cdn.example.com/"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Preconnect && r.url == "https://fonts.gstatic.com" && r.crossorigin == Some(CrossOriginMode::Anonymous)));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Stylesheet && r.url == "/app.css" && r.fetch_priority == FetchPriority::High));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Font && r.url == "/inter.woff2"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::ModulePreload && r.url == "/mod.mjs"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Script && r.url == "/blocking.js" && r.integrity.as_deref() == Some("sha256-abc")));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::ModuleScript && r.url == "/esm.js"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Image && r.url == "/hero.jpg"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Image && r.url == "/hero-2x.jpg"));
    assert!(resources.iter().any(|r| r.kind == ResourceKind::Iframe && r.url == "/embed.html"));
    assert!(!resources.iter().any(|r| r.url.contains("ignored-in-template")));
    assert!(!resources.iter().any(|r| r.url.contains("ignored-in-noscript")));

    let cands = parse_srcset("a.jpg 320w, b.jpg 640w, c.jpg 2x");
    assert_eq!(cands.len(), 3);
    assert_eq!(cands[0].width, Some(320));
    assert_eq!(cands[1].width, Some(640));
    assert_eq!(cands[2].density, Some(2.0));
}

#[test]
fn parser_blocking_script_pause_resume_and_speculative_preload_ahead() {
    let mut parser = StreamingHtmlParser::new(StreamingParserOptions {
        transport_encoding: Some(TextEncoding::Utf8),
        ..Default::default()
    });

    // Chunk 1: parser hits blocking <script src="/a.js"></script>
    let res1 = parser.push_str(
        "<!doctype html><html><head><script src=\"/a.js\"></script></head><body>",
    );
    let script = match res1 {
        StepResult::PausedForScript(s) => s,
        other => panic!("expected PausedForScript, got {other:?}"),
    };
    assert_eq!(script.src.as_deref(), Some("/a.js"));
    assert_eq!(script.kind, ScriptKind::Classic);
    assert!(script.parser_blocking);
    assert!(parser.is_paused_for_script());

    // Chunk 2 arrives WHILE paused on /a.js: parser stays paused, but PreloadScanner
    // speculatively discovers /style.css and /hero.png!
    let res2 = parser.push_str(
        "<link rel=\"stylesheet\" href=\"/style.css\"><img src=\"/hero.png\"><script defer src=\"/d.js\"></script><script async src=\"/as.js\"></script><script type=\"application/json\">{\"ok\":true}</script><p>after</p></body></html>",
    );
    assert!(matches!(res2, StepResult::PausedForScript(_)));
    let preloads = parser.drain_preload_resources();
    assert!(preloads.iter().any(|r| r.kind == ResourceKind::Stylesheet && r.url == "/style.css"));
    assert!(preloads.iter().any(|r| r.kind == ResourceKind::Image && r.url == "/hero.png"));

    // Resume after executing /a.js; defer, async, and JSON scripts must NOT pause the parser.
    assert_eq!(parser.resume_after_script(), StepResult::NeedMoreInput);
    assert_eq!(parser.finish(), StepResult::Finished);

    assert_eq!(parser.deferred_scripts().len(), 1);
    assert_eq!(parser.deferred_scripts()[0].src.as_deref(), Some("/d.js"));
    assert_eq!(parser.async_scripts().len(), 1);
    assert_eq!(parser.async_scripts()[0].src.as_deref(), Some("/as.js"));

    let p = find_first_tag(parser.dom(), "p").expect("p after script");
    let mut txt = String::new();
    collect_text(parser.dom(), p, &mut txt);
    assert_eq!(txt, "after");
}

#[test]
fn document_write_reentrant_insertion_point() {
    let html = "<!doctype html><html><body><div id=\"root\"><script>write1()</script><span id=\"tail\">T</span></div></body></html>";
    let mut parser = StreamingHtmlParser::new(StreamingParserOptions {
        transport_encoding: Some(TextEncoding::Utf8),
        ..Default::default()
    });
    let r = parser.push_str(html);
    assert!(matches!(r, StepResult::PausedForScript(ref s) if s.inline_text == "write1()"));

    // Script writes another element AND an inline script that writes nested content!
    parser
        .document_write("<b id=\"w1\">W1</b><script>write2()</script>")
        .unwrap();

    let r2 = parser.resume_after_script();
    assert!(matches!(r2, StepResult::PausedForScript(ref s) if s.inline_text == "write2()"));

    parser.document_write("<i id=\"w2\">W2</i>").unwrap();
    assert_eq!(parser.resume_after_script(), StepResult::NeedMoreInput);
    assert_eq!(parser.finish(), StepResult::Finished);

    let root_div = find_first_tag(parser.dom(), "div").unwrap();
    let child_tags: Vec<String> = parser
        .dom()
        .children(root_div)
        .into_iter()
        .filter_map(|id| parser.dom().tag_name(id).map(str::to_string))
        .collect();
    // Exact insertion order: <script>write1</script>, <b id=w1>, <script>write2</script>, <i id=w2>, <span id=tail>
    assert_eq!(child_tags, vec!["script", "b", "script", "i", "span"]);
    assert_eq!(parser.stats().document_write_calls, 2);
}

#[test]
fn incremental_dom_patches_reconstruct_identical_mirror_tree() {
    let chunks = [
        "<!doctype html><html><head><title>Patch",
        " Test</title></head><body><section id=\"s1\">",
        "<h1>Hello ",
        "World</h1><table><tr><td>A</td><td>B</td></tr></table>",
        "<svg><circle r=\"5\"/></svg><!-- end --></section></body></html>",
    ];
    let mut parser = StreamingHtmlParser::new(StreamingParserOptions {
        transport_encoding: Some(TextEncoding::Utf8),
        ..Default::default()
    });
    let mut mirror = DomTree::new();
    let mut id_map: HashMap<NodeId, NodeId> = HashMap::new();
    let mut total_patches = 0usize;

    for chunk in chunks {
        parser.push_str(chunk);
        let patches = parser.drain_patches();
        assert!(!patches.is_empty());
        total_patches += patches.len();
        apply_dom_patches(&mut mirror, &mut id_map, parser.dom().root_id(), &patches);
    }
    parser.finish();
    let final_patches = parser.drain_patches();
    assert!(final_patches.iter().any(|p| matches!(p, DomPatch::DocumentEnd)));
    apply_dom_patches(&mut mirror, &mut id_map, parser.dom().root_id(), &final_patches);

    assert!(total_patches > 10);
    assert_eq!(mirror.quirks_mode(), QuirksMode::NoQuirks);
    assert_eq!(collect_tags(&mirror, "td").len(), 2);
    let circle = find_first_tag(&mirror, "circle").expect("svg circle");
    assert_eq!(mirror.namespace(circle), Some(Namespace::Svg));
    assert_eq!(mirror.get_attribute(circle, "r"), Some("5"));

    let mut orig_text = String::new();
    let mut mirror_text = String::new();
    collect_text(parser.dom(), parser.dom().root_id(), &mut orig_text);
    collect_text(&mirror, mirror.root_id(), &mut mirror_text);
    assert_eq!(orig_text, mirror_text);
    assert!(mirror_text.contains("Hello World"));
}
