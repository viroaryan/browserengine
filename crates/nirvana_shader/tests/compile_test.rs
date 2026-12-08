//! Compiles shaders with our compiler and checks every module with the Khronos validator
//! (`spirv-val`, from the Android NDK or the Vulkan SDK) as an independent oracle.
//! Set `NIRVANA_SPIRV_VAL` to its path; without it the NDK location is tried and, if
//! missing, only our own checks run.

use nirvana_shader::{Stage, compile, to_bytes};
use std::path::PathBuf;
use std::process::Command;

fn validator() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("NIRVANA_SPIRV_VAL") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
    for ndk in ["android-ndk-r30", "android-ndk-r29", "android-ndk-r28"] {
        for host in ["windows-x86_64", "linux-x86_64", "darwin-x86_64"] {
            let exe = if host.starts_with("windows") { "spirv-val.exe" } else { "spirv-val" };
            let p = PathBuf::from(&home).join(".mozbuild").join(ndk).join("shader-tools").join(host).join(exe);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

fn check(name: &str, src: &str, stage: Stage) -> Vec<u32> {
    let words = compile(src, stage).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(words[0], 0x0723_0203, "{name}: magic");
    if let Some(val) = validator() {
        let dir = std::env::temp_dir().join("nirvana_shader_tests");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{name}.spv"));
        std::fs::write(&file, to_bytes(&words)).unwrap();
        let out = Command::new(&val).arg("--target-env").arg("vulkan1.0").arg(&file).output().expect("run spirv-val");
        assert!(
            out.status.success(),
            "{name}: spirv-val rejected the module:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    } else {
        eprintln!("spirv-val not found; {name} checked by our compiler only");
    }
    words
}

fn fails(src: &str, stage: Stage, needle: &str) {
    match compile(src, stage) {
        Ok(_) => panic!("expected an error containing '{needle}'"),
        Err(e) => assert!(e.message.contains(needle), "error '{e}' does not mention '{needle}'"),
    }
}

#[test]
fn minimal_vertex_and_fragment() {
    check("min_vs", "#version 450\nvoid main() { gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }", Stage::Vertex);
    check("min_fs", "#version 450\nlayout(location = 0) out vec4 color;\nvoid main() { color = vec4(1.0); }", Stage::Fragment);
}

#[test]
fn instanced_quad_vertex_shader() {
    let src = r#"
        #version 450
        layout(location = 0) in vec4 a_rect;      // x, y, w, h in pixels
        layout(location = 1) in vec4 a_color;
        layout(location = 2) in uint a_kind;
        layout(push_constant) uniform Frame { vec2 viewport; float scale; } frame;
        layout(location = 0) out vec2 v_local;
        layout(location = 1) out vec4 v_color;
        layout(location = 2) flat out uint v_kind;
        layout(location = 3) noperspective out vec2 v_size;

        vec2 corner(int i) {
            return vec2(float(i & 1), float((i >> 1) & 1));
        }

        void main() {
            vec2 c = corner(gl_VertexIndex);
            vec2 p = a_rect.xy + c * a_rect.zw;
            v_local = c * a_rect.zw;
            v_size = a_rect.zw;
            v_color = a_color;
            v_kind = a_kind;
            vec2 ndc = p / frame.viewport * 2.0 - 1.0;
            gl_Position = vec4(ndc, 0.0, 1.0);
        }
    "#;
    check("quad_vs", src, Stage::Vertex);
}

#[test]
fn sdf_fragment_shader_with_control_flow() {
    let src = r#"
        #version 450
        layout(location = 0) in vec2 v_local;
        layout(location = 1) in vec4 v_color;
        layout(location = 2) flat in uint v_kind;
        layout(location = 3) noperspective in vec2 v_size;
        layout(set = 0, binding = 0) uniform sampler2D u_atlas;
        layout(location = 0) out vec4 o_color;

        const float AA = 0.5;
        const vec2 HALF = vec2(0.5, 0.5);

        float sd_round_rect(vec2 p, vec2 half_size, float r) {
            vec2 q = abs(p) - half_size + r;
            return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
        }

        void main() {
            vec2 center = v_size * HALF;
            float d = sd_round_rect(v_local - center, center, 6.0);
            float cov = clamp(AA - d, 0.0, 1.0);
            vec4 c = v_color;
            if (v_kind == 1u) {
                c *= texture(u_atlas, v_local / v_size).r;
            } else if (v_kind == 2u) {
                float t = 0.0;
                for (int i = 0; i < 4; i++) {
                    if (i == 3) { break; }
                    t += 0.25;
                    if (t > 0.6) continue;
                }
                c.rgb = mix(c.rgb, vec3(t), 0.5);
            } else {
                float w = fwidth(d);
                cov = smoothstep(-w, w, -d);
            }
            if (cov <= 0.0) {
                discard;
            }
            o_color = c * cov;
        }
    "#;
    check("sdf_fs", src, Stage::Fragment);
}

#[test]
fn storage_and_uniform_blocks() {
    let src = r#"
        #version 450
        layout(std140, set = 0, binding = 0) uniform Globals { vec4 tint; float gamma; vec3 axis; int count; } g;
        layout(std430, set = 0, binding = 1) readonly buffer Clips { uint n; vec4 rects[]; } clips;
        layout(set = 0, binding = 2) buffer Out { float values[16]; };
        layout(location = 0) in vec2 v_pos;
        layout(location = 0) out vec4 o_color;

        bool inside(vec4 r, vec2 p) {
            return p.x >= r.x && p.y >= r.y && p.x < r.z && p.y < r.w;
        }

        void main() {
            float a = 1.0;
            for (uint i = 0u; i < clips.n; ++i) {
                if (!inside(clips.rects[i], v_pos)) { a = 0.0; break; }
            }
            values[0] = a;
            o_color = g.tint * vec4(pow(vec3(a), vec3(g.gamma)), 1.0);
        }
    "#;
    check("blocks_fs", src, Stage::Fragment);
}

#[test]
fn swizzle_writes_conversions_and_builtins() {
    let src = r#"
        #version 450
        layout(location = 0) in vec4 v;
        layout(location = 1) flat in ivec2 iv;
        layout(location = 0) out vec4 o;
        layout(set = 0, binding = 0) uniform sampler2D tex;

        int sum(ivec2 a) { return a.x + a.y; }

        void main() {
            vec4 c = vec4(v.xy, 0.0, 1.0);
            c.zw = v.wz;
            c.x += 1.0;
            c.yx = vec2(2, 3);
            ivec2 sz = textureSize(tex, 0);
            vec4 f = texelFetch(tex, ivec2(gl_FragCoord.xy) % sz, 0);
            vec4 l = textureLod(tex, v.xy, 0.0);
            uint bits = floatBitsToUint(c.x) >> 3u;
            float s = float(sum(iv)) + float(bits & 7u);
            bvec4 lt = lessThan(c, f);
            vec3 n = normalize(cross(c.xyz, vec3(0, 0, 1)));
            float k = any(lt) ? 1.0 : (all(lt) ? 0.5 : 0.25);
            o = mix(c, l, k) + vec4(n, s) * step(0.5, v.x) + mod(v, 2.0) + clamp(f, vec4(0.0), vec4(1.0))
                + vec4(atan(v.y, v.x), sign(-2.0), inversesqrt(4.0), exp2(1.0));
            o.a = max(o.a, 0.0) * (gl_FrontFacing ? 1.0 : -1.0);
            int j = 5;
            j -= 1;
            j = -j * 2 / 3 << 1;
            while (j < 10) { j += 3; }
            o.r += float(j);
        }
    "#;
    check("misc_fs", src, Stage::Fragment);
}

#[test]
fn reports_errors_with_positions() {
    fails("void main() { x = 1.0; }", Stage::Fragment, "'x' is not declared");
    fails("layout(location=0) out vec4 o; void main() { o = vec3(1.0); }", Stage::Fragment, "cannot convert vec3 to vec4");
    fails("void main() { float x = 1.0 % 2.0; }", Stage::Fragment, "use mod()");
    fails("void f() { f(); } void main() {}", Stage::Fragment, "unknown function 'f'");
    fails("layout(location=0) in int i; void main() {}", Stage::Fragment, "must be 'flat'");
    fails("void main() { discard; }", Stage::Vertex, "only allowed in fragment");
    fails("void main() { break; }", Stage::Fragment, "outside a loop");
    fails("void foo() {}", Stage::Fragment, "no 'void main()'");
    fails("void main() { mat4 m; }", Stage::Fragment, "matrix types are not supported");
    fails("layout(location=0) in vec2 p; void main() { p.x = 1.0; }", Stage::Fragment, "read-only");
    fails("layout(location=0) out vec4 o; void main() { o.xx = vec2(1.0); }", Stage::Fragment, "repeated components");
    let e = compile("void main() {\n  float a = ;\n}", Stage::Fragment).unwrap_err();
    assert_eq!((e.line, e.col), (2, 13));
}

#[test]
fn constants_fold() {
    // A body made only of constant expressions must not emit arithmetic instructions.
    let words = check(
        "fold_fs",
        "layout(location=0) out vec4 o; const float K = 2.0 * 3.0 - 1.0; void main() { o = vec4(K / 5.0, -K, float(1 << 4), 1.0); }",
        Stage::Fragment,
    );
    let mut i = 5;
    while i < words.len() {
        let (len, opcode) = ((words[i] >> 16) as usize, words[i] & 0xffff);
        assert!(!(126..=141).contains(&opcode), "unexpected arithmetic opcode {opcode}");
        i += len.max(1);
    }
}

#[test]
fn compiles_fast() {
    let fs = r#"
        layout(location = 0) in vec2 p; layout(location = 0) out vec4 o;
        float f(float x) { return x * x + 1.0; }
        void main() { float a = 0.0; for (int i = 0; i < 8; i++) { a += f(float(i)) * p.x; } o = vec4(a); }
    "#;
    let t = std::time::Instant::now();
    for _ in 0..200 {
        compile(fs, Stage::Fragment).unwrap();
    }
    let per = t.elapsed() / 200;
    assert!(per.as_millis() < 5, "compile took {per:?}");
}
