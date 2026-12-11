//! The renderer's shaders compile with our own compiler on every machine, GPU or not.

use nirvana_shader::{Stage, compile};

#[test]
fn paint_shaders_compile() {
    let vert = compile(include_str!("../src/shaders/paint.vert"), Stage::Vertex).expect("paint.vert");
    let frag = compile(include_str!("../src/shaders/paint.frag"), Stage::Fragment).expect("paint.frag");
    assert_eq!(vert[0], 0x0723_0203);
    assert_eq!(frag[0], 0x0723_0203);
}
