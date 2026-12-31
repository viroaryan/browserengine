//! Complete WebGL 1.0 / OpenGL ES 2.0 `WebGlContext` State Machine (`#![forbid(unsafe_code)]`).
#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::gl::{self, GLbitfield, GLenum, GLint, GLsizei, GLuint};
use crate::glsl_es::{ShaderVarDecl, TranslatedShader, translate_glsl_es};
use crate::raster::{
    RasterState, RenderTarget, ShadedVertex, rasterize_line, rasterize_point, rasterize_triangle,
};
use crate::shader_eval::{CompiledGlsl, GlslVal, ShaderExecEnv, parse_glsl_es};
use crate::texture::Texture2D;

pub const MAX_VERTEX_ATTRIBS: usize = 16;
pub const MAX_TEXTURE_UNITS: usize = 16;
/// The largest texture, renderbuffer and drawing buffer side (`MAX_TEXTURE_SIZE`).
pub const MAX_SIZE: u32 = 4096;

/// Handle IDs returned to callers / JS bindings.
pub type BufferId = GLuint;
pub type ShaderId = GLuint;
pub type ProgramId = GLuint;
pub type TextureId = GLuint;
pub type FramebufferId = GLuint;
pub type RenderbufferId = GLuint;

/// Reflection metadata returned by `getActiveAttrib` / `getActiveUniform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveInfo {
    pub name: String,
    pub size: GLint,
    pub gl_type: GLenum,
}

#[derive(Debug, Clone)]
struct ShaderObj {
    shader_type: GLenum,
    source: String,
    compiled: bool,
    info_log: String,
    translated: Option<TranslatedShader>,
    ast: Option<CompiledGlsl>,
}

#[derive(Debug, Clone)]
struct ProgramObj {
    vert_shader: Option<ShaderId>,
    frag_shader: Option<ShaderId>,
    linked: bool,
    info_log: String,
    vert_ast: Option<CompiledGlsl>,
    frag_ast: Option<CompiledGlsl>,
    vert_spirv: Option<Vec<u32>>,
    frag_spirv: Option<Vec<u32>>,
    attributes: Vec<ShaderVarDecl>,
    uniforms: Vec<ShaderVarDecl>,
    varyings: Vec<ShaderVarDecl>,
    attrib_locs: HashMap<String, u32>,
    uniform_locs: HashMap<String, i32>,
    uniform_values: HashMap<String, GlslVal>,
}

#[derive(Debug, Clone)]
struct VertexAttribBinding {
    enabled: bool,
    buffer: Option<BufferId>,
    size: i32,
    data_type: GLenum,
    normalized: bool,
    stride: i32,
    offset: usize,
    generic_val: [f32; 4],
}

impl Default for VertexAttribBinding {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: None,
            size: 4,
            data_type: gl::FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            generic_val: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

#[derive(Debug, Clone, Default)]
struct FramebufferObj {
    color_tex: Option<TextureId>,
    depth_rb: Option<RenderbufferId>,
}

#[derive(Debug, Clone, Default)]
struct RenderbufferObj {
    internal_format: GLenum,
    width: u32,
    height: u32,
    depth_buf: Vec<f32>,
}

/// Complete WebGL 1.0 Rendering Context (RGBA8 color buffer + f32 depth buffer + GLES 2.0 state).
pub struct WebGlContext {
    width: u32,
    height: u32,
    /// Bottom-up RGBA8 default framebuffer matching OpenGL/WebGL convention (`y = 0` at bottom).
    color_buf: Vec<u8>,
    depth_buf: Vec<f32>,
    clear_color: [f32; 4],
    clear_depth: f32,
    raster: RasterState,
    last_error: GLenum,

    next_id: GLuint,
    buffers: HashMap<BufferId, Vec<u8>>,
    bound_array_buffer: Option<BufferId>,
    bound_element_buffer: Option<BufferId>,

    shaders: HashMap<ShaderId, ShaderObj>,
    programs: HashMap<ProgramId, ProgramObj>,
    current_program: Option<ProgramId>,

    attribs: Vec<VertexAttribBinding>,

    textures: HashMap<TextureId, Texture2D>,
    active_texture_unit: usize,
    bound_textures_2d: [Option<TextureId>; MAX_TEXTURE_UNITS],
    unpack_flip_y: bool,
    unpack_premultiply_alpha: bool,

