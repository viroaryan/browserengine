//! Integration & stress tests for the WGSL Lexer, Parser, Type/Layout/Uniformity Validator,
//! Const Evaluator, SPIR-V 1.5 Binary Emitter, and Structural Verifier.

use nirvana_shader::wgsl_compiler::{
    ConstEvaluator, ConstValue, DiagnosticPhase, FloatSuffix, IntSuffix, SPIRV_MAGIC,
    SPIRV_VERSION_1_5, ShaderStage, SpirvValidator, WgslCompileOptions, WgslLexer, WgslParser,
    WgslTokenKind, WgslValidator, compile_wgsl_to_spirv, compile_wgsl_with_options,
    reflect_wgsl_module,
};
use std::collections::HashMap;

#[test]
fn test_lexer_nested_block_comments_and_unterminated_error() {
    let src = r#"
        /* outer comment
            /* nested level 2
                /* nested level 3 */
               back to level 2
            */
           back to outer
        */
        const X: u32 = 42u; // line comment
    "#;
    let tokens = WgslLexer::new(src).tokenize().expect("nested comments must lex");
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::KwConst)));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::IntLiteral(42, IntSuffix::U32))));

    let bad = "/* outer /* inner */ still open";
    let errs = WgslLexer::new(bad).tokenize().expect_err("unterminated nested comment must fail");
    assert_eq!(errs[0].phase, DiagnosticPhase::Lexer);
    assert!(errs[0].message.contains("unterminated block comment"));
}

#[test]
fn test_lexer_numeric_literals_hex_floats_and_suffixes() {
    let src = r#"
        const A = 0xFFu;
        const B = 123i;
        const C = 3.5f;
        const D = 1.25h;
        const E = 0x1.8p+2;
        const F = .5e-2;
    "#;
    let tokens = WgslLexer::new(src).tokenize().expect("numeric literals must lex");
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::IntLiteral(255, IntSuffix::U32))));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::IntLiteral(123, IntSuffix::I32))));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::FloatLiteral(v, FloatSuffix::F32) if (v - 3.5).abs() < 1e-6)));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::FloatLiteral(v, FloatSuffix::F16) if (v - 1.25).abs() < 1e-6)));
    // 0x1.8p+2 = 1.5 * 4 = 6.0
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::FloatLiteral(v, FloatSuffix::Abstract) if (v - 6.0).abs() < 1e-6)));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::FloatLiteral(v, FloatSuffix::Abstract) if (v - 0.005).abs() < 1e-9)));
}

#[test]
fn test_lexer_template_list_disambiguation_vs_comparisons() {
    let src = r#"
        @group(0) @binding(0) var<storage, read_write> buf: array<vec4<f32>, 16>;
        fn check(a: i32, b: i32, c: i32) -> bool {
            let cmp = a < b && b > c;
            let v = vec2<f32>(1.0, 2.0);
            let shifted = (a >> 1i) < b;
            return cmp || shifted || (v.x > 0.0);
        }
    "#;
    let tokens = WgslLexer::new(src).tokenize().expect("template disambiguation must succeed");

    // Count TemplateArgsStart and TemplateArgsEnd — must be balanced!
    let starts = tokens
        .iter()
        .filter(|t| matches!(t.kind, WgslTokenKind::TemplateArgsStart))
        .count();
    let ends = tokens
        .iter()
        .filter(|t| matches!(t.kind, WgslTokenKind::TemplateArgsEnd))
        .count();
    // var<...>, array<vec4<f32>, 16>, vec2<f32> => 4 pairs
    assert_eq!(starts, 4);
    assert_eq!(ends, 4);

    // Relational `<`, `>`, and shift `>>` must NOT be converted to template tokens
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::Less)));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::Greater)));
    assert!(tokens.iter().any(|t| matches!(t.kind, WgslTokenKind::ShiftRight)));

    // And the whole shader must parse & validate cleanly!
    let spirv = compile_wgsl_to_spirv(src).expect("should compile to valid SPIR-V");
    assert_eq!(spirv.words[0], SPIRV_MAGIC);
}

