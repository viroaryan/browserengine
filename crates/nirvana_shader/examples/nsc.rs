//! `nsc` — Nirvana shader compiler command line.
//!
//! cargo run -p nirvana_shader --example nsc -- <vert|frag> input.glsl output.spv

use nirvana_shader::{Stage, compile, to_bytes};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [stage, input, output] = args.as_slice() else {
        eprintln!("usage: nsc <vert|frag> <input.glsl> <output.spv>");
        std::process::exit(2);
    };
    let stage = match stage.as_str() {
        "vert" | "vertex" => Stage::Vertex,
        "frag" | "fragment" => Stage::Fragment,
        other => {
            eprintln!("unknown stage '{other}'");
            std::process::exit(2);
        }
    };
    let src = std::fs::read_to_string(input).unwrap_or_else(|e| {
        eprintln!("{input}: {e}");
        std::process::exit(1);
    });
    match compile(&src, stage) {
        Ok(words) => std::fs::write(output, to_bytes(&words)).unwrap_or_else(|e| {
            eprintln!("{output}: {e}");
            std::process::exit(1);
        }),
        Err(e) => {
            eprintln!("{input}:{e}");
            std::process::exit(1);
        }
    }
}