    framebuffers: HashMap<FramebufferId, FramebufferObj>,
    bound_framebuffer: Option<FramebufferId>,
    renderbuffers: HashMap<RenderbufferId, RenderbufferObj>,
    bound_renderbuffer: Option<RenderbufferId>,
}

impl WebGlContext {
    pub fn new(width: u32, height: u32) -> Self {
        // The size comes from the page's canvas; a drawing buffer may be smaller than
        // asked (WebGL 1.0 §2.2), and past the advertised limit it would only exhaust memory.
        let w = width.clamp(1, MAX_SIZE);
        let h = height.clamp(1, MAX_SIZE);
        let px = (w as usize) * (h as usize);
        Self {
            width: w,
            height: h,
            color_buf: vec![0u8; px * 4],
            depth_buf: vec![1.0f32; px],
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            raster: RasterState::new(w, h),
            last_error: gl::NO_ERROR,
            next_id: 1,
            buffers: HashMap::new(),
            bound_array_buffer: None,
            bound_element_buffer: None,
            shaders: HashMap::new(),
            programs: HashMap::new(),
            current_program: None,
            attribs: vec![VertexAttribBinding::default(); MAX_VERTEX_ATTRIBS],
            textures: HashMap::new(),
            active_texture_unit: 0,
            bound_textures_2d: [None; MAX_TEXTURE_UNITS],
            unpack_flip_y: false,
            unpack_premultiply_alpha: false,
            framebuffers: HashMap::new(),
            bound_framebuffer: None,
            renderbuffers: HashMap::new(),
            bound_renderbuffer: None,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Resizes the default drawing buffer and resets viewport to `(0, 0, width, height)`.
    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.clamp(1, MAX_SIZE);
        let h = height.clamp(1, MAX_SIZE);
        self.width = w;
        self.height = h;
        let px = (w as usize) * (h as usize);
        self.color_buf.resize(px * 4, 0);
        self.depth_buf.resize(px, 1.0);
        self.raster.viewport = [0, 0, w as i32, h as i32];
    }

    /// Returns a top-down RGBA8 copy of the default framebuffer suitable for compositing onto a webpage canvas.
    pub fn framebuffer_rgba8_top_down(&self) -> Vec<u8> {
        let row_bytes = (self.width as usize) * 4;
        let mut out = vec![0u8; self.color_buf.len()];
        for y in 0..self.height as usize {
            let src_y = (self.height as usize - 1) - y;
            out[y * row_bytes..(y + 1) * row_bytes]
                .copy_from_slice(&self.color_buf[src_y * row_bytes..(src_y + 1) * row_bytes]);
        }
        out
    }

    /// Returns the compiled Vulkan SPIR-V bytecode `(vert, frag)` for a linked program, if available.
    #[allow(clippy::type_complexity)]
    pub fn program_spirv(&self, prog_id: ProgramId) -> Option<(Option<&[u32]>, Option<&[u32]>)> {
        let p = self.programs.get(&prog_id)?;
        Some((p.vert_spirv.as_deref(), p.frag_spirv.as_deref()))
    }

    fn alloc_id(&mut self) -> GLuint {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn record_error(&mut self, err: GLenum) {
        if self.last_error == gl::NO_ERROR {
            self.last_error = err;
        }
    }

    pub fn get_error(&mut self) -> GLenum {
        let e = self.last_error;
        self.last_error = gl::NO_ERROR;
        e
    }

    // ---- State & Clearing ----

    pub fn viewport(&mut self, x: GLint, y: GLint, w: GLsizei, h: GLsizei) {
        if w < 0 || h < 0 {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        self.raster.viewport = [x, y, w, h];
    }

    pub fn scissor(&mut self, x: GLint, y: GLint, w: GLsizei, h: GLsizei) {
        if w < 0 || h < 0 {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        self.raster.scissor = [x, y, w, h];
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0)];
    }

    pub fn clear_depth(&mut self, depth: f32) {
        self.clear_depth = depth.clamp(0.0, 1.0);
    }

    pub fn color_mask(&mut self, r: bool, g: bool, b: bool, a: bool) {
        self.raster.color_mask = [r, g, b, a];
    }

    pub fn depth_mask(&mut self, flag: bool) {
        self.raster.depth_mask = flag;
    }

    pub fn depth_func(&mut self, func: GLenum) {
        self.raster.depth_func = func;
    }

    pub fn cull_face(&mut self, mode: GLenum) {
        self.raster.cull_face_mode = mode;
    }

    pub fn front_face(&mut self, mode: GLenum) {
        self.raster.front_face = mode;
    }

    pub fn blend_func(&mut self, sfactor: GLenum, dfactor: GLenum) {
        self.blend_func_separate(sfactor, dfactor, sfactor, dfactor);
    }

    pub fn blend_func_separate(
        &mut self,
        src_rgb: GLenum,
        dst_rgb: GLenum,
        src_alpha: GLenum,
        dst_alpha: GLenum,
    ) {
        self.raster.blend_src_rgb = src_rgb;
        self.raster.blend_dst_rgb = dst_rgb;
        self.raster.blend_src_alpha = src_alpha;
        self.raster.blend_dst_alpha = dst_alpha;
    }

    pub fn blend_equation(&mut self, mode: GLenum) {
        self.raster.blend_eq_rgb = mode;
        self.raster.blend_eq_alpha = mode;
    }

    pub fn blend_equation_separate(&mut self, mode_rgb: GLenum, mode_alpha: GLenum) {
        self.raster.blend_eq_rgb = mode_rgb;
        self.raster.blend_eq_alpha = mode_alpha;
    }

    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.raster.blend_color = [r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0)];
    }

    pub fn enable(&mut self, cap: GLenum) {
        self.set_cap(cap, true);
    }

    pub fn disable(&mut self, cap: GLenum) {
        self.set_cap(cap, false);
    }

    fn set_cap(&mut self, cap: GLenum, val: bool) {
        match cap {
            gl::DEPTH_TEST => self.raster.depth_test = val,
            gl::BLEND => self.raster.blend_enabled = val,
            gl::CULL_FACE => self.raster.cull_face_enabled = val,
            gl::SCISSOR_TEST => self.raster.scissor_enabled = val,
            gl::DITHER | gl::STENCIL_TEST | gl::POLYGON_OFFSET_FILL => {}
            _ => self.record_error(gl::INVALID_ENUM),
        }
    }

    pub fn pixel_storei(&mut self, pname: GLenum, param: GLint) {
        match pname {
            gl::UNPACK_FLIP_Y_WEBGL => self.unpack_flip_y = param != 0,
            gl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => self.unpack_premultiply_alpha = param != 0,
            gl::UNPACK_ALIGNMENT => {}
            _ => {}
        }
    }

    pub fn clear(&mut self, mask: GLbitfield) {
        let cr = (self.clear_color[0] * 255.0 + 0.5) as u8;
        let cg = (self.clear_color[1] * 255.0 + 0.5) as u8;
        let cb = (self.clear_color[2] * 255.0 + 0.5) as u8;
        let ca = (self.clear_color[3] * 255.0 + 0.5) as u8;
        let cd = self.clear_depth;
        let cm = self.raster.color_mask;
        let scissor = if self.raster.scissor_enabled { Some(self.raster.scissor) } else { None };

        if let Some(fbo_id) = self.bound_framebuffer {
            let fbo = self.framebuffers.get(&fbo_id).cloned();
            if let Some(fbo) = fbo {
                if (mask & gl::COLOR_BUFFER_BIT) != 0
                    && let Some(tid) = fbo.color_tex
                    && let Some(tex) = self.textures.get_mut(&tid)
                    && let Some((w, h, buf)) = tex.base_pixels_mut()
                {
                    clear_rgba_region(buf, w, h, [cr, cg, cb, ca], cm, scissor);
                }
                if (mask & gl::DEPTH_BUFFER_BIT) != 0
                    && self.raster.depth_mask
                    && let Some(rbid) = fbo.depth_rb
                    && let Some(rb) = self.renderbuffers.get_mut(&rbid)
                {
                    clear_depth_region(&mut rb.depth_buf, rb.width, rb.height, cd, scissor);
                }
            }
            return;
        }

        if (mask & gl::COLOR_BUFFER_BIT) != 0 {
            clear_rgba_region(&mut self.color_buf, self.width, self.height, [cr, cg, cb, ca], cm, scissor);
        }
        if (mask & gl::DEPTH_BUFFER_BIT) != 0 && self.raster.depth_mask {
            clear_depth_region(&mut self.depth_buf, self.width, self.height, cd, scissor);
        }
    }