#[test]
fn test_lexer_rejects_reserved_words_and_double_underscore() {
    let err1 = WgslLexer::new("fn class() {}").tokenize().expect_err("reserved word must fail");
    assert!(err1[0].message.contains("reserved"));

    let err2 = WgslLexer::new("const __internal = 1;").tokenize().expect_err("__ ident must fail");
    assert!(err2[0].message.contains("double underscore"));
}

#[test]
fn test_vertex_shader_full_pipeline_and_spirv_verification() {
    let src = r#"
        struct CameraUniforms {
            view_proj: mat4x4<f32>,
            camera_pos: vec3<f32>,
            time: f32,
        };

        @group(0) @binding(0) var<uniform> camera: CameraUniforms;

        struct VertexInput {
            @location(0) position: vec3<f32>,
            @location(1) normal: vec3<f32>,
            @location(2) uv: vec2<f32>,
        };

        struct VertexOutput {
            @builtin(position) clip_pos: vec4<f32>,
            @location(0) world_normal: vec3<f32>,
            @location(1) uv: vec2<f32>,
        };

        @vertex
        fn vs_main(in: VertexInput, @builtin(vertex_index) vid: u32) -> VertexOutput {
            var out: VertexOutput;
            let wave = sin(camera.time + f32(vid) * 0.1) * 0.05;
            let pos = vec4<f32>(in.position.x, in.position.y + wave, in.position.z, 1.0);
            out.clip_pos = camera.view_proj * pos;
            out.world_normal = normalize(in.normal);
            out.uv = in.uv;
            return out;
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("vertex shader must compile");
    let report = compiled.verification.as_ref().expect("verification report");
    assert_eq!(report.version_major, 1);
    assert_eq!(report.version_minor, 5);
    assert_eq!(report.entry_point_count, 1);
    assert_eq!(report.function_count, 1);
    assert!(report.instruction_count > 30);
    assert_eq!(compiled.spirv.words[0], SPIRV_MAGIC);
    assert_eq!(compiled.spirv.words[1], SPIRV_VERSION_1_5);
    assert_eq!(compiled.spirv.entry_points[0].stage, ShaderStage::Vertex);
    assert_eq!(compiled.spirv.entry_points[0].name, "vs_main");

    let bytes = compiled.spirv.to_bytes();
    assert_eq!(bytes.len(), compiled.spirv.word_count() * 4);
    assert_eq!(&bytes[0..4], &SPIRV_MAGIC.to_le_bytes());
}

#[test]
fn test_fragment_shader_textures_lighting_and_discard() {
    let src = r#"
        @group(0) @binding(0) var diffuse_tex: texture_2d<f32>;
        @group(0) @binding(1) var diffuse_samp: sampler;

        struct FragInput {
            @location(0) world_normal: vec3<f32>,
            @location(1) uv: vec2<f32>,
        };

        @fragment
        fn fs_main(in: FragInput) -> @location(0) vec4<f32> {
            let albedo = textureSample(diffuse_tex, diffuse_samp, in.uv);
            if albedo.a < 0.1 {
                discard;
            }
            let light_dir = normalize(vec3<f32>(0.5, 1.0, 0.3));
            let n = normalize(in.world_normal);
            let ndotl = max(dot(n, light_dir), 0.0);
            let lit = mix(albedo.rgb * 0.15, albedo.rgb, ndotl);
            return vec4<f32>(clamp(lit, vec3<f32>(0.0), vec3<f32>(1.0)), albedo.a);
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("fragment shader must compile");
    let report = compiled.verification.as_ref().expect("report");
    assert_eq!(report.entry_point_count, 1);
    assert_eq!(compiled.spirv.entry_points[0].stage, ShaderStage::Fragment);
    assert!(report.basic_block_count >= 3);
}

#[test]
fn test_compute_shader_workgroup_memory_barriers_and_atomics() {
    let src = r#"
        struct Counters {
            total: atomic<u32>,
            data: array<u32>,
        };

        @group(0) @binding(0) var<storage, read_write> counters: Counters;
        var<workgroup> shared_tile: array<u32, 64>;

        @compute @workgroup_size(64, 1, 1)
        fn cs_reduce(
            @builtin(local_invocation_index) tid: u32,
            @builtin(global_invocation_id) gid: vec3<u32>,
        ) {
            shared_tile[tid] = counters.data[gid.x];
            workgroupBarrier();

            var stride: u32 = 32u;
            while stride > 0u {
                if tid < stride {
                    shared_tile[tid] += shared_tile[tid + stride];
                }
                workgroupBarrier();
                stride = stride >> 1u;
            }

            if tid == 0u {
                let _old = atomicAdd(&counters.total, shared_tile[0]);
                _ = _old;
            }
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("compute shader with uniform workgroupBarrier must compile");
    assert_eq!(compiled.spirv.entry_points[0].stage, ShaderStage::Compute);
    assert_eq!(
        compiled.spirv.entry_points[0].workgroup_size,
        Some([64, 1, 1])
    );
    let report = compiled.verification.as_ref().expect("report");
    assert!(report.basic_block_count >= 5);
}

#[test]
fn test_host_shareable_struct_layout_alignment_and_explicit_attrs() {
    let src = r#"
        struct Particle {
            a: f32,
            b: vec3<f32>,
            c: f32,
            @align(32) d: vec2<f32>,
            @size(20) e: f32,
            f: mat3x3<f32>,
        };

        @group(0) @binding(0) var<storage, read> particles: array<Particle>;

        @compute @workgroup_size(1)
        fn main() {
            let p = particles[0];
            _ = p.a;
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("struct layout shader must compile");
    let layout = &compiled.validated.structs["Particle"].layout;

    // a: offset 0, size 4, align 4
    assert_eq!(layout.member("a").unwrap().offset, 0);
    // b: vec3<f32> has align 16, size 12 -> offset 16
    assert_eq!(layout.member("b").unwrap().offset, 16);
    assert_eq!(layout.member("b").unwrap().size, 12);
    assert_eq!(layout.member("b").unwrap().align, 16);
    // c: f32 fits at offset 28! (16 + 12 = 28)
    assert_eq!(layout.member("c").unwrap().offset, 28);
    // d: @align(32) vec2<f32> -> offset 32, size 8
    assert_eq!(layout.member("d").unwrap().offset, 32);
    // e: @size(20) f32 -> offset 40, size 20 (ends at 60)
    assert_eq!(layout.member("e").unwrap().offset, 40);
    assert_eq!(layout.member("e").unwrap().size, 20);
    // f: mat3x3<f32> = 3 x vec3<f32> (align 16, col stride 16, size 48) -> offset 64, ends at 112
    assert_eq!(layout.member("f").unwrap().offset, 64);
    assert_eq!(layout.member("f").unwrap().size, 48);
    // Struct align = max(32, 16) = 32; size = round_up(32, 112) = 128
    assert_eq!(layout.align, 32);
    assert_eq!(layout.size, 128);
}

#[test]
fn test_uniform_buffer_rejects_unaligned_array_stride_and_runtime_array() {
    let bad_stride = r#"
        struct BadUniform {
            values: array<f32, 8>,
        };
        @group(0) @binding(0) var<uniform> u: BadUniform;
        @compute @workgroup_size(1) fn main() { _ = u.values[0]; }
    "#;
    let errs = compile_wgsl_to_spirv(bad_stride).expect_err("array<f32, 8> in uniform must fail");
    assert!(errs.iter().any(|e| e.phase == DiagnosticPhase::Layout && e.message.contains("multiple of 16")));

    let bad_runtime = r#"
        struct BadRuntime {
            values: array<vec4<f32>>,
        };
        @group(0) @binding(0) var<uniform> u: BadRuntime;
        @compute @workgroup_size(1) fn main() { _ = u.values[0]; }
    "#;
    let errs2 = compile_wgsl_to_spirv(bad_runtime).expect_err("runtime array in uniform must fail");
    assert!(errs2.iter().any(|e| e.phase == DiagnosticPhase::Layout && e.message.contains("runtime-sized")));
}

#[test]
fn test_uniformity_rejects_non_uniform_workgroup_barrier() {
    let src = r#"
        var<workgroup> scratch: array<f32, 32>;

        @compute @workgroup_size(32)
        fn cs_bad_barrier(@builtin(local_invocation_id) lid: vec3<u32>) {
            if lid.x < 16u {
                scratch[lid.x] = 1.0;
                workgroupBarrier();
            }
        }
    "#;
    let errs = compile_wgsl_to_spirv(src)
        .expect_err("workgroupBarrier inside non-uniform branch MUST be rejected");
    assert!(
        errs.iter()
            .any(|e| e.phase == DiagnosticPhase::Uniformity && e.message.contains("workgroupBarrier")),
        "expected uniformity error, got: {errs:?}"
    );
}

#[test]
fn test_uniformity_rejects_non_uniform_early_return_before_barrier() {
    let src = r#"
        @compute @workgroup_size(64)
        fn cs_early_return(@builtin(global_invocation_id) gid: vec3<u32>) {
            if gid.x > 10u {
                return;
            }
            // Control flow here is non-uniform because some invocations returned!
            workgroupBarrier();
        }
    "#;
    let errs = compile_wgsl_to_spirv(src)
        .expect_err("workgroupBarrier after non-uniform early return MUST be rejected");
    assert!(errs.iter().any(|e| e.phase == DiagnosticPhase::Uniformity));
}

#[test]
fn test_uniformity_rejects_non_uniform_texture_sample_implicit_derivative() {
    let src = r#"
        @group(0) @binding(0) var tex: texture_2d<f32>;
        @group(0) @binding(1) var samp: sampler;

        @fragment
        fn fs_bad_sample(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
            var color = vec4<f32>(0.0);
            if uv.x > 0.5 {
                color = textureSample(tex, samp, uv);
            }
            return color;
        }
    "#;
    let errs = compile_wgsl_to_spirv(src)
        .expect_err("textureSample inside non-uniform branch MUST be rejected");
    assert!(
        errs.iter()
            .any(|e| e.phase == DiagnosticPhase::Uniformity && e.message.contains("textureSample"))
    );
}

#[test]
fn test_uniformity_allows_barrier_under_uniform_branch_and_explicit_lod() {
    let src = r#"
        struct Params {
            enable_pass: u32,
        };
        @group(0) @binding(0) var<uniform> params: Params;
        @group(0) @binding(1) var tex: texture_2d<f32>;
        @group(0) @binding(2) var samp: sampler;

        @compute @workgroup_size(16)
        fn cs_uniform_ok(@builtin(workgroup_id) wgid: vec3<u32>) {
            if params.enable_pass == 1u && wgid.x < 4u {
                workgroupBarrier();
            }
        }

        @fragment
        fn fs_explicit_lod_ok(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
            if uv.x > 0.5 {
                return textureSampleLevel(tex, samp, uv, 0.0);
            }
            return vec4<f32>(1.0);
        }
    "#;
    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("uniform barrier and explicit LOD sample must be accepted");
    assert_eq!(compiled.spirv.entry_points.len(), 2);
}

#[test]
fn test_const_folding_and_const_assert_pass_and_fail() {
    let good = r#"
        const WIDTH: u32 = 16u;
        const HEIGHT: u32 = 8u;
        const AREA: u32 = WIDTH * HEIGHT;
        const V = vec3<f32>(3.0, 4.0, 0.0);
        const LEN = length(V);

        const_assert AREA == 128u;
        const_assert (1 << 4) == 16;
        const_assert clamp(15, 0, 10) == 10;

        @compute @workgroup_size(WIDTH, HEIGHT)
        fn main() {
            let x = LEN + f32(AREA);
            _ = x;
        }
    "#;
    let compiled = compile_wgsl_with_options(good, &WgslCompileOptions::default())
        .expect("const folding and passing const_assert must succeed");
    assert_eq!(
        compiled.validated.consts["AREA"].1,
        ConstValue::Int(128)
    );
    assert_eq!(
        compiled.spirv.entry_points[0].workgroup_size,
        Some([16, 8, 1])
    );

    let failing_assert = r#"
        const A = 10;
        const B = 20;
        const_assert A + B == 999;
    "#;
    let errs = compile_wgsl_to_spirv(failing_assert).expect_err("failing const_assert must error");
    assert!(errs.iter().any(|e| e.phase == DiagnosticPhase::ConstEval && e.message.contains("const_assert")));
}

#[test]
fn test_const_evaluator_direct_expressions_and_div_by_zero() {
    let mut consts = HashMap::new();
    consts.insert("K".to_owned(), ConstValue::Int(7));

    let tokens = WgslLexer::new("const R = (K * 3 + 1) / 2;").tokenize().unwrap();
    let module = WgslParser::new(tokens).parse_module().unwrap();
    let validated = WgslValidator::new(&module).validate();
    // K is not in module, so test ConstEvaluator directly on parsed expr:
    assert!(validated.is_err());

    let tokens2 = WgslLexer::new("const R = (7 * 3 + 1) / 2;").tokenize().unwrap();
    let module2 = WgslParser::new(tokens2).parse_module().unwrap();
    if let nirvana_shader::WgslDecl::GlobalConst(c) = &module2.decls[0] {
        let eval = ConstEvaluator::new(&consts);
        assert_eq!(eval.eval(&c.init).unwrap(), ConstValue::Int(11));
    } else {
        panic!("expected GlobalConst");
    }

    let div0 = "const BAD = 10 / (5 - 5);";
    let errs = compile_wgsl_to_spirv(div0).expect_err("const div by zero must fail");
    assert!(errs.iter().any(|e| e.phase == DiagnosticPhase::ConstEval && e.message.contains("division by zero")));
}

#[test]
fn test_control_flow_switch_loop_continuing_break_if_and_for() {
    let src = r#"
        struct Buf {
            out: array<i32, 16>,
        };
        @group(0) @binding(0) var<storage, read_write> buf: Buf;

        fn classify(x: i32) -> i32 {
            var acc: i32 = 0;
            switch x {
                case 0, 1: {
                    acc = 10;
                }
                case 2 {
                    acc = 20;
                }
                default: {
                    acc = 30;
                }
            }
            for (var i: i32 = 0; i < 4; i++) {
                if i == 2 {
                    continue;
                }
                acc += i;
            }
            var k: i32 = 0;
            loop {
                acc += 1;
                if acc > 100 {
                    break;
                }
                continuing {
                    k++;
                    break if k >= 3;
                }
            }
            return acc;
        }

        @compute @workgroup_size(1)
        fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
            buf.out[0] = classify(i32(gid.x));
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("switch/for/loop/continuing/break-if shader must compile and verify");
    let report = compiled.verification.as_ref().expect("report");
    assert_eq!(report.function_count, 2);
    assert!(report.basic_block_count >= 12);
}

#[test]
fn test_swizzles_read_write_and_invalid_swizzle_rejection() {
    let valid = r#"
        @compute @workgroup_size(1)
        fn main() {
            var v = vec4<f32>(1.0, 2.0, 3.0, 4.0);
            let a = v.zyx;
            let b = v.rgba;
            v.xz = vec2<f32>(9.0, 8.0);
            v.w = a.x + b.a;
        }
    "#;
    compile_wgsl_to_spirv(valid).expect("valid read/write swizzles must compile");

    let mixed_set = r#"
        @compute @workgroup_size(1)
        fn main() {
            let v = vec4<f32>(1.0);
            let bad = v.xr;
            _ = bad;
        }
    "#;
    let errs1 = compile_wgsl_to_spirv(mixed_set).expect_err("mixed xyzw/rgba swizzle must fail");
    assert!(errs1.iter().any(|e| e.message.contains("invalid vector swizzle")));

    let dup_write = r#"
        @compute @workgroup_size(1)
        fn main() {
            var v = vec4<f32>(1.0);
            v.xx = vec2<f32>(2.0, 3.0);
        }
    "#;
    let errs2 = compile_wgsl_to_spirv(dup_write).expect_err("duplicate write swizzle must fail");
    assert!(errs2.iter().any(|e| e.message.contains("repeated component")));
}

#[test]
fn test_entry_point_io_validation_errors() {
    // Missing @builtin(position) in vertex shader
    let no_pos = r#"
        @vertex
        fn vs_main() -> @location(0) vec4<f32> {
            return vec4<f32>(0.0);
        }
    "#;
    let errs = compile_wgsl_to_spirv(no_pos).expect_err("vertex without position must fail");
    assert!(errs.iter().any(|e| e.message.contains("@builtin(position)")));

    // Duplicate @location in fragment output
    let dup_loc = r#"
        struct Out {
            @location(0) a: vec4<f32>,
            @location(0) b: vec4<f32>,
        };
        @fragment
        fn fs_main() -> Out {
            return Out(vec4<f32>(1.0), vec4<f32>(0.0));
        }
    "#;
    let errs2 = compile_wgsl_to_spirv(dup_loc).expect_err("duplicate @location must fail");
    assert!(errs2.iter().any(|e| e.message.contains("duplicate `@location(0)`")));

    // Compute shader missing @workgroup_size
    let no_wg = r#"
        @compute
        fn cs_main() {}
    "#;
    let errs3 = compile_wgsl_to_spirv(no_wg).expect_err("compute without workgroup_size must fail");
    assert!(errs3.iter().any(|e| e.message.contains("@workgroup_size")));
}

#[test]
fn test_duplicate_group_binding_and_readonly_storage_write_rejected() {
    let dup_bind = r#"
        @group(0) @binding(1) var<uniform> a: vec4<f32>;
        @group(0) @binding(1) var<uniform> b: vec4<f32>;
        @compute @workgroup_size(1) fn main() { _ = a + b; }
    "#;
    let errs = compile_wgsl_to_spirv(dup_bind).expect_err("duplicate binding must fail");
    assert!(errs.iter().any(|e| e.message.contains("duplicate resource binding")));

    let ro_write = r#"
        @group(0) @binding(0) var<storage, read> data: array<f32>;
        @compute @workgroup_size(1)
        fn main() {
            data[0] = 42.0;
        }
    "#;
    let errs2 = compile_wgsl_to_spirv(ro_write).expect_err("writing to read-only storage must fail");
    assert!(errs2.iter().any(|e| e.message.contains("read-only")));
}

#[test]
fn test_type_aliases_overrides_bitcast_and_matrices() {
    let src = r#"
        alias Float4 = vec4<f32>;
        alias Mat4 = mat4x4<f32>;

        @id(0) override SCALE: f32 = 2.5;

        @compute @workgroup_size(1)
        fn main() {
            let m = Mat4(
                Float4(1.0, 0.0, 0.0, 0.0),
                Float4(0.0, 1.0, 0.0, 0.0),
                Float4(0.0, 0.0, 1.0, 0.0),
                Float4(0.0, 0.0, 0.0, 1.0),
            );
            let mt = transpose(m);
            let det = determinant(mt);
            let v = mt * Float4(SCALE, 1.0, 0.0, 1.0);
            let bits: u32 = bitcast<u32>(v.x + det);
            let c = countOneBits(bits);
            let r = reverseBits(c);
            _ = r;
        }
    "#;
    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("type aliases, overrides, matrices, bitcast must compile");
    let info = reflect_wgsl_module(&compiled);
    assert_eq!(info["entry_points"], "main:Compute");
}

#[test]
fn test_spirv_validator_catches_corrupted_binaries() {
    // 1. Bad magic
    let err = SpirvValidator::verify_words(&[0xDEADBEEF, SPIRV_VERSION_1_5, 0, 10, 0])
        .expect_err("bad magic must fail");
    assert!(err.iter().any(|e| e.message.contains("magic")));

    // 2. Truncated instruction
    let err2 = SpirvValidator::verify_words(&[
        SPIRV_MAGIC,
        SPIRV_VERSION_1_5,
        0,
        10,
        0,
        (5 << 16) | 17, // claims 5 words, only 1 present
    ])
    .expect_err("truncated instruction must fail");
    assert!(err2.iter().any(|e| e.message.contains("malformed SPIR-V instruction")));

    // 3. Out-of-order sections (OpCapability after OpMemoryModel)
    let err3 = SpirvValidator::verify_words(&[
        SPIRV_MAGIC,
        SPIRV_VERSION_1_5,
        0,
        10,
        0,
        (3 << 16) | 14, // OpMemoryModel
        0,
        1,
        (2 << 16) | 17, // OpCapability (illegal after OpMemoryModel)
        1,
    ])
    .expect_err("section ordering violation must fail");
    assert!(err3.iter().any(|e| e.message.contains("section ordering")));
}

#[test]
fn test_spirv_type_and_constant_deduplication() {
    let src = r#"
        @compute @workgroup_size(1)
        fn main() {
            let a: f32 = 1.0;
            let b: f32 = 1.0;
            let c: vec4<f32> = vec4<f32>(a, b, 1.0, 1.0);
            let d: vec4<f32> = vec4<f32>(1.0, 1.0, 1.0, 1.0);
            _ = c + d;
        }
    "#;
    let spirv = compile_wgsl_to_spirv(src).expect("should compile");
    // Walk instructions and count OpTypeFloat (opcode 22) and OpConstant (opcode 43) for 1.0f
    let mut pc = 5usize;
    let mut float_type_count = 0usize;
    let mut const_one_count = 0usize;
    let one_bits = 1.0_f32.to_bits();
    while pc < spirv.words.len() {
        let wc = (spirv.words[pc] >> 16) as usize;
        let op = (spirv.words[pc] & 0xFFFF) as u16;
        if op == 22 && spirv.words[pc + 2] == 32 {
            float_type_count += 1;
        }
        if op == 43 && spirv.words[pc + 3] == one_bits {
            const_one_count += 1;
        }
        pc += wc;
    }
    assert_eq!(float_type_count, 1, "OpTypeFloat 32 must be deduplicated");
    assert_eq!(const_one_count, 1, "OpConstant 1.0f must be deduplicated");
}

#[test]
fn test_cyclic_struct_and_type_alias_detection() {
    let cyclic_alias = r#"
        alias A = B;
        alias B = A;
    "#;
    let errs = compile_wgsl_to_spirv(cyclic_alias).expect_err("cyclic alias must fail");
    assert!(errs.iter().any(|e| e.message.contains("cyclic type alias")));

    let cyclic_struct = r#"
        struct Node {
            next: Node,
        };
    "#;
    let errs2 = compile_wgsl_to_spirv(cyclic_struct).expect_err("recursive struct must fail");
    assert!(errs2.iter().any(|e| e.message.contains("recursive struct")));
}

#[test]
fn test_malformed_and_hostile_shader_error_recovery() {
    // 1. Multiple syntax errors recovered in a single pass
    let broken = r#"
        struct Bad { x: ; }
        fn foo(a: f32) -> f32 {
            let y = + + ;
            return a;
        }
        fn bar() {
            let z = 123;
        }
    "#;
    let errs = compile_wgsl_to_spirv(broken).expect_err("broken syntax must fail");
    assert!(!errs.is_empty());
    // Diagnostic rendering with source snippet must not panic
    let rendered = errs[0].render_with_source(broken);
    assert!(rendered.contains('^'));

    // 2. Hostile deeply nested parentheses (must hit MAX_PARSE_DEPTH instead of stack overflow!)
    let mut hostile = String::from("fn f() { let x = ");
    for _ in 0..300 {
        hostile.push('(');
    }
    hostile.push('1');
    for _ in 0..300 {
        hostile.push(')');
    }
    hostile.push_str("; }");
    let errs_depth = compile_wgsl_to_spirv(&hostile).expect_err("deeply nested expr must fail gracefully");
    assert!(errs_depth.iter().any(|e| e.message.contains("maximum nesting depth")));
}

#[test]
fn test_stress_large_multi_entrypoint_pbr_shader() {
    let src = r#"
        const PI: f32 = 3.14159265;
        const EPSILON: f32 = 0.0001;

        struct SceneUniforms {
            view_proj: mat4x4<f32>,
            inv_view_proj: mat4x4<f32>,
            camera_pos: vec3<f32>,
            exposure: f32,
            light_dir: vec3<f32>,
            light_intensity: f32,
        };

        struct Material {
            base_color: vec4<f32>,
            metallic: f32,
            roughness: f32,
            ao: f32,
            pad: f32,
        };

        @group(0) @binding(0) var<uniform> scene: SceneUniforms;
        @group(0) @binding(1) var<uniform> mat: Material;
        @group(1) @binding(0) var albedo_map: texture_2d<f32>;
        @group(1) @binding(1) var linear_sampler: sampler;

        struct VsIn {
            @location(0) pos: vec3<f32>,
            @location(1) normal: vec3<f32>,
            @location(2) uv: vec2<f32>,
        };

        struct VsOut {
            @builtin(position) clip_pos: vec4<f32>,
            @location(0) world_pos: vec3<f32>,
            @location(1) normal: vec3<f32>,
            @location(2) uv: vec2<f32>,
        };

        fn distribution_ggx(ndoth: f32, roughness: f32) -> f32 {
            let a = roughness * roughness;
            let a2 = a * a;
            let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
            return a2 / max(PI * denom * denom, EPSILON);
        }

        fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
            let t = clamp(1.0 - cos_theta, 0.0, 1.0);
            return f0 + (vec3<f32>(1.0) - f0) * pow(t, 5.0);
        }

        @vertex
        fn vs_pbr(in: VsIn) -> VsOut {
            var out: VsOut;
            out.clip_pos = scene.view_proj * vec4<f32>(in.pos, 1.0);
            out.world_pos = in.pos;
            out.normal = normalize(in.normal);
            out.uv = in.uv;
            return out;
        }

        @fragment
        fn fs_pbr(in: VsOut) -> @location(0) vec4<f32> {
            let tex_color = textureSample(albedo_map, linear_sampler, in.uv);
            let albedo = tex_color.rgb * mat.base_color.rgb;
            let n = normalize(in.normal);
            let v = normalize(scene.camera_pos - in.world_pos);
            let l = normalize(scene.light_dir);
            let h = normalize(v + l);

            let ndotl = max(dot(n, l), 0.0);
            let ndotv = max(dot(n, v), EPSILON);
            let ndoth = max(dot(n, h), 0.0);
            let hdotv = max(dot(h, v), 0.0);

            let f0 = mix(vec3<f32>(0.04), albedo, mat.metallic);
            let ndf = distribution_ggx(ndoth, mat.roughness);
            let f = fresnel_schlick(hdotv, f0);
            let spec = (ndf * f) / max(4.0 * ndotv * ndotl, EPSILON);
            let kd = (vec3<f32>(1.0) - f) * (1.0 - mat.metallic);
            let radiance = vec3<f32>(scene.light_intensity);
            let lo = (kd * albedo / PI + spec) * radiance * ndotl;
            let ambient = albedo * 0.03 * mat.ao;
            let color = vec3<f32>(1.0) - exp(-(ambient + lo) * scene.exposure);
            return vec4<f32>(saturate(color), mat.base_color.a);
        }
    "#;

    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("full PBR shader must compile and pass SPIR-V verification");
    let report = compiled.verification.as_ref().expect("report");
    assert_eq!(report.entry_point_count, 2);
    assert_eq!(report.function_count, 4);
    assert!(report.instruction_count > 120);
}

#[test]
fn test_select_all_any_derivatives_and_packing_builtins() {
    let src = r#"
        @fragment
        fn fs_builtins(@location(0) v: vec4<f32>) -> @location(0) vec4<f32> {
            let dx = dpdx(v.xy);
            let dy = dpdy(v.xy);
            let fw = fwidth(v.x);
            let packed = pack4x8unorm(v);
            let unpacked = unpack4x8unorm(packed);
            let cond = all(v > vec4<f32>(0.0));
            let any_pos = any(v > vec4<f32>(0.5));
            let chosen = select(unpacked, v, cond && any_pos);
            return vec4<f32>(chosen.xy + dx + dy, chosen.z + fw, 1.0);
        }
    "#;
    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("builtins shader must compile and verify");
    assert_eq!(compiled.spirv.entry_points[0].stage, ShaderStage::Fragment);
}

#[test]
fn test_diagnostic_and_enable_directives_f16_capability() {
    let src = r#"
        enable f16;
        diagnostic(off, derivative_uniformity);

        @compute @workgroup_size(8)
        fn cs_f16() {
            let a: f16 = 1.5h;
            let b: f16 = 2.0h;
            let c: vec2<f16> = vec2<f16>(a, b) * 2.0h;
            _ = c;
        }
    "#;
    let compiled = compile_wgsl_with_options(src, &WgslCompileOptions::default())
        .expect("f16 shader with enable/diagnostic directives must compile");
    let report = compiled.verification.as_ref().expect("report");
    // Must emit both OpCapability Shader and OpCapability Float16
    assert_eq!(report.capability_count, 2);
}
