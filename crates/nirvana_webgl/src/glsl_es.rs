//! GLSL ES 1.00 Preprocessor, Reflection Extractor, and GLSL 4.50 -> SPIR-V Translator
//! (wired directly into Nirvana's sovereign `nirvana_shader` Vulkan compiler).
#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::gl;

/// GLSL ES 1.00 data type for attributes, uniforms, and varyings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlslType {
    Float,
    Vec2,
    Vec3,
    Vec4,
    Int,
    Ivec2,
    Ivec3,
    Ivec4,
    Bool,
    Bvec2,
    Bvec3,
    Bvec4,
    Mat2,
    Mat3,
    Mat4,
    Sampler2D,
    SamplerCube,
}

impl GlslType {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "float" => Some(Self::Float),
            "vec2" => Some(Self::Vec2),
            "vec3" => Some(Self::Vec3),
            "vec4" => Some(Self::Vec4),
            "int" => Some(Self::Int),
            "ivec2" => Some(Self::Ivec2),
            "ivec3" => Some(Self::Ivec3),
            "ivec4" => Some(Self::Ivec4),
            "bool" => Some(Self::Bool),
            "bvec2" => Some(Self::Bvec2),
            "bvec3" => Some(Self::Bvec3),
            "bvec4" => Some(Self::Bvec4),
            "mat2" => Some(Self::Mat2),
            "mat3" => Some(Self::Mat3),
            "mat4" => Some(Self::Mat4),
            "sampler2D" => Some(Self::Sampler2D),
            "samplerCube" => Some(Self::SamplerCube),
            _ => None,
        }
    }

    pub fn as_glsl(&self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Vec2 => "vec2",
            Self::Vec3 => "vec3",
            Self::Vec4 => "vec4",
            Self::Int => "int",
            Self::Ivec2 => "ivec2",
            Self::Ivec3 => "ivec3",
            Self::Ivec4 => "ivec4",
            Self::Bool => "bool",
            Self::Bvec2 => "bvec2",
            Self::Bvec3 => "bvec3",
            Self::Bvec4 => "bvec4",
            Self::Mat2 => "mat2",
            Self::Mat3 => "mat3",
            Self::Mat4 => "mat4",
            Self::Sampler2D => "sampler2D",
            Self::SamplerCube => "samplerCube",
        }
    }

    pub fn gl_enum(&self) -> gl::GLenum {
        match self {
            Self::Float => gl::FLOAT,
            Self::Vec2 => gl::FLOAT_VEC2,
            Self::Vec3 => gl::FLOAT_VEC3,
            Self::Vec4 => gl::FLOAT_VEC4,
            Self::Int => gl::INT,
            Self::Ivec2 => gl::INT_VEC2,
            Self::Ivec3 => gl::INT_VEC3,
            Self::Ivec4 => gl::INT_VEC4,
            Self::Bool => gl::BOOL,
            Self::Bvec2 => gl::BOOL_VEC2,
            Self::Bvec3 => gl::BOOL_VEC3,
            Self::Bvec4 => gl::BOOL_VEC4,
            Self::Mat2 => gl::FLOAT_MAT2,
            Self::Mat3 => gl::FLOAT_MAT3,
            Self::Mat4 => gl::FLOAT_MAT4,
            Self::Sampler2D => gl::SAMPLER_2D,
            Self::SamplerCube => gl::SAMPLER_CUBE,
        }
    }

    pub fn is_sampler(&self) -> bool {
        matches!(self, Self::Sampler2D | Self::SamplerCube)
    }

    pub fn num_components(&self) -> usize {
        match self {
            Self::Float | Self::Int | Self::Bool | Self::Sampler2D | Self::SamplerCube => 1,
            Self::Vec2 | Self::Ivec2 | Self::Bvec2 => 2,
            Self::Vec3 | Self::Ivec3 | Self::Bvec3 => 3,
            Self::Vec4 | Self::Ivec4 | Self::Bvec4 | Self::Mat2 => 4,
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }
}

/// Reflected shader interface variable (`attribute`, `uniform`, or `varying`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderVarDecl {
    pub name: String,
    pub ty: GlslType,
    pub array_len: Option<usize>,
    pub location: u32,
}