    // ---- Buffers ----

    pub fn create_buffer(&mut self) -> BufferId {
        let id = self.alloc_id();
        self.buffers.insert(id, Vec::new());
        id
    }

    pub fn delete_buffer(&mut self, id: BufferId) {
        self.buffers.remove(&id);
        if self.bound_array_buffer == Some(id) {
            self.bound_array_buffer = None;
        }
        if self.bound_element_buffer == Some(id) {
            self.bound_element_buffer = None;
        }
    }

    pub fn bind_buffer(&mut self, target: GLenum, buffer: Option<BufferId>) {
        match target {
            gl::ARRAY_BUFFER => self.bound_array_buffer = buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.bound_element_buffer = buffer,
            _ => self.record_error(gl::INVALID_ENUM),
        }
    }

    pub fn buffer_data(&mut self, target: GLenum, data: &[u8]) {
        let bound = match target {
            gl::ARRAY_BUFFER => self.bound_array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.bound_element_buffer,
            _ => {
                self.record_error(gl::INVALID_ENUM);
                return;
            }
        };
        let Some(id) = bound else {
            self.record_error(gl::INVALID_OPERATION);
            return;
        };
        self.buffers.insert(id, data.to_vec());
    }

    pub fn buffer_sub_data(&mut self, target: GLenum, offset: usize, data: &[u8]) {
        let bound = match target {
            gl::ARRAY_BUFFER => self.bound_array_buffer,
            gl::ELEMENT_ARRAY_BUFFER => self.bound_element_buffer,
            _ => {
                self.record_error(gl::INVALID_ENUM);
                return;
            }
        };
        let Some(id) = bound else {
            self.record_error(gl::INVALID_OPERATION);
            return;
        };
        if let Some(buf) = self.buffers.get_mut(&id) {
            if offset.checked_add(data.len()).is_none_or(|end| end > buf.len()) {
                self.record_error(gl::INVALID_VALUE);
                return;
            }
            buf[offset..offset + data.len()].copy_from_slice(data);
        }
    }

    // ---- Shaders & Programs ----

    pub fn create_shader(&mut self, shader_type: GLenum) -> Option<ShaderId> {
        if shader_type != gl::VERTEX_SHADER && shader_type != gl::FRAGMENT_SHADER {
            self.record_error(gl::INVALID_ENUM);
            return None;
        }
        let id = self.alloc_id();
        self.shaders.insert(
            id,
            ShaderObj {
                shader_type,
                source: String::new(),
                compiled: false,
                info_log: String::new(),
                translated: None,
                ast: None,
            },
        );
        Some(id)
    }

    pub fn shader_source(&mut self, id: ShaderId, source: &str) {
        if let Some(s) = self.shaders.get_mut(&id) {
            s.source = source.to_string();
        } else {
            self.record_error(gl::INVALID_VALUE);
        }
    }

    pub fn compile_shader(&mut self, id: ShaderId) {
        let Some(s) = self.shaders.get_mut(&id) else {
            self.record_error(gl::INVALID_VALUE);
            return;
        };
        let stage = if s.shader_type == gl::VERTEX_SHADER {
            nirvana_shader::Stage::Vertex
        } else {
            nirvana_shader::Stage::Fragment
        };
        match translate_glsl_es(&s.source, stage, None) {
            Ok(trans) => match parse_glsl_es(&trans.preprocessed_es) {
                Ok(ast) => {
                    s.compiled = true;
                    s.info_log.clear();
                    s.translated = Some(trans);
                    s.ast = Some(ast);
                }
                Err(e) => {
                    s.compiled = false;
                    s.info_log = e;
                    s.translated = None;
                    s.ast = None;
                }
            },
            Err(e) => {
                s.compiled = false;
                s.info_log = e;
            }
        }
    }

    pub fn get_shader_compile_status(&self, id: ShaderId) -> bool {
        self.shaders.get(&id).is_some_and(|s| s.compiled)
    }

    pub fn get_shader_info_log(&self, id: ShaderId) -> String {
        self.shaders.get(&id).map(|s| s.info_log.clone()).unwrap_or_default()
    }

    pub fn delete_shader(&mut self, id: ShaderId) {
        self.shaders.remove(&id);
    }

    pub fn create_program(&mut self) -> ProgramId {
        let id = self.alloc_id();
        self.programs.insert(
            id,
            ProgramObj {
                vert_shader: None,
                frag_shader: None,
                linked: false,
                info_log: String::new(),
                vert_ast: None,
                frag_ast: None,
                vert_spirv: None,
                frag_spirv: None,
                attributes: Vec::new(),
                uniforms: Vec::new(),
                varyings: Vec::new(),
                attrib_locs: HashMap::new(),
                uniform_locs: HashMap::new(),
                uniform_values: HashMap::new(),
            },
        );
        id
    }

    pub fn attach_shader(&mut self, prog_id: ProgramId, shader_id: ShaderId) {
        let Some(stype) = self.shaders.get(&shader_id).map(|s| s.shader_type) else {
            self.record_error(gl::INVALID_VALUE);
            return;
        };
        let Some(prog) = self.programs.get_mut(&prog_id) else {
            self.record_error(gl::INVALID_VALUE);
            return;
        };
        if stype == gl::VERTEX_SHADER {
            prog.vert_shader = Some(shader_id);
        } else {
            prog.frag_shader = Some(shader_id);
        }
    }

    pub fn bind_attrib_location(&mut self, prog_id: ProgramId, index: GLuint, name: &str) {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        if let Some(p) = self.programs.get_mut(&prog_id) {
            p.attrib_locs.insert(name.to_string(), index);
        }
    }

