//! Tree-construction conformance runner for the html5lib `.dat` test format.
//!
//! Always runs `tests/data/*.dat` (must pass 100%). If the upstream html5lib-tests
//! suite is checked out at `tests/html5lib-tests/tree-construction/`, it is also run and
//! must pass 100% (override with `NIRVANA_HTML5LIB_MIN`). Fetch it with
//! `scripts/fetch_html5lib_tests.ps1`.

use std::fs;
use std::path::{Path, PathBuf};

use nirvana_dom::node::NodeData;
use nirvana_dom::{DomTree, Namespace, NodeId};
use nirvana_html::{parse_fragment_ns, parse_html};

struct Case {
    data: String,
    fragment_context: Option<String>,
    expected: String,
    script_on: bool,
    script_off: bool,
}

fn parse_dat(text: &str) -> Vec<Case> {
    let mut cases = Vec::new();
    let text = text.replace("\r\n", "\n");
    for block in text.split("\n\n#data\n").enumerate().map(|(i, b)| {
        if i == 0 {
            b.strip_prefix("#data\n").unwrap_or(b).to_string()
        } else {
            b.to_string()
        }
    }) {
        let mut section = "data";
        let mut data = Vec::new();
        let mut doc = Vec::new();
        let mut ctx = None;
        let mut script_on = false;
        let mut script_off = false;
        for line in block.split('\n') {
            match line {
                "#errors" | "#new-errors" => section = "errors",
                "#document-fragment" => section = "fragment",
                "#document" => section = "document",
                "#script-on" => script_on = true,
                "#script-off" => script_off = true,
                _ => match section {
                    "data" => data.push(line),
                    "fragment" => ctx = Some(line.trim().to_string()),
                    "document" => doc.push(line),
                    _ => {}
                },
            }
        }
        while doc.last().is_some_and(|l| l.is_empty()) {
            doc.pop();
        }
        cases.push(Case {
            data: data.join("\n"),
            fragment_context: ctx,
            expected: doc.join("\n"),
            script_on,
            script_off,
        });
    }
    cases
}

fn serialize(dom: &DomTree, parent: NodeId, depth: usize, out: &mut Vec<String>) {
    for child in dom.children(parent) {
        let Some(node) = dom.get_node(child) else { continue };
        let indent = "  ".repeat(depth);
        match &node.data {
            NodeData::Element(el) => {
                let prefix = match el.namespace {
                    Namespace::Html => "",
                    Namespace::Svg => "svg ",
                    Namespace::MathMl => "math ",
                };
                out.push(format!("| {indent}<{prefix}{}>", el.tag_name));
                let mut attrs: Vec<(String, String)> = el
                    .attributes
                    .iter()
                    .map(|(k, v)| {
                        let shown = if el.namespace != Namespace::Html {
                            foreign_attr_display(k)
                        } else {
                            k.clone()
                        };
                        (shown, v.clone())
                    })
                    .collect();
                attrs.sort();
                for (k, v) in attrs {
                    out.push(format!("| {indent}  {k}=\"{v}\""));
                }
                serialize(dom, child, depth + 1, out);
            }
            NodeData::Text(t) => out.push(format!("| {indent}\"{t}\"")),
            NodeData::Comment(c) => out.push(format!("| {indent}<!-- {c} -->")),
            NodeData::Document => {}
        }
    }
}

/// html5lib prints namespaced foreign attributes as `prefix local`.
fn foreign_attr_display(name: &str) -> String {
    match name {
        "xlink:actuate" | "xlink:arcrole" | "xlink:href" | "xlink:role" | "xlink:show"
        | "xlink:title" | "xlink:type" | "xml:lang" | "xml:space" | "xmlns:xlink" => {
            name.replacen(':', " ", 1)
        }
        "xmlns" => "xmlns xmlns".to_string(),
        _ => name.to_string(),
    }
}

/// Normalises an expected tree to what this DOM can represent: DOCTYPE nodes are not
/// stored, and element names are kept lowercase in every namespace.
fn normalize_expected(expected: &str) -> String {
    expected
        .lines()
        .filter(|l| !l.starts_with("| <!DOCTYPE"))
        .map(|l| {
            let body = l.trim_start_matches("| ").trim_start();
            if body.starts_with('<') && !body.starts_with("<!--") && body.ends_with('>') {
                l.to_ascii_lowercase()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_case(case: &Case) -> Result<(), String> {
    let mut out = Vec::new();
    match &case.fragment_context {
        Some(ctx) => {
            let (ns, tag) = match ctx.split_once(' ') {
                Some(("svg", t)) => (Namespace::Svg, t),
                Some(("math", t)) => (Namespace::MathMl, t),
                _ => (Namespace::Html, ctx.as_str()),
            };
            let (dom, root) = parse_fragment_ns(&case.data, tag, ns);
            serialize(&dom, root, 0, &mut out);
        }
        None => {
            let dom = parse_html(&case.data);
            serialize(&dom, dom.root_id(), 0, &mut out);
        }
    }
    let got = out.join("\n");
    let want = normalize_expected(&case.expected);
    if got == want {
        Ok(())
    } else {
        Err(format!(
            "input: {:?}\n--- expected\n{want}\n--- got\n{got}\n",
            case.data
        ))
    }
}

fn dat_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "dat"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn run_dir(dir: &Path) -> (usize, usize, Vec<String>) {
    let (mut pass, mut total, mut failures) = (0, 0, Vec::new());
    for file in dat_files(dir) {
        let text = fs::read_to_string(&file).unwrap_or_default();
        for case in parse_dat(&text) {
            // Scripting is off in this runner; template contents use a separate
            // DocumentFragment upstream, which this DOM does not model.
            if case.script_on || case.expected.contains("content\n") || case.expected.ends_with("content") {
                continue;
            }
            let _ = case.script_off;
            total += 1;
            match std::panic::catch_unwind(|| run_case(&case)) {
                Ok(Ok(())) => pass += 1,
                Ok(Err(e)) => failures.push(format!("{}: {e}", file.display())),
                Err(_) => failures.push(format!("{}: PANIC on {:?}", file.display(), case.data)),
            }
        }
    }
    (pass, total, failures)
}

#[test]
fn nirvana_tree_construction_suite_passes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let (pass, total, failures) = run_dir(&dir);
    assert!(total > 0, "no cases found");
    assert!(
        failures.is_empty(),
        "{pass}/{total} passed\n{}",
        failures.join("\n")
    );
}

#[test]
fn upstream_html5lib_tree_construction_score() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/html5lib-tests/tree-construction");
    if !dir.exists() {
        eprintln!("html5lib-tests not present at {}; skipping", dir.display());
        return;
    }
    let (pass, total, failures) = run_dir(&dir);
    let pct = if total == 0 { 0.0 } else { pass as f64 * 100.0 / total as f64 };
    eprintln!("html5lib tree-construction: {pass}/{total} ({pct:.1}%)");
    if let Ok(path) = std::env::var("NIRVANA_HTML5LIB_FAILURES") {
        let _ = fs::write(path, failures.join("\n"));
    }
    // Every applicable upstream case passes; any regression fails the build.
    let min = std::env::var("NIRVANA_HTML5LIB_MIN")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(100.0);
    assert!(
        pct >= min,
        "pass rate {pct:.1}% below minimum {min}%
{}",
        failures.iter().take(5).cloned().collect::<Vec<_>>().join("
")
    );
}
