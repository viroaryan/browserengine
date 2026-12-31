//! A page controls its shader source. Deeply nested input must make compilation fail,
//! never overflow the stack (which aborts the whole browser), for GLSL and for WGSL.

use nirvana_shader::{Stage, compile, compile_wgsl_to_spirv};

fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .expect("the compiler overflowed the stack or panicked")
}

fn glsl(body: String) -> bool {
    on_small_stack(move || {
        compile(&format!("#version 450\nlayout(location = 0) out vec4 o;\nvoid main() {{\n{body}\n}}\n"), Stage::Fragment).is_ok()
    })
}

#[test]
fn deep_glsl_fails_to_compile() {
    for n in [2_000usize, 100_000] {
        assert!(!glsl(format!("o = vec4({}1.0{});", "(".repeat(n), ")".repeat(n))), "{n} parentheses");
        assert!(!glsl(format!("o = vec4({}1.0);", "-".repeat(n))), "{n} minus signs");
        assert!(!glsl(format!("o = vec4({});", vec!["1.0"; n].join(" + "))), "{n}-term sum");
        assert!(!glsl(format!("{}o = vec4(1.0);{}", "{".repeat(n), "}".repeat(n))), "{n} blocks");
        assert!(!glsl(format!("{}o = vec4(1.0);", "if (true) ".repeat(n))), "{n} ifs");
        assert!(!glsl(format!("float a; {} 1.0; o = vec4(a);", "a = ".repeat(n))), "{n} assignments");
    }
}

#[test]
fn ordinary_nesting_still_compiles() {
    assert!(glsl(format!("o = vec4({}1.0{});", "(".repeat(40), ")".repeat(40))));
    assert!(glsl(format!("o = vec4({});", vec!["0.01"; 100].join(" + "))));
    assert!(glsl(format!("{}o = vec4(1.0);{}", "{".repeat(40), "}".repeat(40))));
}

#[test]
fn deep_wgsl_fails_to_compile() {
    for n in [2_000usize, 100_000] {
        for body in [
            format!("let x = {}1.0{};", "(".repeat(n), ")".repeat(n)),
            format!("let x = {}1.0;", "-".repeat(n)),
            format!("let x = {};", vec!["1.0"; n].join(" + ")),
            format!("{}{}", "{".repeat(n), "}".repeat(n)),
            format!("{}{{}}", "if true ".repeat(n)),
        ] {
            let src = format!("@fragment fn main() -> @location(0) vec4<f32> {{ {body} return vec4<f32>(1.0); }}");
            let ok = on_small_stack(move || compile_wgsl_to_spirv(&src).is_ok());
            assert!(!ok, "WGSL with {n}-deep nesting compiled");
        }
    }
}