    pub fn link_program(&mut self, prog_id: ProgramId) {
        let Some((vs_id, fs_id, prebound)) = self
            .programs
            .get(&prog_id)
            .map(|p| (p.vert_shader, p.frag_shader, p.attrib_locs.clone()))
        else {
            self.record_error(gl::INVALID_VALUE);
            return;
        };
        let (Some(vs_id), Some(fs_id)) = (vs_id, fs_id) else {
            if let Some(p) = self.programs.get_mut(&prog_id) {
                p.linked = false;
                p.info_log = "program requires both vertex and fragment shaders".into();
            }
            return;
        };
        let (Some(vs), Some(fs)) = (self.shaders.get(&vs_id), self.shaders.get(&fs_id)) else {
            return;
        };
        if !vs.compiled || !fs.compiled {
            if let Some(p) = self.programs.get_mut(&prog_id) {
                p.linked = false;
                p.info_log = "attached shader failed to compile".into();
            }
            return;
        }

        let vtrans = vs.translated.clone().unwrap();
        let vary_map: HashMap<String, u32> =
            vtrans.varyings.iter().map(|v| (v.name.clone(), v.location)).collect();
        // Re-translate fragment shader with matching varying locations for Vulkan SPIR-V!
        let ftrans = translate_glsl_es(&fs.source, nirvana_shader::Stage::Fragment, Some(&vary_map))
            .unwrap_or_else(|_| fs.translated.clone().unwrap());

        let mut attrib_locs = prebound;
        let mut next_a = 0u32;
        for a in &vtrans.attributes {
            if !attrib_locs.contains_key(&a.name) {
                while attrib_locs.values().any(|&v| v == next_a) {
                    next_a += 1;
                }
                attrib_locs.insert(a.name.clone(), next_a);
                next_a += 1;
            }
        }

        let mut uniforms = vtrans.uniforms.clone();
        for u in &ftrans.uniforms {
            if !uniforms.iter().any(|e| e.name == u.name) {
                uniforms.push(u.clone());
            }
        }
        let mut uniform_locs = HashMap::new();
        let mut uniform_values = HashMap::new();
        for (i, u) in uniforms.iter().enumerate() {
            uniform_locs.insert(u.name.clone(), i as i32);
            uniform_values.insert(u.name.clone(), GlslVal::default_for(u.ty));
        }

        let prog = self.programs.get_mut(&prog_id).unwrap();
        prog.linked = true;
        prog.info_log.clear();
        prog.vert_ast = vs.ast.clone();
        prog.frag_ast = fs.ast.clone();
        prog.vert_spirv = vtrans.spirv;
        prog.frag_spirv = ftrans.spirv;
        prog.attributes = vtrans.attributes;
        prog.uniforms = uniforms;
        prog.varyings = vtrans.varyings;
        prog.attrib_locs = attrib_locs;
        prog.uniform_locs = uniform_locs;
        prog.uniform_values = uniform_values;
    }

    pub fn get_program_link_status(&self, prog_id: ProgramId) -> bool {
        self.programs.get(&prog_id).is_some_and(|p| p.linked)
    }

    pub fn get_program_info_log(&self, prog_id: ProgramId) -> String {
        self.programs.get(&prog_id).map(|p| p.info_log.clone()).unwrap_or_default()
    }

    pub fn use_program(&mut self, prog_id: Option<ProgramId>) {
        if let Some(id) = prog_id
            && !self.programs.get(&id).is_some_and(|p| p.linked)
        {
            self.record_error(gl::INVALID_OPERATION);
            return;
        }
        self.current_program = prog_id;
    }

    pub fn delete_program(&mut self, prog_id: ProgramId) {
        self.programs.remove(&prog_id);
        if self.current_program == Some(prog_id) {
            self.current_program = None;
        }
    }

    pub fn get_attrib_location(&self, prog_id: ProgramId, name: &str) -> GLint {
        self.programs
            .get(&prog_id)
            .and_then(|p| p.attrib_locs.get(name))
            .map(|&l| l as GLint)
            .unwrap_or(-1)
    }

    pub fn get_uniform_location(&self, prog_id: ProgramId, name: &str) -> Option<GLint> {
        self.programs.get(&prog_id)?.uniform_locs.get(name).copied()
    }

    pub fn get_active_attrib(&self, prog_id: ProgramId, index: usize) -> Option<ActiveInfo> {
        let a = self.programs.get(&prog_id)?.attributes.get(index)?;
        Some(ActiveInfo {
            name: a.name.clone(),
            size: a.array_len.unwrap_or(1) as GLint,
            gl_type: a.ty.gl_enum(),
        })
    }

    pub fn get_active_uniform(&self, prog_id: ProgramId, index: usize) -> Option<ActiveInfo> {
        let u = self.programs.get(&prog_id)?.uniforms.get(index)?;
        Some(ActiveInfo {
            name: u.name.clone(),
            size: u.array_len.unwrap_or(1) as GLint,
            gl_type: u.ty.gl_enum(),
        })
    }

    pub fn active_attrib_count(&self, prog_id: ProgramId) -> usize {
        self.programs.get(&prog_id).map(|p| p.attributes.len()).unwrap_or(0)
    }

    pub fn active_uniform_count(&self, prog_id: ProgramId) -> usize {
        self.programs.get(&prog_id).map(|p| p.uniforms.len()).unwrap_or(0)
    }

    // ---- Uniform Setters ----

    fn set_uniform(&mut self, loc: GLint, val: GlslVal) {
        let Some(pid) = self.current_program else {
            self.record_error(gl::INVALID_OPERATION);
            return;
        };
        let Some(prog) = self.programs.get_mut(&pid) else {
            return;
        };
        let Some(u) = prog.uniforms.get(loc as usize) else {
            return;
        };
        let name = u.name.clone();
        let ty = u.ty;
        prog.uniform_values.insert(name, val.cast_to(ty));
    }

    pub fn uniform1f(&mut self, loc: GLint, x: f32) { self.set_uniform(loc, GlslVal::Float(x)); }
    pub fn uniform2f(&mut self, loc: GLint, x: f32, y: f32) { self.set_uniform(loc, GlslVal::Vec2([x, y])); }
    pub fn uniform3f(&mut self, loc: GLint, x: f32, y: f32, z: f32) { self.set_uniform(loc, GlslVal::Vec3([x, y, z])); }
    pub fn uniform4f(&mut self, loc: GLint, x: f32, y: f32, z: f32, w: f32) { self.set_uniform(loc, GlslVal::Vec4([x, y, z, w])); }
    pub fn uniform1i(&mut self, loc: GLint, x: i32) { self.set_uniform(loc, GlslVal::Int(x)); }
    pub fn uniform2i(&mut self, loc: GLint, x: i32, y: i32) { self.set_uniform(loc, GlslVal::Vec2([x as f32, y as f32])); }
    pub fn uniform3i(&mut self, loc: GLint, x: i32, y: i32, z: i32) { self.set_uniform(loc, GlslVal::Vec3([x as f32, y as f32, z as f32])); }
    pub fn uniform4i(&mut self, loc: GLint, x: i32, y: i32, z: i32, w: i32) { self.set_uniform(loc, GlslVal::Vec4([x as f32, y as f32, z as f32, w as f32])); }