/// Result of analyzing and translating a GLSL ES 1.00 shader.
#[derive(Debug, Clone)]
pub struct TranslatedShader {
    pub stage: nirvana_shader::Stage,
    pub preprocessed_es: String,
    pub glsl450: String,
    /// Optional compiled Vulkan SPIR-V 1.0 module (emitted via `nirvana_shader::compile`).
    pub spirv: Option<Vec<u32>>,
    pub attributes: Vec<ShaderVarDecl>,
    pub uniforms: Vec<ShaderVarDecl>,
    pub varyings: Vec<ShaderVarDecl>,
}

/// Strips `//` and `/* ... */` comments and expands basic `#define` / `#ifdef` / `#ifndef` / `#endif`
/// directives common in WebGL 1.0 shaders (Three.js, MapLibre, Shadertoy).
pub fn preprocess_glsl_es(source: &str) -> Result<String, String> {
    let no_comments = strip_comments(source);
    let mut defines: HashMap<String, String> = HashMap::new();
    defines.insert("GL_ES".into(), "1".into());
    defines.insert("GL_FRAGMENT_PRECISION_HIGH".into(), "1".into());

    let mut out = String::with_capacity(no_comments.len());
    let mut cond_stack: Vec<bool> = Vec::new();

    for raw_line in no_comments.lines() {
        let trimmed = raw_line.trim();
        let active = cond_stack.iter().all(|&b| b);

        if let Some(rest) = trimmed.strip_prefix('#') {
            let directive = rest.trim();
            if let Some(sym) = directive.strip_prefix("ifdef ") {
                let name = sym.trim();
                cond_stack.push(active && defines.contains_key(name));
            } else if let Some(sym) = directive.strip_prefix("ifndef ") {
                let name = sym.trim();
                cond_stack.push(active && !defines.contains_key(name));
            } else if let Some(expr) = directive.strip_prefix("if ") {
                let val = eval_pp_cond(expr.trim(), &defines);
                cond_stack.push(active && val);
            } else if directive == "else" {
                let len = cond_stack.len();
                if len > 0 {
                    let parent_active = cond_stack[..len - 1].iter().all(|&b| b);
                    let top = &mut cond_stack[len - 1];
                    *top = parent_active && !*top;
                }
            } else if directive.starts_with("endif") {
                cond_stack.pop();
            } else if active && let Some(def) = directive.strip_prefix("define ") {
                let def = def.trim();
                if let Some((k, v)) = def.split_once(char::is_whitespace) {
                    defines.insert(k.trim().to_string(), v.trim().to_string());
                } else if !def.is_empty() {
                    defines.insert(def.to_string(), "1".into());
                }
            } else if active && let Some(sym) = directive.strip_prefix("undef ") {
                defines.remove(sym.trim());
            }
            // `#version`, `#extension`, `#pragma` are stripped from ES 1.00 body.
            out.push('\n');
            continue;
        }

        if !active {
            out.push('\n');
            continue;
        }

        let expanded = expand_macros(raw_line, &defines);
        out.push_str(&expanded);
        out.push('\n');
    }

    if !cond_stack.is_empty() {
        return Err("unterminated #if/#ifdef directive".into());
    }
    Ok(out)
}

fn eval_pp_cond(expr: &str, defines: &HashMap<String, String>) -> bool {
    let e = expr.trim();
    if let Some(rest) = e.strip_prefix("defined(").and_then(|s| s.strip_suffix(')')) {
        return defines.contains_key(rest.trim());
    }
    if let Some(rest) = e.strip_prefix("!defined(").and_then(|s| s.strip_suffix(')')) {
        return !defines.contains_key(rest.trim());
    }
    if let Some(val) = defines.get(e) {
        return val.trim() != "0" && !val.trim().is_empty();
    }
    e.parse::<i64>().map(|n| n != 0).unwrap_or(false)
}

fn expand_macros(line: &str, defines: &HashMap<String, String>) -> String {
    if defines.len() <= 2 {
        return line.to_string();
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &line[start..i];
            if let Some(val) = defines.get(ident) {
                out.push_str(val);
            } else {
                out.push_str(ident);
            }
        } else {
            out.push(b as char);
            i += 1;
        }
    }
    out
}

