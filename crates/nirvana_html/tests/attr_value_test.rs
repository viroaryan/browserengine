//! Quoted attribute values: copied in runs, with references, NULs and quotes still handled.
use nirvana_html::parse_html;

fn attr(html: &str, id: &str, name: &str) -> String {
    let dom = parse_html(html);
    let mut stack = vec![dom.root_id()];
    while let Some(n) = stack.pop() {
        if dom.get_attribute(n, "id") == Some(id) {
            return dom.get_attribute(n, name).unwrap_or("<none>").to_string();
        }
        stack.extend(dom.children(n));
    }
    panic!("no #{id}");
}

#[test]
fn references_nuls_and_other_quotes_inside_values() {
    let html = "<div id=a title=\"x &amp; y 'q' &lt;b&gt; \u{0}z\" data-s='he said \"hi\" &quot;ok&quot;'></div>";
    assert_eq!(attr(html, "a", "title"), "x & y 'q' <b> \u{FFFD}z");
    assert_eq!(attr(html, "a", "data-s"), "he said \"hi\" \"ok\"");
}

#[test]
fn unterminated_value_at_end_of_input_does_not_panic() {
    let dom = parse_html("<div id=\"a\" title=\"never closed");
    let _ = dom;
    let dom = parse_html("<div title='");
    let _ = dom;
}

#[test]
fn multi_megabyte_values_parse_quickly_and_whole() {
    let payload = "Qk".repeat(4_000_000);
    let html = format!("<img id=i src=\"data:image/png;base64,{payload}\"><p id=p title='{}'>t</p>", "z".repeat(100_000));
    let t = std::time::Instant::now();
    assert_eq!(attr(&html, "i", "src").len(), 22 + payload.len());
    assert_eq!(attr(&html, "p", "title").len(), 100_000);
    assert!(t.elapsed().as_secs_f32() < 10.0, "{:?}", t.elapsed());
}