    pub fn uniform_matrix2fv(&mut self, loc: GLint, transpose: bool, v: &[f32]) {
        if v.len() < 4 { self.record_error(gl::INVALID_VALUE); return; }
        let mut m = [v[0], v[1], v[2], v[3]];
        if transpose { m.swap(1, 2); }
        self.set_uniform(loc, GlslVal::Mat2(m));
    }

    pub fn uniform_matrix3fv(&mut self, loc: GLint, transpose: bool, v: &[f32]) {
        if v.len() < 9 { self.record_error(gl::INVALID_VALUE); return; }
        let mut m = [0.0f32; 9];
        if transpose {
            for r in 0..3 { for c in 0..3 { m[c * 3 + r] = v[r * 3 + c]; } }
        } else {
            m.copy_from_slice(&v[..9]);
        }
        self.set_uniform(loc, GlslVal::Mat3(m));
    }

    pub fn uniform_matrix4fv(&mut self, loc: GLint, transpose: bool, v: &[f32]) {
        if v.len() < 16 { self.record_error(gl::INVALID_VALUE); return; }
        let mut m = [0.0f32; 16];
        if transpose {
            for r in 0..4 { for c in 0..4 { m[c * 4 + r] = v[r * 4 + c]; } }
        } else {
            m.copy_from_slice(&v[..16]);
        }
        self.set_uniform(loc, GlslVal::Mat4(m));
    }

    // ---- Vertex Attributes ----

    pub fn enable_vertex_attrib_array(&mut self, index: GLuint) {
        if let Some(a) = self.attribs.get_mut(index as usize) {
            a.enabled = true;
        } else {
            self.record_error(gl::INVALID_VALUE);
        }
    }

    pub fn disable_vertex_attrib_array(&mut self, index: GLuint) {
        if let Some(a) = self.attribs.get_mut(index as usize) {
            a.enabled = false;
        }
    }

    pub fn vertex_attrib_pointer(
        &mut self,
        index: GLuint,
        size: GLint,
        data_type: GLenum,
        normalized: bool,
        stride: GLsizei,
        offset: usize,
    ) {
        if index as usize >= MAX_VERTEX_ATTRIBS || !(1..=4).contains(&size) || stride < 0 {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        let a = &mut self.attribs[index as usize];
        a.buffer = self.bound_array_buffer;
        a.size = size;
        a.data_type = data_type;
        a.normalized = normalized;
        a.stride = stride;
        a.offset = offset;
    }

    pub fn vertex_attrib4f(&mut self, index: GLuint, x: f32, y: f32, z: f32, w: f32) {
        if let Some(a) = self.attribs.get_mut(index as usize) {
            a.generic_val = [x, y, z, w];
        }
    }

    // ---- Textures ----

    pub fn create_texture(&mut self) -> TextureId {
        let id = self.alloc_id();
        self.textures.insert(id, Texture2D::default());
        id
    }

    pub fn delete_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
        for slot in &mut self.bound_textures_2d {
            if *slot == Some(id) {
                *slot = None;
            }
        }
    }

