//! Inputs found by `fuzz/fuzz_targets/shader_compile.rs` that used to panic.

use nirvana_shader::compile_wgsl_to_spirv;

/// A matrix constructor given too few columns made the code generator slice past its
/// argument list. It has to be reported as a compile error instead.
#[test]
fn matrix_constructor_with_too_few_columns_is_an_error() {
    let fixture = include_str!("fixtures/fuzz/wgsl_mat_one_column.wgsl");
    for src in [
        fixture,
        "fn n(){ let m = mat4x4<f32>(vec4<f32>()); }",
        "fn n(){ let m = mat2x2<f32>(1.0, 2.0, 3.0); }",
        "fn n(){ let m = mat3x3f(vec3f(), vec3f()); }",
    ] {
        assert!(compile_wgsl_to_spirv(src).is_err(), "accepted: {src}");
    }
}

#[test]
fn matrix_constructors_with_the_right_arguments_still_compile() {
    for src in [
        "fn n(){ let m = mat2x2<f32>(1.0, 2.0, 3.0, 4.0); }",
        "fn n(){ let m = mat2x2<f32>(vec2<f32>(), vec2<f32>()); }",
        "fn n(){ let m = mat4x4<f32>(); }",
    ] {
        assert!(compile_wgsl_to_spirv(src).is_ok(), "rejected: {src}");
    }
}
