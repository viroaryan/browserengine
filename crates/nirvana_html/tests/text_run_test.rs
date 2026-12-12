//! The parser inserts runs of plain text in one step instead of one character token at a
//! time. These tests build the same documents both ways and require identical trees.

use nirvana_dom::{DomTree, Namespace, NodeData, NodeId};
use nirvana_html::{ParseOptions, TreeBuilder};

fn dump(dom: &DomTree, parent: NodeId, depth: usize, out: &mut String) {
    for child in dom.children(parent) {
        let Some(node) = dom.get_node(child) else { continue };
        let indent = "  ".repeat(depth);
        match &node.data {
            NodeData::Element(el) => {
                let ns = match el.namespace {
                    Namespace::Html => "",
                    Namespace::Svg => "svg ",
                    Namespace::MathMl => "math ",
                };
                out.push_str(&format!("{indent}<{ns}{}>", el.tag_name));
                let mut attrs = el.attributes.clone();
                attrs.sort();
                for (k, v) in attrs {
                    out.push_str(&format!(" {k}={v:?}"));
                }
                out.push('\n');
                dump(dom, child, depth + 1, out);
            }
            NodeData::Text(t) => out.push_str(&format!("{indent}{t:?}\n")),
            NodeData::Comment(c) => out.push_str(&format!("{indent}<!--{c:?}-->\n")),
            NodeData::Document => {}
        }
    }
}

fn both_ways(html: &str, options: ParseOptions) -> ((String, bool), (String, bool)) {
    let (fast, fast_trunc) = TreeBuilder::new(html, options.clone()).build();
    let (slow, slow_trunc) = TreeBuilder::new(html, options).build_char_by_char();
    let mut a = String::new();
    dump(&fast, fast.root_id(), 0, &mut a);
    let mut b = String::new();
    dump(&slow, slow.root_id(), 0, &mut b);
    ((a, fast_trunc), (b, slow_trunc))
}

const PIECES: &[&str] = &[
    "hello", "  ", "\n", "\r\n", "\r", "\t", "\u{0C}", "é", "日本語", "😀", "x", "word ",
    "&amp;", "&lt;", "&notit;", "&#x41;", "&#0;", "&", "&&", "\0", "<", ">", "</", "<!",
    "<!-- c -->", "<!DOCTYPE html>", "<html>", "<head>", "</head>", "<body>", "</body>",
    "<b>", "</b>", "<i>", "</i>", "<a href=x>", "</a>", "<p>", "</p>", "<div>", "</div>",
    "<br>", "<table>", "<tr>", "<td>", "</td>", "</tr>", "</table>", "<caption>",
    "<script>", "</script>", "<style>", "</style>", "<textarea>", "</textarea>",
    "<title>", "</title>", "<pre>", "</pre>", "<listing>", "<xmp>", "</xmp>",
    "<iframe>", "</iframe>", "<noscript>", "</noscript>", "<plaintext>", "<svg>", "</svg>",
    "<math>", "<mi>", "</math>", "<foreignObject>", "<desc>", "<![CDATA[ x ]]>",
    "<frameset>", "<frame>", "<template>", "</template>", "<select>", "<option>",
    "</select>", "<ul><li>", "<li>", "<h1>", "</h1>", "<nobr>", "<font>", "</font>",
    "<marquee>", "<object>", "<applet>", "<button>", "<form>", "</form>", "<head>",
    "<!--", "-->", "<?pi?>", "</x>", "<x y='a&amp;b'>",
];

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize
    }
}

#[test]
fn text_runs_build_the_same_tree_as_one_character_at_a_time() {
    let mut rng = Lcg(0x5eed);
    let mut checked = 0;
    for case in 0..20_000 {
        let pieces = 1 + rng.next() % 40;
        let mut html = String::new();
        for _ in 0..pieces {
            html.push_str(PIECES[rng.next() % PIECES.len()]);
        }
        let options = ParseOptions {
            scripting: case % 3 != 0,
            // A small node budget now and then, so truncation lands mid-text too.
            max_nodes: if case % 7 == 0 { 1 + rng.next() % 12 } else { ParseOptions::default().max_nodes },
        };
        let (fast, slow) = both_ways(&html, options);
        assert_eq!(fast, slow, "trees differ for {html:?}");
        checked += 1;
    }
    assert_eq!(checked, 20_000);
}

#[test]
fn large_text_and_inline_script_come_through_whole() {
    let para = "Lorem ipsum dolor sit amet, ünïcödé 日本語 😀 ".repeat(20_000);
    let script = "var a = 1 < 2 && 3 > 1; // <b>not a tag</b>\n".repeat(20_000);
    let html = format!(
        "<!DOCTYPE html><p>{para}</p><script>{script}</script><textarea>{para}&amp;</textarea>"
    );
    let (fast, slow) = both_ways(&html, ParseOptions::default());
    assert_eq!(fast, slow);
    let dom = nirvana_html::parse_html(&html);
    let mut texts = Vec::new();
    collect_text(&dom, dom.root_id(), &mut texts);
    assert!(texts.iter().any(|t| *t == para), "paragraph text kept in one piece");
    assert!(texts.iter().any(|t| *t == script), "script text kept in one piece");
    assert!(texts.iter().any(|t| *t == format!("{para}&")), "textarea text with its reference");
}

fn collect_text(dom: &DomTree, parent: NodeId, out: &mut Vec<String>) {
    for child in dom.children(parent) {
        if let Some(node) = dom.get_node(child) {
            if let NodeData::Text(t) = &node.data {
                out.push(t.clone());
            }
        }
        collect_text(dom, child, out);
    }
}