/// Deepest bracket nesting a shader may use.
pub const MAX_SHADER_NESTING: usize = 64;
/// Most operators one statement may hold (ANGLE refuses past a similar expression
/// complexity), and most `if`/`for`/`while`/`else` one statement may chain without braces.
pub const MAX_STATEMENT_OPERATORS: usize = 256;
pub const MAX_STATEMENT_CONTROL: usize = 64;

/// Refuses a shader whose nesting the parsers, checker, compiler and interpreter (all
/// recursive) would have to follow to a depth the stack cannot hold. A page's shader with
/// 300 nested parentheses, a 1,000-term sum or a long `if (a) if (b) ...` chain overflowed
/// the stack and closed the browser; GLSL ES 1.00 and the WebGL conformance tests let a
/// compiler fail such a shader instead.
fn check_complexity(src: &str) -> Result<(), String> {
    let b = src.as_bytes();
    let (mut depth, mut ops, mut control) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if matches!(&src[start..i], "if" | "for" | "while" | "else" | "do") {
                control += 1;
                if control > MAX_STATEMENT_CONTROL {
                    return Err("ERROR: statement nests too many if/for/while without braces".into());
                }
            }
            continue;
        }
        match c {
            b'(' | b'[' | b'{' => {
                depth += 1;
                if depth > MAX_SHADER_NESTING {
                    return Err(format!("ERROR: shader nests brackets deeper than {MAX_SHADER_NESTING}"));
                }
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'+' | b'-' | b'*' | b'/' | b'%' | b'<' | b'>' | b'=' | b'!' | b'&' | b'|' | b'^' | b'~' | b'?' => {
                ops += 1;
                if ops > MAX_STATEMENT_OPERATORS {
                    return Err(format!("ERROR: statement has more than {MAX_STATEMENT_OPERATORS} operators"));
                }
            }
            _ => {}
        }
        if matches!(c, b';' | b'{' | b'}') {
            ops = 0;
            control = 0;
        }
        i += 1;
    }
    Ok(())
}

/// Puts every top-level statement on a line of its own: the declarations below are read
/// a line at a time, and a minified shader (`attribute vec2 p; void main() { ... }` on one
/// line) otherwise lost every attribute, uniform and varying after the first.
fn split_top_level_statements(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut depth = 0i32;
    for c in src.chars() {
        out.push(c);
        match c {
            '{' | '(' => depth += 1,
            '}' | ')' => {
                depth -= 1;
                if depth == 0 && c == '}' {
                    out.push('\n');
                }
            }
            ';' if depth == 0 => out.push('\n'),
            _ => {}
        }
    }
    out
}

