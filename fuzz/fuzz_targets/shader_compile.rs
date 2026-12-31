#![no_main]
use libfuzzer_sys::fuzz_target;

// Shader source from a page. Byte 0 picks the path: WebGL GLSL ES (translated, then
// compiled to SPIR-V), plain GLSL to SPIR-V, or WGSL (WebGPU) to SPIR-V.
fuzz_target!(|data: &[u8]| {
    use nirvana_shader::Stage;
    if data.len() < 2 || data.len() > 32_768 {
        return;
    }
    let Ok(src) = std::str::from_utf8(&data[1..]) else {
        return;
    };
    let stage = if data[0] & 1 == 0 { Stage::Vertex } else { Stage::Fragment };
    match (data[0] >> 1) % 3 {
        0 => {
            let _ = nirvana_webgl::translate_glsl_es(src, stage, None);
        }
        1 => {
            if let Ok(words) = nirvana_shader::compile(src, stage) {
                let _ = nirvana_shader::to_bytes(&words);
            }
        }
        _ => {
            let _ = nirvana_shader::compile_wgsl_to_spirv(src);
        }
    }
});
