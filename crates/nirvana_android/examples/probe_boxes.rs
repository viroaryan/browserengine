//! Diagnostic probe: dumps the layout tree of a small document and prints hit-test
//! results. Useful when a geometry expectation or hit target looks wrong.

use nirvana_dom::node::NodeData;
use nirvana_engine::engine::NirvanaEngine;
use nirvana_layout::box_type::LayoutBox;

fn dump(engine: &NirvanaEngine, b: &LayoutBox, depth: usize) {
    if depth > 12 {
        return;
    }
    let name = b
        .node_id()
        .and_then(|id| engine.dom().and_then(|d| d.get_node(id)))
        .map(|n| match &n.data {
            NodeData::Element(e) => e.tag_name.clone(),
            NodeData::Text(t) => format!("#text({t:?})"),
            _ => "#other".to_string(),
        })
        .unwrap_or_else(|| format!("{:?}", b.box_type));
    let d = &b.dimensions;
    println!(
        "{:indent$}{name} rect=({}, {}, {}x{}) display={:?}",
        "",
        d.content.x(),
        d.content.y(),
        d.content.width(),
        d.content.height(),
        b.display_mode,
        indent = depth * 2
    );
    for c in &b.children {
        dump(engine, c, depth + 1);
    }
}

fn probe() {
    let mut engine = NirvanaEngine::new(400, 300);
    // usage: probe_boxes [file.html]
    let html = match std::env::args().nth(1) {
        Some(path) => std::fs::read_to_string(path).expect("read html file"),
        None => r#"<div style="padding: 20px;"><a href="https://nirvanabrowser.org" style="width: 100px; height: 30px;">Open Nirvana</a></div>"#.to_string(),
    };
    engine.load_html(&html, Some("body { margin: 0; }"));
    engine.render();
    if let Some(root) = engine.layout_root() {
        dump(&engine, root, 0);
    }
    println!("hit(25,25) = {:?}", engine.hit_test(25.0, 25.0));
    println!("hit(30,30) = {:?}", engine.hit_test(30.0, 30.0));
}

fn main() {
    // Deep layout recursion needs more stack than the 1 MiB Windows main thread has.
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(probe)
        .expect("spawn probe")
        .join()
        .expect("probe");
}