fn strip_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Analyzes GLSL ES 1.00 source, extracts interface declarations (`attribute`, `uniform`, `varying`),
/// translates to Vulkan GLSL 4.50, and compiles to SPIR-V 1.0 via `nirvana_shader` when compatible.
pub fn translate_glsl_es(
    source: &str,
    stage: nirvana_shader::Stage,
    varying_locations: Option<&HashMap<String, u32>>,
) -> Result<TranslatedShader, String> {
    let preprocessed = preprocess_glsl_es(source)?;
    check_complexity(&preprocessed)?;
    let mut attributes = Vec::new();
    let mut uniforms = Vec::new();
    let mut varyings = Vec::new();
    let mut body_lines = Vec::new();

    let mut next_attr_loc = 0u32;
    let mut next_vary_loc = 0u32;
    let mut next_uni_loc = 0u32;

    let split = split_top_level_statements(&preprocessed);
    for raw_line in split.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip standalone `precision mediump float;` statements.
        if trimmed.starts_with("precision ") && trimmed.ends_with(';') {
            continue;
        }
        if let Some(decl) = parse_interface_decl(trimmed, "attribute") {
            let (ty, name, arr) = decl;
            attributes.push(ShaderVarDecl { name, ty, array_len: arr, location: next_attr_loc });
            next_attr_loc += 1;
            continue;
        }
        if let Some(decl) = parse_interface_decl(trimmed, "uniform") {
            let (ty, name, arr) = decl;
            uniforms.push(ShaderVarDecl { name, ty, array_len: arr, location: next_uni_loc });
            next_uni_loc += 1;
            continue;
        }
        if let Some(decl) = parse_interface_decl(trimmed, "varying") {
            let (ty, name, arr) = decl;
            let loc = varying_locations
                .and_then(|m| m.get(&name).copied())
                .unwrap_or_else(|| {
                    let l = next_vary_loc;
                    next_vary_loc += 1;
                    l
                });
            varyings.push(ShaderVarDecl { name, ty, array_len: arr, location: loc });
            continue;
        }
        body_lines.push(strip_inline_precision(raw_line));
    }

    // Build Vulkan GLSL 4.50 source for `nirvana_shader`.
    let mut glsl450 = String::from("#version 450\n");
    for a in &attributes {
        glsl450.push_str(&format!(
            "layout(location = {}) in {} {};\n",
            a.location,
            a.ty.as_glsl(),
            a.name
        ));
    }
    for v in &varyings {
        let dir = match stage {
            nirvana_shader::Stage::Vertex => "out",
            nirvana_shader::Stage::Fragment => "in",
        };
        glsl450.push_str(&format!(
            "layout(location = {}) {} {} {};\n",
            v.location,
            dir,
            v.ty.as_glsl(),
            v.name
        ));
    }
    if stage == nirvana_shader::Stage::Fragment {
        glsl450.push_str("layout(location = 0) out vec4 _nirvana_frag_color;\n");
    }

    let non_samplers: Vec<&ShaderVarDecl> = uniforms.iter().filter(|u| !u.ty.is_sampler()).collect();
    if !non_samplers.is_empty() {
        glsl450.push_str("layout(set = 0, binding = 0) uniform _NirvanaUbo {\n");
        for u in &non_samplers {
            glsl450.push_str(&format!("    {} {};\n", u.ty.as_glsl(), u.name));
        }
        glsl450.push_str("};\n");
    }
    for (binding, u) in (1u32..).zip(uniforms.iter().filter(|u| u.ty.is_sampler())) {
        glsl450.push_str(&format!(
            "layout(set = 0, binding = {}) uniform {} {};\n",
            binding,
            u.ty.as_glsl(),
            u.name
        ));
    }

    let mut body = body_lines.join("\n");
    body = body.replace("texture2D(", "texture(");
    if stage == nirvana_shader::Stage::Fragment {
        body = body.replace("gl_FragColor", "_nirvana_frag_color");
    }
    glsl450.push_str(&body);
    glsl450.push('\n');

    // Attempt Vulkan SPIR-V compilation via Nirvana's sovereign `nirvana_shader` compiler!
    let spirv = nirvana_shader::compile(&glsl450, stage).ok();

    Ok(TranslatedShader {
        stage,
        preprocessed_es: preprocessed,
        glsl450,
        spirv,
        attributes,
        uniforms,
        varyings,
    })
}

fn parse_interface_decl(line: &str, qualifier: &str) -> Option<(GlslType, String, Option<usize>)> {
    let rest = line.strip_prefix(qualifier)?.trim_start();
    if !line.starts_with(&format!("{qualifier} ")) && !line.starts_with(&format!("{qualifier}\t")) {
        return None;
    }
    let body = rest.strip_suffix(';')?.trim();
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let mut idx = 0;
    if matches!(tokens[idx], "lowp" | "mediump" | "highp") {
        idx += 1;
    }
    let ty = GlslType::parse(tokens.get(idx)?)?;
    let name_part = *tokens.get(idx + 1)?;
    if let Some((n, arr_s)) = name_part.split_once('[') {
        let len = arr_s.trim_end_matches(']').trim().parse::<usize>().ok();
        Some((ty, n.to_string(), len))
    } else {
        Some((ty, name_part.to_string(), None))
    }
}

fn strip_inline_precision(line: &str) -> String {
    line.replace("highp ", "")
        .replace("mediump ", "")
        .replace("lowp ", "")
}