    pub fn active_texture(&mut self, texture_unit: GLenum) {
        let idx = texture_unit.wrapping_sub(gl::TEXTURE0) as usize;
        if idx >= MAX_TEXTURE_UNITS {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        self.active_texture_unit = idx;
    }

    pub fn bind_texture(&mut self, target: GLenum, texture: Option<TextureId>) {
        if target != gl::TEXTURE_2D && target != gl::TEXTURE_CUBE_MAP {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        self.bound_textures_2d[self.active_texture_unit] = texture;
    }

    pub fn tex_image_2d(
        &mut self,
        target: GLenum,
        width: u32,
        height: u32,
        format: GLenum,
        pixels: Option<&[u8]>,
    ) {
        if target != gl::TEXTURE_2D {
            return;
        }
        if width > MAX_SIZE || height > MAX_SIZE {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        let Some(tid) = self.bound_textures_2d[self.active_texture_unit] else {
            self.record_error(gl::INVALID_OPERATION);
            return;
        };
        if let Some(tex) = self.textures.get_mut(&tid) {
            tex.upload_rgba8(
                width,
                height,
                format,
                pixels,
                self.unpack_flip_y,
                self.unpack_premultiply_alpha,
            );
        }
    }

    pub fn tex_parameteri(&mut self, target: GLenum, pname: GLenum, param: GLint) {
        if target != gl::TEXTURE_2D {
            return;
        }
        let Some(tid) = self.bound_textures_2d[self.active_texture_unit] else {
            return;
        };
        if let Some(tex) = self.textures.get_mut(&tid) {
            match pname {
                gl::TEXTURE_MIN_FILTER => tex.min_filter = param as GLenum,
                gl::TEXTURE_MAG_FILTER => tex.mag_filter = param as GLenum,
                gl::TEXTURE_WRAP_S => tex.wrap_s = param as GLenum,
                gl::TEXTURE_WRAP_T => tex.wrap_t = param as GLenum,
                _ => self.record_error(gl::INVALID_ENUM),
            }
        }
    }

    pub fn generate_mipmap(&mut self, target: GLenum) {
        if target != gl::TEXTURE_2D {
            return;
        }
        if let Some(tid) = self.bound_textures_2d[self.active_texture_unit]
            && let Some(tex) = self.textures.get_mut(&tid)
        {
            tex.generate_mipmap();
        }
    }

    // ---- Framebuffers & Renderbuffers ----

    pub fn create_framebuffer(&mut self) -> FramebufferId {
        let id = self.alloc_id();
        self.framebuffers.insert(id, FramebufferObj::default());
        id
    }

    pub fn bind_framebuffer(&mut self, target: GLenum, fb: Option<FramebufferId>) {
        if target != gl::FRAMEBUFFER {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        self.bound_framebuffer = fb;
    }

    pub fn framebuffer_texture_2d(
        &mut self,
        target: GLenum,
        attachment: GLenum,
        _textarget: GLenum,
        texture: Option<TextureId>,
    ) {
        if target != gl::FRAMEBUFFER {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        if let Some(fbid) = self.bound_framebuffer
            && let Some(fb) = self.framebuffers.get_mut(&fbid)
            && attachment == gl::COLOR_ATTACHMENT0
        {
            fb.color_tex = texture;
        }
    }

    pub fn create_renderbuffer(&mut self) -> RenderbufferId {
        let id = self.alloc_id();
        self.renderbuffers.insert(id, RenderbufferObj::default());
        id
    }

    pub fn bind_renderbuffer(&mut self, target: GLenum, rb: Option<RenderbufferId>) {
        if target != gl::RENDERBUFFER {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        self.bound_renderbuffer = rb;
    }

    pub fn renderbuffer_storage(&mut self, target: GLenum, internal_format: GLenum, width: u32, height: u32) {
        if target != gl::RENDERBUFFER {
            self.record_error(gl::INVALID_ENUM);
            return;
        }
        if width > MAX_SIZE || height > MAX_SIZE {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        if let Some(rbid) = self.bound_renderbuffer
            && let Some(rb) = self.renderbuffers.get_mut(&rbid)
        {
            rb.internal_format = internal_format;
            rb.width = width;
            rb.height = height;
            rb.depth_buf = vec![1.0f32; (width as usize) * (height as usize)];
        }
    }

    pub fn framebuffer_renderbuffer(
        &mut self,
        target: GLenum,
        attachment: GLenum,
        _rb_target: GLenum,
        rb: Option<RenderbufferId>,
    ) {
        if target != gl::FRAMEBUFFER {
            return;
        }
        if let Some(fbid) = self.bound_framebuffer
            && let Some(fb) = self.framebuffers.get_mut(&fbid)
            && attachment == gl::DEPTH_ATTACHMENT
        {
            fb.depth_rb = rb;
        }
    }

    pub fn check_framebuffer_status(&self, target: GLenum) -> GLenum {
        if target != gl::FRAMEBUFFER {
            return 0;
        }
        let Some(fbid) = self.bound_framebuffer else {
            return gl::FRAMEBUFFER_COMPLETE;
        };
        let Some(fb) = self.framebuffers.get(&fbid) else {
            return gl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT;
        };
        if let Some(tid) = fb.color_tex
            && let Some(tex) = self.textures.get(&tid)
            && tex.width > 0
            && tex.height > 0
        {
            return gl::FRAMEBUFFER_COMPLETE;
        }
        gl::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
    }

    // ---- Drawing ----

    pub fn draw_arrays(&mut self, mode: GLenum, first: GLint, count: GLsizei) {
        if first < 0 || count < 0 {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        // WebGL 1.0 §6.6: a draw that reads past the end of a vertex buffer is an
        // INVALID_OPERATION (and must never read or allocate past it).
        let end = first as u64 + count as u64;
        if count > 0 && self.vertex_limit().is_some_and(|limit| end > limit) {
            self.record_error(gl::INVALID_OPERATION);
            return;
        }
        let indices: Vec<u32> = (first as u32..end as u32).collect();
        self.draw_indexed(mode, &indices);
    }

    pub fn draw_elements(&mut self, mode: GLenum, count: GLsizei, index_type: GLenum, offset: usize) {
        if count < 0 {
            self.record_error(gl::INVALID_VALUE);
            return;
        }
        let Some(eb_id) = self.bound_element_buffer else {
            self.record_error(gl::INVALID_OPERATION);
            return;
        };
        let Some(bytes) = self.buffers.get(&eb_id) else {
            return;
        };
        // WebGL 1.0 §6.6: the indices must lie inside the index buffer, at an offset that
        // is a multiple of the index size, and every index inside the vertex buffers.
        let index_size = match index_type {
            gl::UNSIGNED_BYTE => 1usize,
            gl::UNSIGNED_SHORT => 2,
            gl::UNSIGNED_INT => 4,
            _ => {
                self.record_error(gl::INVALID_ENUM);
                return;
            }
        };
        let in_range = (count as usize)
            .checked_mul(index_size)
            .and_then(|n| n.checked_add(offset))
            .is_some_and(|end| end <= bytes.len());
        if !offset.is_multiple_of(index_size) || !in_range {
            self.record_error(gl::INVALID_OPERATION);
            return;
        }
        let mut indices = Vec::with_capacity(count as usize);
        for i in 0..count as usize {
            match index_type {
                gl::UNSIGNED_BYTE => {
                    if let Some(&b) = bytes.get(offset + i) {
                        indices.push(b as u32);
                    }
                }
                gl::UNSIGNED_SHORT => {
                    let p = offset + i * 2;
                    if p + 1 < bytes.len() {
                        indices.push(u16::from_le_bytes([bytes[p], bytes[p + 1]]) as u32);
                    }
                }
                gl::UNSIGNED_INT => {
                    let p = offset + i * 4;
                    if p + 3 < bytes.len() {
                        indices.push(u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]));
                    }
                }
                _ => {
                    self.record_error(gl::INVALID_ENUM);
                    return;
                }
            }
        }
        if let Some(limit) = self.vertex_limit()
            && indices.iter().any(|&i| u64::from(i) >= limit)
        {
            self.record_error(gl::INVALID_OPERATION);
            return;
        }
        self.draw_indexed(mode, &indices);
    }

    /// How many vertices the enabled arrays the current program reads can supply (the
    /// smallest of them), or `None` when it reads no array.
    fn vertex_limit(&self) -> Option<u64> {
        let prog = self.current_program.and_then(|p| self.programs.get(&p))?;
        let mut limit: Option<u64> = None;
        for &loc in prog.attrib_locs.values() {
            let Some(a) = self.attribs.get(loc as usize).filter(|a| a.enabled) else { continue };
            let len = a.buffer.and_then(|b| self.buffers.get(&b)).map_or(0, |b| b.len()) as u64;
            let comp = match a.data_type {
                gl::BYTE | gl::UNSIGNED_BYTE => 1u64,
                gl::SHORT | gl::UNSIGNED_SHORT => 2,
                _ => 4,
            };
            let elem = comp * a.size.max(1) as u64;
            let stride = if a.stride == 0 { elem } else { a.stride as u64 };
            let offset = a.offset as u64;
            let n = if len < offset.saturating_add(elem) { 0 } else { (len - offset - elem) / stride + 1 };
            limit = Some(limit.map_or(n, |l| l.min(n)));
        }
        limit
    }

    fn draw_indexed(&mut self, mode: GLenum, indices: &[u32]) {
        let Some(pid) = self.current_program else {
            return;
        };
        let Some(prog) = self.programs.get(&pid).cloned() else {
            return;
        };
        if !prog.linked {
            return;
        }
        let (Some(vert_ast), Some(frag_ast)) = (prog.vert_ast.as_ref(), prog.frag_ast.as_ref()) else {
            return;
        };

        // Snapshot bound textures for sampling (safe immutable borrow even when rendering to an FBO!).
        let tex_snapshots: Vec<Option<Texture2D>> = self
            .bound_textures_2d
            .iter()
            .map(|opt| opt.and_then(|tid| self.textures.get(&tid).cloned()))
            .collect();
        let tex_refs: Vec<Option<&Texture2D>> = tex_snapshots.iter().map(|t| t.as_ref()).collect();

        // Shade every vertex in the draw call.
        let mut shaded = Vec::with_capacity(indices.len());
        for &vi in indices {
            let mut vars = prog.uniform_values.clone();
            vars.insert("gl_Position".into(), GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]));
            vars.insert("gl_PointSize".into(), GlslVal::Float(1.0));

            for attr in &prog.attributes {
                let loc = prog.attrib_locs.get(&attr.name).copied().unwrap_or(0) as usize;
                let v4 = self.fetch_vertex_attrib(loc, vi as usize);
                vars.insert(attr.name.clone(), GlslVal::Vec4(v4).cast_to(attr.ty));
            }
            for vary in &prog.varyings {
                vars.insert(vary.name.clone(), GlslVal::default_for(vary.ty));
            }

            let mut env = ShaderExecEnv::new(vert_ast, vars, &tex_refs);
            env.run_main();
            let pos = env
                .vars
                .get("gl_Position")
                .map(GlslVal::as_vec4)
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let point_size = env.vars.get("gl_PointSize").map(GlslVal::as_f32).unwrap_or(1.0);
            let varyings = prog
                .varyings
                .iter()
                .map(|v| {
                    let val = env
                        .vars
                        .get(&v.name)
                        .cloned()
                        .unwrap_or_else(|| GlslVal::default_for(v.ty));
                    (v.name.clone(), val)
                })
                .collect();
            shaded.push(ShadedVertex { pos, point_size, varyings });
        }

        // Dispatch primitives onto either the bound Framebuffer or the default canvas buffer.
        let raster = self.raster.clone();
        let uniforms = &prog.uniform_values;

        if let Some(fbid) = self.bound_framebuffer {
            let Some(fb) = self.framebuffers.get(&fbid).cloned() else {
                return;
            };
            let Some(tid) = fb.color_tex else {
                return;
            };
            let mut depth_opt = fb
                .depth_rb
                .and_then(|rbid| self.renderbuffers.get(&rbid).map(|rb| rb.depth_buf.clone()));
            if let Some(tex) = self.textures.get_mut(&tid)
                && let Some((w, h, color)) = tex.base_pixels_mut()
            {
                let mut rt = RenderTarget {
                    width: w,
                    height: h,
                    color,
                    depth: depth_opt.as_deref_mut(),
                };
                emit_primitives(mode, &shaded, frag_ast, uniforms, &tex_refs, &raster, &mut rt);
            }
            if let (Some(rbid), Some(dbuf)) = (fb.depth_rb, depth_opt)
                && let Some(rb) = self.renderbuffers.get_mut(&rbid)
            {
                rb.depth_buf = dbuf;
            }
        } else {
            let mut rt = RenderTarget {
                width: self.width,
                height: self.height,
                color: &mut self.color_buf,
                depth: Some(&mut self.depth_buf),
            };
            emit_primitives(mode, &shaded, frag_ast, uniforms, &tex_refs, &raster, &mut rt);
        }
    }

    fn fetch_vertex_attrib(&self, loc: usize, vertex_idx: usize) -> [f32; 4] {
        let Some(binding) = self.attribs.get(loc) else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        if !binding.enabled {
            return binding.generic_val;
        }
        let Some(buf_id) = binding.buffer else {
            return binding.generic_val;
        };
        let Some(buf) = self.buffers.get(&buf_id) else {
            return binding.generic_val;
        };
        let comp_bytes = match binding.data_type {
            gl::BYTE | gl::UNSIGNED_BYTE => 1usize,
            gl::SHORT | gl::UNSIGNED_SHORT => 2usize,
            _ => 4usize,
        };
        let stride = if binding.stride == 0 {
            binding.size as usize * comp_bytes
        } else {
            binding.stride as usize
        };
        let Some(base) = vertex_idx.checked_mul(stride).and_then(|o| o.checked_add(binding.offset)) else {
            return binding.generic_val;
        };
        let mut out = [0.0, 0.0, 0.0, 1.0];
        for (c, slot) in out.iter_mut().enumerate().take((binding.size as usize).min(4)) {
            let p = base + c * comp_bytes;
            *slot = match binding.data_type {
                gl::FLOAT if p + 3 < buf.len() => {
                    f32::from_le_bytes([buf[p], buf[p + 1], buf[p + 2], buf[p + 3]])
                }
                gl::UNSIGNED_BYTE if p < buf.len() => {
                    let v = buf[p] as f32;
                    if binding.normalized { v / 255.0 } else { v }
                }
                gl::BYTE if p < buf.len() => {
                    let v = (buf[p] as i8) as f32;
                    if binding.normalized { (v / 127.0).max(-1.0) } else { v }
                }
                gl::UNSIGNED_SHORT if p + 1 < buf.len() => {
                    let v = u16::from_le_bytes([buf[p], buf[p + 1]]) as f32;
                    if binding.normalized { v / 65535.0 } else { v }
                }
                gl::SHORT if p + 1 < buf.len() => {
                    let v = i16::from_le_bytes([buf[p], buf[p + 1]]) as f32;
                    if binding.normalized { (v / 32767.0).max(-1.0) } else { v }
                }
                _ => *slot,
            };
        }
        out
    }

    /// Reads an RGBA8 rectangle from the currently bound framebuffer (bottom-up per OpenGL/WebGL spec).
    pub fn read_pixels(&self, x: GLint, y: GLint, width: GLsizei, height: GLsizei) -> Vec<u8> {
        // A rectangle past the size limit cannot be backed by any page's buffer; refuse it
        // instead of allocating width * height * 4 bytes.
        if width <= 0 || height <= 0 || width as u32 > MAX_SIZE || height as u32 > MAX_SIZE {
            return Vec::new();
        }
        let (src_w, src_h, src_buf): (u32, u32, &[u8]) = if let Some(fbid) = self.bound_framebuffer
            && let Some(fb) = self.framebuffers.get(&fbid)
            && let Some(tid) = fb.color_tex
            && let Some(tex) = self.textures.get(&tid)
            && let Some((w, h, b)) = tex.mips.first()
        {
            (*w, *h, b.as_slice())
        } else {
            (self.width, self.height, self.color_buf.as_slice())
        };

        let mut out = vec![0u8; (width as usize) * (height as usize) * 4];
        for row in 0..height {
            let sy = i64::from(y) + i64::from(row);
            if sy < 0 || sy >= i64::from(src_h) {
                continue;
            }
            for col in 0..width {
                let sx = i64::from(x) + i64::from(col);
                if sx < 0 || sx >= i64::from(src_w) {
                    continue;
                }
                let si = (sy as usize * src_w as usize + sx as usize) * 4;
                let di = (row as usize * width as usize + col as usize) * 4;
                out[di..di + 4].copy_from_slice(&src_buf[si..si + 4]);
            }
        }
        out
    }

    /// Returns static WebGL string parameters (`VENDOR`, `RENDERER`, `VERSION`, `SHADING_LANGUAGE_VERSION`).
    pub fn get_parameter_string(&self, pname: GLenum) -> Option<&'static str> {
        match pname {
            gl::VENDOR => Some("Nirvana Sovereign Engine"),
            gl::RENDERER => Some("Nirvana WebGL 1.0 (Vulkan SPIR-V + Sovereign Rasterizer)"),
            gl::VERSION => Some("WebGL 1.0 (OpenGL ES 2.0 Nirvana)"),
            gl::SHADING_LANGUAGE_VERSION => Some("WebGL GLSL ES 1.00 (Nirvana)"),
            _ => None,
        }
    }

    /// Returns numeric WebGL capability parameters.
    pub fn get_parameter_int(&self, pname: GLenum) -> Option<i32> {
        match pname {
            gl::MAX_TEXTURE_SIZE => Some(MAX_SIZE as i32),
            gl::MAX_RENDERBUFFER_SIZE => Some(MAX_SIZE as i32),
            gl::MAX_VERTEX_ATTRIBS => Some(MAX_VERTEX_ATTRIBS as i32),
            gl::MAX_TEXTURE_IMAGE_UNITS => Some(MAX_TEXTURE_UNITS as i32),
            gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS => Some(MAX_TEXTURE_UNITS as i32),
            gl::MAX_VERTEX_UNIFORM_VECTORS => Some(256),
            gl::MAX_FRAGMENT_UNIFORM_VECTORS => Some(256),
            gl::MAX_VARYING_VECTORS => Some(16),
            _ => None,
        }
    }

    pub fn viewport_rect(&self) -> [i32; 4] {
        self.raster.viewport
    }

    pub fn supported_extensions(&self) -> &'static [&'static str] {
        &[
            "OES_element_index_uint",
            "OES_standard_derivatives",
            "EXT_blend_minmax",
            "WEBGL_depth_texture",
        ]
    }
}

fn emit_primitives(
    mode: GLenum,
    verts: &[ShadedVertex],
    frag_ast: &CompiledGlsl,
    uniforms: &HashMap<String, GlslVal>,
    textures: &[Option<&Texture2D>],
    raster: &RasterState,
    rt: &mut RenderTarget<'_>,
) {
    match mode {
        gl::TRIANGLES => {
            for chunk in verts.as_chunks::<3>().0 {
                rasterize_triangle(
                    [chunk[0].clone(), chunk[1].clone(), chunk[2].clone()],
                    frag_ast,
                    uniforms,
                    textures,
                    raster,
                    rt,
                );
            }
        }
        gl::TRIANGLE_STRIP => {
            for i in 0..verts.len().saturating_sub(2) {
                let tri = if i % 2 == 0 {
                    [verts[i].clone(), verts[i + 1].clone(), verts[i + 2].clone()]
                } else {
                    [verts[i + 1].clone(), verts[i].clone(), verts[i + 2].clone()]
                };
                rasterize_triangle(tri, frag_ast, uniforms, textures, raster, rt);
            }
        }
        gl::TRIANGLE_FAN => {
            for i in 1..verts.len().saturating_sub(1) {
                rasterize_triangle(
                    [verts[0].clone(), verts[i].clone(), verts[i + 1].clone()],
                    frag_ast,
                    uniforms,
                    textures,
                    raster,
                    rt,
                );
            }
        }
        gl::LINES => {
            for chunk in verts.as_chunks::<2>().0 {
                rasterize_line(&chunk[0], &chunk[1], frag_ast, uniforms, textures, raster, rt);
            }
        }
        gl::LINE_STRIP => {
            for w in verts.windows(2) {
                rasterize_line(&w[0], &w[1], frag_ast, uniforms, textures, raster, rt);
            }
        }
        gl::LINE_LOOP => {
            for w in verts.windows(2) {
                rasterize_line(&w[0], &w[1], frag_ast, uniforms, textures, raster, rt);
            }
            if verts.len() >= 2 {
                rasterize_line(verts.last().unwrap(), &verts[0], frag_ast, uniforms, textures, raster, rt);
            }
        }
        gl::POINTS => {
            for v in verts {
                rasterize_point(v, frag_ast, uniforms, textures, raster, rt);
            }
        }
        _ => {}
    }
}

fn clear_rgba_region(
    buf: &mut [u8],
    w: u32,
    h: u32,
    rgba: [u8; 4],
    mask: [bool; 4],
    scissor: Option<[i32; 4]>,
) {
    let (x0, y0, x1, y1) = match scissor {
        Some(sc) => (
            sc[0].max(0),
            sc[1].max(0),
            (sc[0] + sc[2]).min(w as i32),
            (sc[1] + sc[3]).min(h as i32),
        ),
        None => (0, 0, w as i32, h as i32),
    };
    for y in y0..y1 {
        for x in x0..x1 {
            let p = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 {
                if mask[c] {
                    buf[p + c] = rgba[c];
                }
            }
        }
    }
}

fn clear_depth_region(buf: &mut [f32], w: u32, h: u32, depth: f32, scissor: Option<[i32; 4]>) {
    let (x0, y0, x1, y1) = match scissor {
        Some(sc) => (
            sc[0].max(0),
            sc[1].max(0),
            (sc[0] + sc[2]).min(w as i32),
            (sc[1] + sc[3]).min(h as i32),
        ),
        None => (0, 0, w as i32, h as i32),
    };
    for y in y0..y1 {
        for x in x0..x1 {
            buf[y as usize * w as usize + x as usize] = depth;
        }
    }
}
