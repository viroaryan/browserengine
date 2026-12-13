//! OpenGL ES 2.0 / WebGL 1.0 Stencil Buffer, Per-Fragment Operations, `POLYGON_OFFSET_FILL`
//! depth slope/units bias calculator, and `OES_standard_derivatives` 2x2 quad screen-space
//! derivatives (`dFdx`, `dFdy`, `fwidth`).
#![forbid(unsafe_code)]

use crate::gl::{self, GLenum, GLint, GLuint};

/// Polygon facing orientation of a rasterized fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentFacing {
    Front,
    Back,
}

/// Errors produced by stencil, depth, polygon-offset, or derivative state calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StencilError {
    InvalidEnum(String),
    InvalidValue(String),
}

impl StencilError {
    pub const fn gl_error(&self) -> GLenum {
        match self {
            Self::InvalidEnum(_) => gl::INVALID_ENUM,
            Self::InvalidValue(_) => gl::INVALID_VALUE,
        }
    }
}

impl std::fmt::Display for StencilError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEnum(m) => write!(f, "GL_INVALID_ENUM: {m}"),
            Self::InvalidValue(m) => write!(f, "GL_INVALID_VALUE: {m}"),
        }
    }
}

impl std::error::Error for StencilError {}

/// Comparison function used by stencil and depth tests (OpenGL ES 2.0 §4.1.4 & §4.1.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompareFunc {
    Never,
    Less,
    Equal,
    Lequal,
    Greater,
    Notequal,
    Gequal,
    #[default]
    Always,
}

impl CompareFunc {
    /// Parses a GLES 2.0 comparison `GLenum` (`NEVER`..`ALWAYS`).
    pub const fn from_gl(func: GLenum) -> Option<Self> {
        match func {
            gl::NEVER => Some(Self::Never),
            gl::LESS => Some(Self::Less),
            gl::EQUAL => Some(Self::Equal),
            gl::LEQUAL => Some(Self::Lequal),
            gl::GREATER => Some(Self::Greater),
            gl::NOTEQUAL => Some(Self::Notequal),
            gl::GEQUAL => Some(Self::Gequal),
            gl::ALWAYS => Some(Self::Always),
            _ => None,
        }
    }

    /// Converts back to its GLES 2.0 `GLenum`.
    pub const fn to_gl(self) -> GLenum {
        match self {
            Self::Never => gl::NEVER,
            Self::Less => gl::LESS,
            Self::Equal => gl::EQUAL,
            Self::Lequal => gl::LEQUAL,
            Self::Greater => gl::GREATER,
            Self::Notequal => gl::NOTEQUAL,
            Self::Gequal => gl::GEQUAL,
            Self::Always => gl::ALWAYS,
        }
    }

    /// Evaluates the stencil comparison: `(ref_val & mask) <op> (buffer_val & mask)`.
    #[inline]
    pub const fn eval_stencil(self, ref_val: u8, buffer_val: u8, mask: u8) -> bool {
        let lhs = ref_val & mask;
        let rhs = buffer_val & mask;
        match self {
            Self::Never => false,
            Self::Less => lhs < rhs,
            Self::Equal => lhs == rhs,
            Self::Lequal => lhs <= rhs,
            Self::Greater => lhs > rhs,
            Self::Notequal => lhs != rhs,
            Self::Gequal => lhs >= rhs,
            Self::Always => true,
        }
    }

    /// Evaluates the depth comparison: `incoming_z <op> buffer_z`.
    #[inline]
    pub fn eval_depth(self, incoming_z: f32, buffer_z: f32) -> bool {
        match self {
            Self::Never => false,
            Self::Less => incoming_z < buffer_z,
            Self::Equal => (incoming_z - buffer_z).abs() <= f32::EPSILON,
            Self::Lequal => incoming_z <= buffer_z,
            Self::Greater => incoming_z > buffer_z,
            Self::Notequal => (incoming_z - buffer_z).abs() > f32::EPSILON,
            Self::Gequal => incoming_z >= buffer_z,
            Self::Always => true,
        }
    }
}

/// Stencil buffer update action (OpenGL ES 2.0 §4.1.4 Table 4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StencilOp {
    #[default]
    Keep,
    Zero,
    Replace,
    Incr,
    Decr,
    Invert,
    IncrWrap,
    DecrWrap,
}

impl StencilOp {
    /// Parses a GLES 2.0 stencil operation `GLenum`.
    pub const fn from_gl(op: GLenum) -> Option<Self> {
        match op {
            gl::KEEP => Some(Self::Keep),
            gl::ZERO => Some(Self::Zero),
            gl::REPLACE => Some(Self::Replace),
            gl::INCR => Some(Self::Incr),
            gl::DECR => Some(Self::Decr),
            gl::INVERT => Some(Self::Invert),
            gl::INCR_WRAP => Some(Self::IncrWrap),
            gl::DECR_WRAP => Some(Self::DecrWrap),
            _ => None,
        }
    }

    /// Converts back to its GLES 2.0 `GLenum`.
    pub const fn to_gl(self) -> GLenum {
        match self {
            Self::Keep => gl::KEEP,
            Self::Zero => gl::ZERO,
            Self::Replace => gl::REPLACE,
            Self::Incr => gl::INCR,
            Self::Decr => gl::DECR,
            Self::Invert => gl::INVERT,
            Self::IncrWrap => gl::INCR_WRAP,
            Self::DecrWrap => gl::DECR_WRAP,
        }
    }

    /// Applies this stencil operation to `current` with clamped `ref_val` and bitmask `max_val`
    /// (`(1 << s) - 1`, i.e., `0xFF` for an 8-bit stencil buffer).
    #[inline]
    pub const fn apply(self, current: u8, ref_val: u8, max_val: u8) -> u8 {
        match self {
            Self::Keep => current,
            Self::Zero => 0,
            Self::Replace => ref_val & max_val,
            Self::Incr => {
                if current < max_val {
                    current + 1
                } else {
                    max_val
                }
            }
            Self::Decr => {
                if current > 0 {
                    current - 1
                } else {
                    0
                }
            }
            Self::Invert => (!current) & max_val,
            Self::IncrWrap => {
                if current >= max_val {
                    0
                } else {
                    current + 1
                }
            }
            Self::DecrWrap => {
                if current == 0 {
                    max_val
                } else {
                    current - 1
                }
            }
        }
    }
}

/// Per-face (front or back) stencil configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilFaceState {
    pub func: CompareFunc,
    /// Raw reference value set by `stencilFunc[Separate]` (clamped to `[0, 2^s - 1]` on use).
    pub ref_value: GLint,
    /// Comparison value mask applied to both `ref` and stored stencil value.
    pub value_mask: GLuint,
    /// Action taken when the stencil test fails.
    pub fail_op: StencilOp,
    /// Action taken when the stencil test passes, but the depth test fails.
    pub depth_fail_op: StencilOp,
    /// Action taken when both stencil and depth tests pass (or depth test is disabled).
    pub depth_pass_op: StencilOp,
    /// Bitwise write mask applied when writing the updated stencil value back to the buffer.
    pub write_mask: GLuint,
}

impl Default for StencilFaceState {
    fn default() -> Self {
        Self {
            func: CompareFunc::Always,
            ref_value: 0,
            value_mask: 0xFFFF_FFFF,
            fail_op: StencilOp::Keep,
            depth_fail_op: StencilOp::Keep,
            depth_pass_op: StencilOp::Keep,
            write_mask: 0xFFFF_FFFF,
        }
    }
}

impl StencilFaceState {
    /// Clamps `ref_value` to `[0, max_val]` per OpenGL ES 2.0 Section 4.1.4.
    #[inline]
    pub fn clamped_ref(&self, max_val: u8) -> u8 {
        self.ref_value.clamp(0, max_val as GLint) as u8
    }

    /// Effective 8-bit comparison mask intersected with `max_val`.
    #[inline]
    pub const fn effective_value_mask(&self, max_val: u8) -> u8 {
        (self.value_mask as u8) & max_val
    }

    /// Effective 8-bit write mask intersected with `max_val`.
    #[inline]
    pub const fn effective_write_mask(&self, max_val: u8) -> u8 {
        (self.write_mask as u8) & max_val
    }
}

/// Complete OpenGL ES 2.0 / WebGL 1.0 Stencil Test & Clear State Machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilState {
    pub enabled: bool,
    pub front: StencilFaceState,
    pub back: StencilFaceState,
    pub clear_value: GLint,
    /// Stencil buffer bit depth (WebGL 1.0 standard: 8 bits).
    pub stencil_bits: u8,
}

impl Default for StencilState {
    fn default() -> Self {
        Self {
            enabled: false,
            front: StencilFaceState::default(),
            back: StencilFaceState::default(),
            clear_value: 0,
            stencil_bits: 8,
        }
    }
}

/// Result of evaluating and updating a single stencil pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilOutcome {
    /// `true` if the fragment passed the stencil test (or stencil test is disabled).
    pub passed: bool,
    /// Previous value in the stencil buffer.
    pub old_value: u8,
    /// New value written into the stencil buffer after applying the chosen op and write mask.
    pub new_value: u8,
}

impl StencilState {
    /// Creates a new `StencilState` with the given bit depth (clamped to `0..=8`).
    pub fn new(stencil_bits: u8) -> Self {
        Self {
            stencil_bits: stencil_bits.min(8),
            ..Self::default()
        }
    }

    /// Maximum representable stencil value `(1 << stencil_bits) - 1` (`0` if `stencil_bits == 0`).
    #[inline]
    pub const fn max_value(&self) -> u8 {
        if self.stencil_bits == 0 {
            0
        } else if self.stencil_bits >= 8 {
            0xFF
        } else {
            (1u8 << self.stencil_bits) - 1
        }
    }

    /// Enables or disables `STENCIL_TEST`.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// `gl.clearStencil(s)`.
    pub fn clear_stencil(&mut self, s: GLint) {
        self.clear_value = s;
    }

    /// Effective clear value masked to `stencil_bits`.
    #[inline]
    pub const fn effective_clear_value(&self) -> u8 {
        (self.clear_value as u8) & self.max_value()
    }

    /// `gl.stencilFunc(func, ref, mask)` — sets both front and back stencil function state.
    pub fn stencil_func(
        &mut self,
        func: GLenum,
        ref_value: GLint,
        mask: GLuint,
    ) -> Result<(), StencilError> {
        self.stencil_func_separate(gl::FRONT_AND_BACK, func, ref_value, mask)
    }

    /// `gl.stencilFuncSeparate(face, func, ref, mask)`.
    pub fn stencil_func_separate(
        &mut self,
        face: GLenum,
        func: GLenum,
        ref_value: GLint,
        mask: GLuint,
    ) -> Result<(), StencilError> {
        let parsed = CompareFunc::from_gl(func)
            .ok_or_else(|| StencilError::InvalidEnum(format!("invalid stencil func 0x{func:04X}")))?;
        match face {
            gl::FRONT => {
                self.front.func = parsed;
                self.front.ref_value = ref_value;
                self.front.value_mask = mask;
                Ok(())
            }
            gl::BACK => {
                self.back.func = parsed;
                self.back.ref_value = ref_value;
                self.back.value_mask = mask;
                Ok(())
            }
            gl::FRONT_AND_BACK => {
                self.front.func = parsed;
                self.front.ref_value = ref_value;
                self.front.value_mask = mask;
                self.back.func = parsed;
                self.back.ref_value = ref_value;
                self.back.value_mask = mask;
                Ok(())
            }
            _ => Err(StencilError::InvalidEnum(format!(
                "invalid stencil face 0x{face:04X}"
            ))),
        }
    }

    /// `gl.stencilOp(fail, zfail, zpass)` — sets both front and back stencil operations.
    pub fn stencil_op(
        &mut self,
        fail: GLenum,
        zfail: GLenum,
        zpass: GLenum,
    ) -> Result<(), StencilError> {
        self.stencil_op_separate(gl::FRONT_AND_BACK, fail, zfail, zpass)
    }

    /// `gl.stencilOpSeparate(face, fail, zfail, zpass)`.
    pub fn stencil_op_separate(
        &mut self,
        face: GLenum,
        fail: GLenum,
        zfail: GLenum,
        zpass: GLenum,
    ) -> Result<(), StencilError> {
        let sfail = StencilOp::from_gl(fail)
            .ok_or_else(|| StencilError::InvalidEnum(format!("invalid stencil fail op 0x{fail:04X}")))?;
        let dpfail = StencilOp::from_gl(zfail).ok_or_else(|| {
            StencilError::InvalidEnum(format!("invalid stencil depth-fail op 0x{zfail:04X}"))
        })?;
        let dppass = StencilOp::from_gl(zpass).ok_or_else(|| {
            StencilError::InvalidEnum(format!("invalid stencil depth-pass op 0x{zpass:04X}"))
        })?;

        match face {
            gl::FRONT => {
                self.front.fail_op = sfail;
                self.front.depth_fail_op = dpfail;
                self.front.depth_pass_op = dppass;
                Ok(())
            }
            gl::BACK => {
                self.back.fail_op = sfail;
                self.back.depth_fail_op = dpfail;
                self.back.depth_pass_op = dppass;
                Ok(())
            }
            gl::FRONT_AND_BACK => {
                self.front.fail_op = sfail;
                self.front.depth_fail_op = dpfail;
                self.front.depth_pass_op = dppass;
                self.back.fail_op = sfail;
                self.back.depth_fail_op = dpfail;
                self.back.depth_pass_op = dppass;
                Ok(())
            }
            _ => Err(StencilError::InvalidEnum(format!(
                "invalid stencil face 0x{face:04X}"
            ))),
        }
    }

    /// `gl.stencilMask(mask)` — sets both front and back stencil write masks.
    pub fn stencil_mask(&mut self, mask: GLuint) {
        self.front.write_mask = mask;
        self.back.write_mask = mask;
    }

    /// `gl.stencilMaskSeparate(face, mask)`.
    pub fn stencil_mask_separate(&mut self, face: GLenum, mask: GLuint) -> Result<(), StencilError> {
        match face {
            gl::FRONT => {
                self.front.write_mask = mask;
                Ok(())
            }
            gl::BACK => {
                self.back.write_mask = mask;
                Ok(())
            }
            gl::FRONT_AND_BACK => {
                self.front.write_mask = mask;
                self.back.write_mask = mask;
                Ok(())
            }
            _ => Err(StencilError::InvalidEnum(format!(
                "invalid stencil face 0x{face:04X}"
            ))),
        }
    }

    /// WebGL 1.0 Section 6.12 consistency check: in WebGL 1.0, `drawArrays` / `drawElements`
    /// must generate `INVALID_OPERATION` if front and back `ref`, `valueMask`, or `writeMask`
    /// differ when `STENCIL_TEST` is enabled (required for D3D/ANGLE parity).
    pub fn has_webgl_separate_mismatch(&self) -> bool {
        if !self.enabled {
            return false;
        }
        let max_v = self.max_value();
        self.front.clamped_ref(max_v) != self.back.clamped_ref(max_v)
            || self.front.effective_value_mask(max_v) != self.back.effective_value_mask(max_v)
            || self.front.effective_write_mask(max_v) != self.back.effective_write_mask(max_v)
    }

    /// Returns the active face state for a fragment's facing orientation.
    #[inline]
    pub const fn face_state(&self, facing: FragmentFacing) -> &StencilFaceState {
        match facing {
            FragmentFacing::Front => &self.front,
            FragmentFacing::Back => &self.back,
        }
    }

    /// Evaluates the stencil test ONLY (without mutating the buffer) for a fragment.
    #[inline]
    pub fn test(&self, facing: FragmentFacing, buffer_val: u8) -> bool {
        if !self.enabled || self.stencil_bits == 0 {
            return true;
        }
        let max_v = self.max_value();
        let fs = self.face_state(facing);
        let ref_v = fs.clamped_ref(max_v);
        let mask = fs.effective_value_mask(max_v);
        fs.func.eval_stencil(ref_v, buffer_val & max_v, mask)
    }

    /// Computes the updated stencil buffer value given the current value, facing, whether the
    /// stencil test passed, and whether the depth test passed.
    #[inline]
    pub fn compute_updated_value(
        &self,
        facing: FragmentFacing,
        current_val: u8,
        stencil_passed: bool,
        depth_passed: bool,
    ) -> u8 {
        if !self.enabled || self.stencil_bits == 0 {
            return current_val;
        }
        let max_v = self.max_value();
        let fs = self.face_state(facing);
        let op = if !stencil_passed {
            fs.fail_op
        } else if !depth_passed {
            fs.depth_fail_op
        } else {
            fs.depth_pass_op
        };
        let ref_v = fs.clamped_ref(max_v);
        let updated = op.apply(current_val & max_v, ref_v, max_v);
        let wmask = fs.effective_write_mask(max_v);
        ((current_val & !wmask) | (updated & wmask)) & max_v
    }

    /// Queries a GLES 2.0 stencil state parameter (`gl.getParameter`).
    pub fn get_parameter(&self, pname: GLenum) -> Result<GLint, StencilError> {
        match pname {
            gl::STENCIL_CLEAR_VALUE => Ok(self.clear_value),
            gl::STENCIL_FUNC => Ok(self.front.func.to_gl() as GLint),
            gl::STENCIL_BACK_FUNC => Ok(self.back.func.to_gl() as GLint),
            gl::STENCIL_REF => Ok(self.front.ref_value),
            gl::STENCIL_BACK_REF => Ok(self.back.ref_value),
            gl::STENCIL_VALUE_MASK => Ok(self.front.value_mask as GLint),
            gl::STENCIL_BACK_VALUE_MASK => Ok(self.back.value_mask as GLint),
            gl::STENCIL_FAIL => Ok(self.front.fail_op.to_gl() as GLint),
            gl::STENCIL_BACK_FAIL => Ok(self.back.fail_op.to_gl() as GLint),
            gl::STENCIL_PASS_DEPTH_FAIL => Ok(self.front.depth_fail_op.to_gl() as GLint),
            gl::STENCIL_BACK_PASS_DEPTH_FAIL => Ok(self.back.depth_fail_op.to_gl() as GLint),
            gl::STENCIL_PASS_DEPTH_PASS => Ok(self.front.depth_pass_op.to_gl() as GLint),
            gl::STENCIL_BACK_PASS_DEPTH_PASS => Ok(self.back.depth_pass_op.to_gl() as GLint),
            gl::STENCIL_WRITEMASK => Ok(self.front.write_mask as GLint),
            gl::STENCIL_BACK_WRITEMASK => Ok(self.back.write_mask as GLint),
            gl::STENCIL_BITS => Ok(self.stencil_bits as GLint),
            _ => Err(StencilError::InvalidEnum(format!(
                "unsupported stencil parameter 0x{pname:04X}"
            ))),
        }
    }
}

/// Scissor rectangle in window coordinates (origin at bottom-left, matching OpenGL ES 2.0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScissorRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScissorRect {
    /// Returns `true` if window pixel `(px, py)` lies inside this scissor box.
    #[inline]
    pub fn contains(&self, px: u32, py: u32) -> bool {
        let x = px as i64;
        let y = py as i64;
        let x0 = self.x as i64;
        let y0 = self.y as i64;
        x >= x0 && x < x0 + self.width as i64 && y >= y0 && y < y0 + self.height as i64
    }
}

/// 2D 8-bit stencil buffer with scissor-aware masked clear and per-fragment test/update.
#[derive(Debug, Clone)]
pub struct StencilBuffer {
    pub width: u32,
    pub height: u32,
    pub bits: u8,
    pub data: Vec<u8>,
}

impl StencilBuffer {
    /// Allocates a zero-initialized stencil buffer of `width x height`.
    pub fn new(width: u32, height: u32, bits: u8) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            bits: bits.min(8),
            data: vec![0u8; len],
        }
    }

    /// Resizes and clears the stencil buffer to zero.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.data.clear();
        self.data
            .resize((width as usize).saturating_mul(height as usize), 0);
    }

    /// Reads the stencil value at `(x, y)` (returns `0` if out of bounds).
    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// Writes a raw stencil value at `(x, y)` (clamped to `bits`).
    #[inline]
    pub fn set(&mut self, x: u32, y: u32, value: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let max_v = if self.bits >= 8 {
            0xFF
        } else if self.bits == 0 {
            0
        } else {
            (1u8 << self.bits) - 1
        };
        self.data[y as usize * self.width as usize + x as usize] = value & max_v;
    }

    /// Clears the stencil buffer respecting `write_mask` (front stencil write mask per GLES 2.0
    /// §4.2.3) and optional active scissor rectangle.
    pub fn clear(&mut self, clear_value: GLint, write_mask: GLuint, scissor: Option<ScissorRect>) {
        if self.bits == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        let max_v = if self.bits >= 8 {
            0xFF
        } else {
            (1u8 << self.bits) - 1
        };
        let wmask = (write_mask as u8) & max_v;
        if wmask == 0 {
            return;
        }
        let cv = (clear_value as u8) & wmask;
        let keep_mask = !wmask;

        match scissor {
            None => {
                if wmask == max_v {
                    self.data.fill(cv);
                } else {
                    for px in &mut self.data {
                        *px = (*px & keep_mask) | cv;
                    }
                }
            }
            Some(sc) => {
                let x0 = sc.x.max(0).min(self.width as i32) as u32;
                let y0 = sc.y.max(0).min(self.height as i32) as u32;
                let x1 = (sc.x as i64 + sc.width as i64)
                    .clamp(0, self.width as i64) as u32;
                let y1 = (sc.y as i64 + sc.height as i64)
                    .clamp(0, self.height as i64) as u32;
                for y in y0..y1 {
                    let row = y as usize * self.width as usize;
                    for x in x0..x1 {
                        let idx = row + x as usize;
                        self.data[idx] = (self.data[idx] & keep_mask) | cv;
                    }
                }
            }
        }
    }

    /// Evaluates the stencil test at `(x, y)` and updates the stencil buffer according to
    /// `stencil_state` and `depth_passed`.
    pub fn evaluate_and_update(
        &mut self,
        x: u32,
        y: u32,
        facing: FragmentFacing,
        state: &StencilState,
        depth_passed: bool,
    ) -> StencilOutcome {
        if x >= self.width || y >= self.height {
            return StencilOutcome {
                passed: false,
                old_value: 0,
                new_value: 0,
            };
        }
        let idx = y as usize * self.width as usize + x as usize;
        let old = self.data[idx];
        let passed = state.test(facing, old);
        let new = state.compute_updated_value(facing, old, passed, depth_passed);
        self.data[idx] = new;
        StencilOutcome {
            passed,
            old_value: old,
            new_value: new,
        }
    }
}

// ---------------------------------------------------------------------------
// POLYGON_OFFSET_FILL Depth Slope / Units Bias (OpenGL ES 2.0 Section 3.5.2)
// ---------------------------------------------------------------------------

/// Metric used to compute the maximum depth slope `m` of a polygon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthSlopeMetric {
    /// OpenGL ES 2.0 permitted fast approximation: `m = max(|dz/dx|, |dz/dy|)`.
    #[default]
    MaxAbs,
    /// Exact Euclidean gradient magnitude: `m = sqrt((dz/dx)^2 + (dz/dy)^2)`.
    Euclidean,
}

/// OpenGL ES 2.0 `POLYGON_OFFSET_FILL` state (`gl.polygonOffset(factor, units)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolygonOffsetState {
    pub enabled: bool,
    /// Scale factor applied to the maximum depth slope `m`.
    pub factor: f32,
    /// Constant multiplier applied to `r` (minimum resolvable depth buffer difference).
    pub units: f32,
    /// Depth buffer bit precision (16 or 24 bits in WebGL 1.0).
    pub depth_bits: u8,
    pub slope_metric: DepthSlopeMetric,
}

impl Default for PolygonOffsetState {
    fn default() -> Self {
        Self {
            enabled: false,
            factor: 0.0,
            units: 0.0,
            depth_bits: 24,
            slope_metric: DepthSlopeMetric::MaxAbs,
        }
    }
}

impl PolygonOffsetState {
    /// Creates a new `PolygonOffsetState` for a depth buffer with `depth_bits` (clamped to `8..=32`).
    pub fn new(depth_bits: u8) -> Self {
        Self {
            depth_bits: depth_bits.clamp(8, 32),
            ..Self::default()
        }
    }

    /// `gl.polygonOffset(factor, units)`.
    pub fn set_offset(&mut self, factor: f32, units: f32) {
        self.factor = if factor.is_finite() { factor } else { 0.0 };
        self.units = if units.is_finite() { units } else { 0.0 };
    }

    /// Returns `r`, the smallest value guaranteed to produce a resolvable difference in window
    /// depth coordinates (`1.0 / (2^depth_bits - 1)`).
    #[inline]
    pub fn minimum_resolvable_difference(&self) -> f32 {
        let bits = self.depth_bits.clamp(8, 32) as u32;
        let denom = ((1u64 << bits) - 1) as f64;
        (1.0 / denom) as f32
    }

    /// Computes the depth slope `m` from window-space partial derivatives `(dz_dx, dz_dy)`.
    #[inline]
    pub fn compute_slope(&self, dz_dx: f32, dz_dy: f32) -> f32 {
        let ax = if dz_dx.is_finite() { dz_dx.abs() } else { 0.0 };
        let ay = if dz_dy.is_finite() { dz_dy.abs() } else { 0.0 };
        match self.slope_metric {
            DepthSlopeMetric::MaxAbs => ax.max(ay),
            DepthSlopeMetric::Euclidean => (ax * ax + ay * ay).sqrt(),
        }
    }

    /// Computes the raw offset `o = m * factor + r * units` (returns `0.0` if disabled).
    #[inline]
    pub fn compute_offset(&self, dz_dx: f32, dz_dy: f32) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        let m = self.compute_slope(dz_dx, dz_dy);
        let r = self.minimum_resolvable_difference();
        m * self.factor + r * self.units
    }

    /// Applies the polygon offset to a window-space depth `z` and clamps to `[0.0, 1.0]`
    /// per OpenGL ES 2.0 Section 3.5.2.
    #[inline]
    pub fn apply(&self, z: f32, dz_dx: f32, dz_dy: f32) -> f32 {
        if !self.enabled {
            return z.clamp(0.0, 1.0);
        }
        (z + self.compute_offset(dz_dx, dz_dy)).clamp(0.0, 1.0)
    }
}

/// Analytical window-space depth plane `z(x, y) = z0 + dz_dx * (x - x0) + dz_dy * (y - y0)`
/// derived from three screen-space triangle vertices `(x, y, z)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TriangleDepthPlane {
    pub origin_x: f32,
    pub origin_y: f32,
    pub origin_z: f32,
    pub dz_dx: f32,
    pub dz_dy: f32,
    /// Signed 2x screen-space area (positive = CCW, negative = CW, 0 = degenerate).
    pub signed_area2: f32,
}

impl TriangleDepthPlane {
    /// Constructs a depth plane from 3 screen-space vertices `[x, y, z]`.
    pub fn from_screen_vertices(v0: [f32; 3], v1: [f32; 3], v2: [f32; 3]) -> Self {
        let e1x = v1[0] - v0[0];
        let e1y = v1[1] - v0[1];
        let e1z = v1[2] - v0[2];

        let e2x = v2[0] - v0[0];
        let e2y = v2[1] - v0[1];
        let e2z = v2[2] - v0[2];

        let area2 = e1x * e2y - e1y * e2x;
        if area2.abs() <= 1e-12 {
            return Self {
                origin_x: v0[0],
                origin_y: v0[1],
                origin_z: v0[2],
                dz_dx: 0.0,
                dz_dy: 0.0,
                signed_area2: 0.0,
            };
        }

        // Solve:
        //   e1x * dz_dx + e1y * dz_dy = e1z
        //   e2x * dz_dx + e2y * dz_dy = e2z
        let inv = 1.0 / area2;
        let dz_dx = (e1z * e2y - e2z * e1y) * inv;
        let dz_dy = (e1x * e2z - e2x * e1z) * inv;

        Self {
            origin_x: v0[0],
            origin_y: v0[1],
            origin_z: v0[2],
            dz_dx,
            dz_dy,
            signed_area2: area2,
        }
    }

    /// Evaluates the unbiased depth `z` at screen coordinates `(x, y)`.
    #[inline]
    pub fn eval_z(&self, x: f32, y: f32) -> f32 {
        self.origin_z + self.dz_dx * (x - self.origin_x) + self.dz_dy * (y - self.origin_y)
    }

    /// Evaluates the polygon-offset-biased depth at `(x, y)` clamped to `[0.0, 1.0]`.
    #[inline]
    pub fn eval_biased_z(&self, x: f32, y: f32, offset: &PolygonOffsetState) -> f32 {
        let z = self.eval_z(x, y);
        offset.apply(z, self.dz_dx, self.dz_dy)
    }

    /// Returns whether this triangle is front-facing given `front_face` (`gl::CCW` or `gl::CW`).
    #[inline]
    pub fn facing(&self, front_face: GLenum) -> FragmentFacing {
        let is_ccw = self.signed_area2 >= 0.0;
        let is_front = if front_face == gl::CW { !is_ccw } else { is_ccw };
        if is_front {
            FragmentFacing::Front
        } else {
            FragmentFacing::Back
        }
    }
}

// ---------------------------------------------------------------------------
// Complete Per-Fragment Pipeline (Scissor -> Coverage -> Stencil -> Depth)
// ---------------------------------------------------------------------------

/// Depth test state paired with [`StencilState`] inside [`PerFragmentPipeline`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthState {
    pub test_enabled: bool,
    pub write_mask: bool,
    pub func: CompareFunc,
    pub clear_value: f32,
    pub range_near: f32,
    pub range_far: f32,
}

impl Default for DepthState {
    fn default() -> Self {
        Self {
            test_enabled: false,
            write_mask: true,
            func: CompareFunc::Less,
            clear_value: 1.0,
            range_near: 0.0,
            range_far: 1.0,
        }
    }
}

/// Sample coverage state (`SAMPLE_COVERAGE`, `SAMPLE_ALPHA_TO_COVERAGE`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleCoverageState {
    pub sample_coverage_enabled: bool,
    pub sample_alpha_to_coverage_enabled: bool,
    /// Coverage fraction in `[0.0, 1.0]`.
    pub value: f32,
    /// When `true`, inverts the generated coverage bitmask.
    pub invert: bool,
    /// Number of MSAA samples (1, 2, 4, or 8).
    pub sample_count: u8,
}

impl Default for SampleCoverageState {
    fn default() -> Self {
        Self {
            sample_coverage_enabled: false,
            sample_alpha_to_coverage_enabled: false,
            value: 1.0,
            invert: false,
            sample_count: 4,
        }
    }
}

impl SampleCoverageState {
    /// `gl.sampleCoverage(value, invert)`.
    pub fn set_coverage(&mut self, value: f32, invert: bool) {
        self.value = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.invert = invert;
    }

    /// Computes the active sample bitmask for a fragment with output `alpha` in `[0.0, 1.0]`.
    pub fn compute_mask(&self, alpha: f32) -> u8 {
        let n = self.sample_count.clamp(1, 8);
        let full_mask: u8 = if n == 8 { 0xFF } else { (1u8 << n) - 1 };
        let mut mask = full_mask;

        if self.sample_alpha_to_coverage_enabled {
            let a = alpha.clamp(0.0, 1.0);
            let active = (a * n as f32 + 0.5).floor().clamp(0.0, n as f32) as u8;
            let a_mask = if active == 0 {
                0
            } else if active >= 8 {
                0xFF
            } else {
                (1u8 << active) - 1
            };
            mask &= a_mask;
        }

        if self.sample_coverage_enabled {
            let active = (self.value * n as f32 + 0.5).floor().clamp(0.0, n as f32) as u8;
            let mut c_mask = if active == 0 {
                0
            } else if active >= 8 {
                0xFF
            } else {
                (1u8 << active) - 1
            };
            if self.invert {
                c_mask = (!c_mask) & full_mask;
            }
            mask &= c_mask;
        }

        mask
    }
}

/// Complete OpenGL ES 2.0 Chapter 4 per-fragment test pipeline.
#[derive(Debug, Clone)]
pub struct PerFragmentPipeline {
    pub scissor_enabled: bool,
    pub scissor_rect: ScissorRect,
    pub stencil: StencilState,
    pub depth: DepthState,
    pub polygon_offset: PolygonOffsetState,
    pub sample_coverage: SampleCoverageState,
}

impl Default for PerFragmentPipeline {
    fn default() -> Self {
        Self {
            scissor_enabled: false,
            scissor_rect: ScissorRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            stencil: StencilState::default(),
            depth: DepthState::default(),
            polygon_offset: PolygonOffsetState::default(),
            sample_coverage: SampleCoverageState::default(),
        }
    }
}

/// Detailed result of running a single fragment through [`PerFragmentPipeline::process_fragment`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FragmentTestResult {
    /// `true` if the fragment survived scissor, sample coverage, stencil, and depth tests and
    /// should proceed to color blending/write.
    pub write_color: bool,
    pub scissor_passed: bool,
    pub coverage_mask: u8,
    pub stencil_passed: bool,
    pub depth_passed: bool,
    pub biased_depth: f32,
    pub new_stencil: u8,
}

impl PerFragmentPipeline {
    /// Executes the exact OpenGL ES 2.0 Chapter 4 per-fragment test sequence:
    /// 1. Scissor test (if failed: no buffer writes).
    /// 2. Sample coverage / alpha-to-coverage (if mask == 0: fragment discarded).
    /// 3. Polygon offset depth bias.
    /// 4. Stencil test (if failed: apply `fail_op` to stencil buffer, skip depth write).
    /// 5. Depth test (if failed: apply `depth_fail_op` to stencil buffer; if passed: apply
    ///    `depth_pass_op` and write depth if `depth.write_mask` is true).
    #[allow(clippy::too_many_arguments)]
    pub fn process_fragment(
        &self,
        x: u32,
        y: u32,
        z: f32,
        dz_dx: f32,
        dz_dy: f32,
        alpha: f32,
        facing: FragmentFacing,
        depth_buf: &mut [f32],
        stencil_buf: &mut StencilBuffer,
    ) -> FragmentTestResult {
        if x >= stencil_buf.width || y >= stencil_buf.height {
            return FragmentTestResult {
                write_color: false,
                scissor_passed: false,
                coverage_mask: 0,
                stencil_passed: false,
                depth_passed: false,
                biased_depth: z,
                new_stencil: 0,
            };
        }

        let idx = y as usize * stencil_buf.width as usize + x as usize;
        let current_stencil = stencil_buf.data[idx];

        // 1. Scissor test.
        if self.scissor_enabled && !self.scissor_rect.contains(x, y) {
            return FragmentTestResult {
                write_color: false,
                scissor_passed: false,
                coverage_mask: 0,
                stencil_passed: false,
                depth_passed: false,
                biased_depth: z,
                new_stencil: current_stencil,
            };
        }

        // 2. Sample coverage / alpha-to-coverage.
        let coverage_mask = self.sample_coverage.compute_mask(alpha);
        if coverage_mask == 0 {
            return FragmentTestResult {
                write_color: false,
                scissor_passed: true,
                coverage_mask: 0,
                stencil_passed: false,
                depth_passed: false,
                biased_depth: z,
                new_stencil: current_stencil,
            };
        }

        // 3. Polygon offset bias.
        let biased_depth = self.polygon_offset.apply(z, dz_dx, dz_dy);

        // 4. Stencil test.
        let stencil_passed = self.stencil.test(facing, current_stencil);
        if !stencil_passed {
            let new_s = self
                .stencil
                .compute_updated_value(facing, current_stencil, false, false);
            stencil_buf.data[idx] = new_s;
            return FragmentTestResult {
                write_color: false,
                scissor_passed: true,
                coverage_mask,
                stencil_passed: false,
                depth_passed: false,
                biased_depth,
                new_stencil: new_s,
            };
        }

        // 5. Depth test.
        let depth_passed = if self.depth.test_enabled && idx < depth_buf.len() {
            self.depth.func.eval_depth(biased_depth, depth_buf[idx])
        } else {
            true
        };

        let new_s = self
            .stencil
            .compute_updated_value(facing, current_stencil, true, depth_passed);
        stencil_buf.data[idx] = new_s;

        if depth_passed && self.depth.test_enabled && self.depth.write_mask && idx < depth_buf.len()
        {
            depth_buf[idx] = biased_depth;
        }

        FragmentTestResult {
            write_color: depth_passed,
            scissor_passed: true,
            coverage_mask,
            stencil_passed: true,
            depth_passed,
            biased_depth,
            new_stencil: new_s,
        }
    }
}

// ---------------------------------------------------------------------------
// OES_standard_derivatives: 2x2 Quad Screen-Space Derivatives (dFdx, dFdy, fwidth)
// ---------------------------------------------------------------------------

/// `FRAGMENT_SHADER_DERIVATIVE_HINT_OES` accuracy/performance hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DerivativeHint {
    #[default]
    DontCare,
    /// Coarse derivatives: one shared `dFdx` and `dFdy` across the entire 2x2 quad.
    Fastest,
    /// Fine derivatives: per-row `dFdx` and per-column `dFdy` inside the 2x2 quad.
    Nicest,
}

impl DerivativeHint {
    pub const fn from_gl(hint: GLenum) -> Option<Self> {
        match hint {
            gl::DONT_CARE => Some(Self::DontCare),
            gl::FASTEST => Some(Self::Fastest),
            gl::NICEST => Some(Self::Nicest),
            _ => None,
        }
    }

    pub const fn to_gl(self) -> GLenum {
        match self {
            Self::DontCare => gl::DONT_CARE,
            Self::Fastest => gl::FASTEST,
            Self::Nicest => gl::NICEST,
        }
    }
}

/// Trait implemented by GLSL ES float scalar and vector types (`float`, `vec2`, `vec3`, `vec4`)
/// supporting screen-space partial derivatives `dFdx`, `dFdy`, and `fwidth`.
pub trait DerivativeValue: Copy + PartialEq {
    fn zero() -> Self;
    fn sub(self, rhs: Self) -> Self;
    fn add(self, rhs: Self) -> Self;
    fn abs_val(self) -> Self;
    fn scale(self, s: f32) -> Self;
}

impl DerivativeValue for f32 {
    #[inline]
    fn zero() -> Self {
        0.0
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self - rhs
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self + rhs
    }
    #[inline]
    fn abs_val(self) -> Self {
        self.abs()
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        self * s
    }
}

impl DerivativeValue for [f32; 2] {
    #[inline]
    fn zero() -> Self {
        [0.0; 2]
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        [self[0] - rhs[0], self[1] - rhs[1]]
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        [self[0] + rhs[0], self[1] + rhs[1]]
    }
    #[inline]
    fn abs_val(self) -> Self {
        [self[0].abs(), self[1].abs()]
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        [self[0] * s, self[1] * s]
    }
}

impl DerivativeValue for [f32; 3] {
    #[inline]
    fn zero() -> Self {
        [0.0; 3]
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        [self[0] - rhs[0], self[1] - rhs[1], self[2] - rhs[2]]
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        [self[0] + rhs[0], self[1] + rhs[1], self[2] + rhs[2]]
    }
    #[inline]
    fn abs_val(self) -> Self {
        [self[0].abs(), self[1].abs(), self[2].abs()]
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        [self[0] * s, self[1] * s, self[2] * s]
    }
}

impl DerivativeValue for [f32; 4] {
    #[inline]
    fn zero() -> Self {
        [0.0; 4]
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        [
            self[0] - rhs[0],
            self[1] - rhs[1],
            self[2] - rhs[2],
            self[3] - rhs[3],
        ]
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        [
            self[0] + rhs[0],
            self[1] + rhs[1],
            self[2] + rhs[2],
            self[3] + rhs[3],
        ]
    }
    #[inline]
    fn abs_val(self) -> Self {
        [self[0].abs(), self[1].abs(), self[2].abs(), self[3].abs()]
    }
    #[inline]
    fn scale(self, s: f32) -> Self {
        [self[0] * s, self[1] * s, self[2] * s, self[3] * s]
    }
}

/// 2x2 pixel fragment quad used by GPU rasterizers to evaluate `dFdx`, `dFdy`, and `fwidth`
/// (`OES_standard_derivatives`).
///
/// Lane indexing in OpenGL window coordinates (origin at bottom-left, `+x` right, `+y` up):
/// - lane `0`: `(x0, y0)` (bottom-left)
/// - lane `1`: `(x0 + 1, y0)` (bottom-right)
/// - lane `2`: `(x0, y0 + 1)` (top-left)
/// - lane `3`: `(x0 + 1, y0 + 1)` (top-right)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad2x2<T: DerivativeValue> {
    /// Values at `[bottom_left, bottom_right, top_left, top_right]`.
    pub lanes: [T; 4],
    /// Which lanes are covered by the primitive (uncovered lanes act as helper invocations).
    pub active_mask: [bool; 4],
}

impl<T: DerivativeValue> Quad2x2<T> {
    /// Constructs a quad with all 4 lanes active: `[bl, br, tl, tr]`.
    pub const fn new(bl: T, br: T, tl: T, tr: T) -> Self {
        Self {
            lanes: [bl, br, tl, tr],
            active_mask: [true; 4],
        }
    }

    /// Constructs a quad with explicit active lane coverage mask.
    pub const fn with_mask(lanes: [T; 4], active_mask: [bool; 4]) -> Self {
        Self { lanes, active_mask }
    }

    /// Coarse horizontal derivative `dFdxCoarse`: shared across all 4 lanes (`br - bl` from bottom
    /// row, or averaged across both rows for symmetry). Here we follow standard GPU hardware
    /// `dFdxCoarse = lane[1] - lane[0]` (bottom row difference).
    #[inline]
    pub fn dfdx_coarse(&self) -> [T; 4] {
        let dx = self.lanes[1].sub(self.lanes[0]);
        [dx, dx, dx, dx]
    }

    /// Coarse vertical derivative `dFdyCoarse`: `lane[2] - lane[0]` (left column difference,
    /// `+y` upward in OpenGL window space).
    #[inline]
    pub fn dfdy_coarse(&self) -> [T; 4] {
        let dy = self.lanes[2].sub(self.lanes[0]);
        [dy, dy, dy, dy]
    }

    /// Fine horizontal derivative `dFdxFine`: exact per-row difference:
    /// - bottom row (`0, 1`): `lanes[1] - lanes[0]`
    /// - top row (`2, 3`): `lanes[3] - lanes[2]`
    #[inline]
    pub fn dfdx_fine(&self) -> [T; 4] {
        let dx_bot = self.lanes[1].sub(self.lanes[0]);
        let dx_top = self.lanes[3].sub(self.lanes[2]);
        [dx_bot, dx_bot, dx_top, dx_top]
    }

    /// Fine vertical derivative `dFdyFine`: exact per-column difference:
    /// - left col (`0, 2`): `lanes[2] - lanes[0]`
    /// - right col (`1, 3`): `lanes[3] - lanes[1]`
    #[inline]
    pub fn dfdy_fine(&self) -> [T; 4] {
        let dy_left = self.lanes[2].sub(self.lanes[0]);
        let dy_right = self.lanes[3].sub(self.lanes[1]);
        [dy_left, dy_right, dy_left, dy_right]
    }

    /// Evaluates `dFdx(p)` respecting the configured [`DerivativeHint`].
    #[inline]
    pub fn dfdx(&self, hint: DerivativeHint) -> [T; 4] {
        match hint {
            DerivativeHint::Fastest => self.dfdx_coarse(),
            DerivativeHint::DontCare | DerivativeHint::Nicest => self.dfdx_fine(),
        }
    }

    /// Evaluates `dFdy(p)` respecting the configured [`DerivativeHint`].
    #[inline]
    pub fn dfdy(&self, hint: DerivativeHint) -> [T; 4] {
        match hint {
            DerivativeHint::Fastest => self.dfdy_coarse(),
            DerivativeHint::DontCare | DerivativeHint::Nicest => self.dfdy_fine(),
        }
    }

    /// Evaluates `fwidth(p) = abs(dFdx(p)) + abs(dFdy(p))` per `OES_standard_derivatives`.
    #[inline]
    pub fn fwidth(&self, hint: DerivativeHint) -> [T; 4] {
        let dx = self.dfdx(hint);
        let dy = self.dfdy(hint);
        [
            dx[0].abs_val().add(dy[0].abs_val()),
            dx[1].abs_val().add(dy[1].abs_val()),
            dx[2].abs_val().add(dy[2].abs_val()),
            dx[3].abs_val().add(dy[3].abs_val()),
        ]
    }

    /// Evaluates `dFdx`, `dFdy`, and `fwidth` for a single lane index `0..4`.
    #[inline]
    pub fn lane_derivatives(&self, lane: usize, hint: DerivativeHint) -> (T, T, T) {
        let l = lane & 3;
        let dx = self.dfdx(hint)[l];
        let dy = self.dfdy(hint)[l];
        let fw = dx.abs_val().add(dy.abs_val());
        (dx, dy, fw)
    }

    /// Returns the number of active (non-helper) lanes in this quad.
    #[inline]
    pub fn active_count(&self) -> usize {
        self.active_mask.iter().filter(|&&a| a).count()
    }
}

/// Free-function helper for GLSL ES `dFdx(p)` on a 2x2 quad.
#[inline]
pub fn dfdx<T: DerivativeValue>(quad: &Quad2x2<T>, hint: DerivativeHint) -> [T; 4] {
    quad.dfdx(hint)
}

/// Free-function helper for GLSL ES `dFdy(p)` on a 2x2 quad.
#[inline]
pub fn dfdy<T: DerivativeValue>(quad: &Quad2x2<T>, hint: DerivativeHint) -> [T; 4] {
    quad.dfdy(hint)
}

/// Free-function helper for GLSL ES `fwidth(p) = abs(dFdx(p)) + abs(dFdy(p))` on a 2x2 quad.
#[inline]
pub fn fwidth<T: DerivativeValue>(quad: &Quad2x2<T>, hint: DerivativeHint) -> [T; 4] {
    quad.fwidth(hint)
}

/// Computes the 2D texture mipmap LOD `lambda = log2(max(|d(u,v)/dx|, |d(u,v)/dy|))` for each
/// lane of a UV quad given texture dimensions `(tex_w, tex_h)` and optional LOD `bias`.
pub fn compute_quad_texture_lod_2d(
    uv_quad: &Quad2x2<[f32; 2]>,
    tex_w: u32,
    tex_h: u32,
    hint: DerivativeHint,
    bias: f32,
) -> [f32; 4] {
    if tex_w == 0 || tex_h == 0 {
        return [bias; 4];
    }
    let dx = uv_quad.dfdx(hint);
    let dy = uv_quad.dfdy(hint);
    let w = tex_w as f32;
    let h = tex_h as f32;
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let rx2 = (dx[i][0] * w).powi(2) + (dx[i][1] * h).powi(2);
        let ry2 = (dy[i][0] * w).powi(2) + (dy[i][1] * h).powi(2);
        let rho2 = rx2.max(ry2);
        out[i] = if rho2 <= 1e-20 || !rho2.is_finite() {
            bias
        } else {
            0.5 * rho2.log2() + bias
        };
    }
    out
}

/// Computes the anisotropy ratio `major_axis / minor_axis` for each lane of a UV quad
/// (useful for `EXT_texture_filter_anisotropic` tap count selection).
pub fn compute_quad_anisotropy_ratio(
    uv_quad: &Quad2x2<[f32; 2]>,
    tex_w: u32,
    tex_h: u32,
    max_anisotropy: f32,
    hint: DerivativeHint,
) -> [f32; 4] {
    let dx = uv_quad.dfdx(hint);
    let dy = uv_quad.dfdy(hint);
    let w = tex_w as f32;
    let h = tex_h as f32;
    let cap = max_anisotropy.max(1.0);
    let mut out = [1.0f32; 4];
    for i in 0..4 {
        let lx = ((dx[i][0] * w).powi(2) + (dx[i][1] * h).powi(2)).sqrt();
        let ly = ((dy[i][0] * w).powi(2) + (dy[i][1] * h).powi(2)).sqrt();
        let pmax = lx.max(ly);
        let pmin = lx.min(ly);
        out[i] = if pmin <= 1e-12 {
            1.0
        } else {
            (pmax / pmin).clamp(1.0, cap)
        };
    }
    out
}

/// Full-screen / tile-based 2x2 quad derivative evaluator over a 2D plane of attribute values.
/// Groups pixels into hardware-aligned `2x2` blocks `(2*qx, 2*qy)` and computes exact
/// `dFdx`, `dFdy`, and `fwidth` buffers.
#[derive(Debug, Clone)]
pub struct QuadDerivativeGrid<T: DerivativeValue> {
    pub width: u32,
    pub height: u32,
    pub values: Vec<T>,
}

impl<T: DerivativeValue> QuadDerivativeGrid<T> {
    /// Creates a grid initialized to zero.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            values: vec![T::zero(); (width as usize).saturating_mul(height as usize)],
        }
    }

    /// Creates a grid from an existing row-major buffer (`y = 0` is bottom row).
    pub fn from_vec(width: u32, height: u32, values: Vec<T>) -> Result<Self, StencilError> {
        let expected = (width as usize).saturating_mul(height as usize);
        if values.len() != expected {
            return Err(StencilError::InvalidValue(format!(
                "grid buffer length {} does not match {width}x{height} ({expected})",
                values.len()
            )));
        }
        Ok(Self {
            width,
            height,
            values,
        })
    }

    /// Sets value at `(x, y)`.
    #[inline]
    pub fn set(&mut self, x: u32, y: u32, v: T) {
        if x < self.width && y < self.height {
            self.values[y as usize * self.width as usize + x as usize] = v;
        }
    }

    /// Reads value at `(x, y)` clamping to edge for odd-sized grids.
    #[inline]
    pub fn get_clamped(&self, x: u32, y: u32) -> T {
        if self.width == 0 || self.height == 0 {
            return T::zero();
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        self.values[cy * self.width as usize + cx]
    }

    /// Extracts the 2x2 quad containing pixel `(x, y)`.
    pub fn quad_at(&self, x: u32, y: u32) -> Quad2x2<T> {
        let qx = x & !1;
        let qy = y & !1;
        Quad2x2::new(
            self.get_clamped(qx, qy),
            self.get_clamped(qx + 1, qy),
            self.get_clamped(qx, qy + 1),
            self.get_clamped(qx + 1, qy + 1),
        )
    }

    /// Evaluates `(dFdx, dFdy, fwidth)` at pixel `(x, y)` using its enclosing 2x2 quad.
    pub fn derivatives_at(&self, x: u32, y: u32, hint: DerivativeHint) -> (T, T, T) {
        let quad = self.quad_at(x, y);
        let lane = ((y & 1) << 1) | (x & 1);
        quad.lane_derivatives(lane as usize, hint)
    }

    /// Computes full-grid `(dfdx_buf, dfdy_buf, fwidth_buf)` planes.
    pub fn compute_all(&self, hint: DerivativeHint) -> (Vec<T>, Vec<T>, Vec<T>) {
        let total = (self.width as usize).saturating_mul(self.height as usize);
        let mut out_dx = vec![T::zero(); total];
        let mut out_dy = vec![T::zero(); total];
        let mut out_fw = vec![T::zero(); total];

        let q_cols = self.width.div_ceil(2);
        let q_rows = self.height.div_ceil(2);

        for qy in 0..q_rows {
            let y0 = qy * 2;
            for qx in 0..q_cols {
                let x0 = qx * 2;
                let quad = self.quad_at(x0, y0);
                let dx = quad.dfdx(hint);
                let dy = quad.dfdy(hint);
                let fw = quad.fwidth(hint);

                let coords = [(x0, y0), (x0 + 1, y0), (x0, y0 + 1), (x0 + 1, y0 + 1)];
                for (lane, &(px, py)) in coords.iter().enumerate() {
                    if px < self.width && py < self.height {
                        let idx = py as usize * self.width as usize + px as usize;
                        out_dx[idx] = dx[lane];
                        out_dy[idx] = dy[lane];
                        out_fw[idx] = fw[lane];
                    }
                }
            }
        }
        (out_dx, out_dy, out_fw)
    }
}

/// Computes an anti-aliased signed-distance-field step using `fwidth`:
/// `smoothstep(edge - fw, edge + fw, value)` — the canonical WebGL `OES_standard_derivatives`
/// screen-space anti-aliasing idiom.
pub fn antialiased_step(edge: f32, value: f32, fw: f32) -> f32 {
    let half = (fw * 0.5).max(1e-6);
    let t = ((value - (edge - half)) / (2.0 * half)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Computes a flat-shaded geometric normal from a 2x2 quad of world/view-space positions
/// using `normalize(cross(dFdx(pos), dFdy(pos)))`.
pub fn quad_flat_normal(pos_quad: &Quad2x2<[f32; 3]>, hint: DerivativeHint) -> [[f32; 3]; 4] {
    let dx = pos_quad.dfdx(hint);
    let dy = pos_quad.dfdy(hint);
    let mut out = [[0.0f32; 3]; 4];
    for i in 0..4 {
        let a = dx[i];
        let b = dy[i];
        let cx = a[1] * b[2] - a[2] * b[1];
        let cy = a[2] * b[0] - a[0] * b[2];
        let cz = a[0] * b[1] - a[1] * b[0];
        let len = (cx * cx + cy * cy + cz * cz).sqrt();
        out[i] = if len <= 1e-12 {
            [0.0, 0.0, 1.0]
        } else {
            [cx / len, cy / len, cz / len]
        };
    }
    out
}

/// Manages `OES_standard_derivatives` extension state and `gl.hint(FRAGMENT_SHADER_DERIVATIVE_HINT_OES, mode)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DerivativeExtensionState {
    pub enabled: bool,
    pub hint: DerivativeHint,
}

impl Default for DerivativeExtensionState {
    fn default() -> Self {
        Self {
            enabled: true,
            hint: DerivativeHint::DontCare,
        }
    }
}

impl DerivativeExtensionState {
    /// `gl.hint(target, mode)` for `FRAGMENT_SHADER_DERIVATIVE_HINT_OES`.
    pub fn set_hint(&mut self, target: GLenum, mode: GLenum) -> Result<(), StencilError> {
        if target != gl::FRAGMENT_SHADER_DERIVATIVE_HINT_OES {
            return Err(StencilError::InvalidEnum(format!(
                "unsupported hint target 0x{target:04X}"
            )));
        }
        let parsed = DerivativeHint::from_gl(mode)
            .ok_or_else(|| StencilError::InvalidEnum(format!("invalid hint mode 0x{mode:04X}")))?;
        self.hint = parsed;
        Ok(())
    }

    /// Queries `FRAGMENT_SHADER_DERIVATIVE_HINT_OES`.
    pub fn get_hint(&self) -> GLenum {
        self.hint.to_gl()
    }
}

/// Depth buffer with configurable precision (16/24-bit), `depthRange`, and scissor-aware clear.
#[derive(Debug, Clone)]
pub struct DepthBuffer {
    pub width: u32,
    pub height: u32,
    pub bits: u8,
    pub data: Vec<f32>,
}

impl DepthBuffer {
    /// Allocates a depth buffer initialized to `1.0` (far plane).
    pub fn new(width: u32, height: u32, bits: u8) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            bits: bits.clamp(8, 32),
            data: vec![1.0; len],
        }
    }

    /// Resizes and resets depth buffer to `1.0`.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.data.clear();
        self.data
            .resize((width as usize).saturating_mul(height as usize), 1.0);
    }

    /// Maps NDC depth `z_ndc` in `[-1, 1]` to window depth `[range_near, range_far]` per GLES 2.0 §2.12.1.
    #[inline]
    pub fn ndc_to_window_depth(z_ndc: f32, range_near: f32, range_far: f32) -> f32 {
        let n = range_near.clamp(0.0, 1.0);
        let f = range_far.clamp(0.0, 1.0);
        (((f - n) * 0.5) * z_ndc + (n + f) * 0.5).clamp(0.0, 1.0)
    }

    /// Quantizes a `[0, 1]` depth value to the fixed-point precision of `self.bits`.
    #[inline]
    pub fn quantize(&self, z: f32) -> f32 {
        let max_int = ((1u64 << self.bits.clamp(8, 32)) - 1) as f64;
        let q = (z.clamp(0.0, 1.0) as f64 * max_int + 0.5).floor();
        (q / max_int) as f32
    }

    /// Clears the depth buffer respecting `write_mask` and optional scissor box.
    pub fn clear(&mut self, clear_value: f32, write_mask: bool, scissor: Option<ScissorRect>) {
        if !write_mask || self.width == 0 || self.height == 0 {
            return;
        }
        let cv = clear_value.clamp(0.0, 1.0);
        match scissor {
            None => self.data.fill(cv),
            Some(sc) => {
                let x0 = sc.x.max(0).min(self.width as i32) as u32;
                let y0 = sc.y.max(0).min(self.height as i32) as u32;
                let x1 = (sc.x as i64 + sc.width as i64).clamp(0, self.width as i64) as u32;
                let y1 = (sc.y as i64 + sc.height as i64).clamp(0, self.height as i64) as u32;
                for y in y0..y1 {
                    let row = y as usize * self.width as usize;
                    for x in x0..x1 {
                        self.data[row + x as usize] = cv;
                    }
                }
            }
        }
    }

    /// Reads depth at `(x, y)`.
    #[inline]
    pub fn get(&self, x: u32, y: u32) -> f32 {
        if x >= self.width || y >= self.height {
            return 1.0;
        }
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// Writes depth at `(x, y)`.
    #[inline]
    pub fn set(&mut self, x: u32, y: u32, z: f32) {
        if x < self.width && y < self.height {
            self.data[y as usize * self.width as usize + x as usize] = z.clamp(0.0, 1.0);
        }
    }
}

/// Shadow volume algorithm preset configuring separate front/back stencil ops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowVolumeMode {
    /// Classic Z-Pass: front faces increment-wrap on depth pass; back faces decrement-wrap on depth pass.
    ZPass,
    /// Carmack's Reverse (Z-Fail): back faces increment-wrap on depth fail; front faces decrement-wrap on depth fail.
    ZFail,
}

/// Configures a [`StencilState`] for two-sided stencil shadow volume counting or shadow testing.
pub struct StencilShadowVolume;

impl StencilShadowVolume {
    /// Configures `state` for the shadow-volume counting pass (uses `INCR_WRAP` / `DECR_WRAP`).
    pub fn configure_volume_pass(state: &mut StencilState, mode: ShadowVolumeMode) {
        state.set_enabled(true);
        let _ = state.stencil_func(gl::ALWAYS, 0, 0xFF);
        state.stencil_mask(0xFF);
        match mode {
            ShadowVolumeMode::ZPass => {
                let _ = state.stencil_op_separate(
                    gl::FRONT,
                    gl::KEEP,
                    gl::KEEP,
                    gl::INCR_WRAP,
                );
                let _ = state.stencil_op_separate(
                    gl::BACK,
                    gl::KEEP,
                    gl::KEEP,
                    gl::DECR_WRAP,
                );
            }
            ShadowVolumeMode::ZFail => {
                let _ = state.stencil_op_separate(
                    gl::FRONT,
                    gl::KEEP,
                    gl::DECR_WRAP,
                    gl::KEEP,
                );
                let _ = state.stencil_op_separate(
                    gl::BACK,
                    gl::KEEP,
                    gl::INCR_WRAP,
                    gl::KEEP,
                );
            }
        }
    }

    /// Configures `state` for the lit-pixel pass: passes only where stencil == 0 (unshadowed).
    pub fn configure_lit_pass(state: &mut StencilState) {
        state.set_enabled(true);
        let _ = state.stencil_func(gl::EQUAL, 0, 0xFF);
        let _ = state.stencil_op(gl::KEEP, gl::KEEP, gl::KEEP);
        state.stencil_mask(0x00);
    }

    /// Configures `state` for the shadowed-pixel pass: passes only where stencil != 0.
    pub fn configure_shadowed_pass(state: &mut StencilState) {
        state.set_enabled(true);
        let _ = state.stencil_func(gl::NOTEQUAL, 0, 0xFF);
        let _ = state.stencil_op(gl::KEEP, gl::KEEP, gl::KEEP);
        state.stencil_mask(0x00);
    }
}

/// Hierarchical nested stencil clipping stack (supports up to 255 nested clip regions).
#[derive(Debug, Clone, Default)]
pub struct StencilClipStack {
    depth: u8,
}

impl StencilClipStack {
    /// Creates an empty clip stack at depth 0.
    pub const fn new() -> Self {
        Self { depth: 0 }
    }

    /// Current nesting depth.
    pub const fn depth(&self) -> u8 {
        self.depth
    }

    /// Configures `state` to rasterize a new nested clip mask, incrementing stencil from `depth`
    /// to `depth + 1` only where the parent clip (`stencil == depth`) is already set.
    pub fn begin_push_clip(&mut self, state: &mut StencilState) -> Result<u8, StencilError> {
        if self.depth == u8::MAX {
            return Err(StencilError::InvalidValue(
                "stencil clip stack overflow (max depth 255)".into(),
            ));
        }
        let parent_depth = self.depth;
        self.depth += 1;
        state.set_enabled(true);
        state.stencil_func(gl::EQUAL, parent_depth as GLint, 0xFF)?;
        state.stencil_op(gl::KEEP, gl::KEEP, gl::INCR)?;
        state.stencil_mask(0xFF);
        Ok(self.depth)
    }

    /// Configures `state` to draw normal content clipped to the current nesting depth.
    pub fn configure_draw(&self, state: &mut StencilState) -> Result<(), StencilError> {
        if self.depth == 0 {
            state.set_enabled(false);
            return Ok(());
        }
        state.set_enabled(true);
        state.stencil_func(gl::EQUAL, self.depth as GLint, 0xFF)?;
        state.stencil_op(gl::KEEP, gl::KEEP, gl::KEEP)?;
        state.stencil_mask(0x00);
        Ok(())
    }

    /// Configures `state` to pop the innermost clip region, decrementing stencil from `depth`
    /// back to `depth - 1`.
    pub fn begin_pop_clip(&mut self, state: &mut StencilState) -> Result<u8, StencilError> {
        if self.depth == 0 {
            return Err(StencilError::InvalidValue("stencil clip stack underflow".into()));
        }
        let current = self.depth;
        self.depth -= 1;
        state.set_enabled(true);
        state.stencil_func(gl::EQUAL, current as GLint, 0xFF)?;
        state.stencil_op(gl::KEEP, gl::KEEP, gl::DECR)?;
        state.stencil_mask(0xFF);
        Ok(self.depth)
    }
}

/// Vertex input for the 2x2-quad-aligned [`QuadRasterizer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadVertex {
    /// Screen-space position `[x, y, z]` (`z` in `[0, 1]`).
    pub pos: [f32; 3],
    /// Reciprocal clip-space `w` (`1.0 / clip_w`) for perspective-correct interpolation.
    pub inv_w: f32,
    /// Texture coordinates `[u, v]` for screen-space derivative computation.
    pub uv: [f32; 2],
}

/// Per-lane payload delivered by [`QuadRasterizer::rasterize_triangle`] to a fragment shader closure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadFragmentInvocation {
    pub x: u32,
    pub y: u32,
    pub uv: [f32; 2],
    pub duv_dx: [f32; 2],
    pub duv_dy: [f32; 2],
    pub fwidth_uv: [f32; 2],
    pub test_result: FragmentTestResult,
}

/// 2x2-quad-aligned triangle rasterizer integrating [`TriangleDepthPlane`],
/// [`PolygonOffsetState`], [`PerFragmentPipeline`], and `OES_standard_derivatives`.
///
/// Uncovered pixels inside partially-covered 2x2 quads are evaluated as helper lanes so
/// `dFdx`, `dFdy`, and `fwidth` remain exact along triangle edges without writing to buffers.
pub struct QuadRasterizer;

impl QuadRasterizer {
    /// Rasterizes a single triangle in 2x2 pixel quads, invoking `on_fragment` for every covered
    /// lane that passes scissor, coverage, stencil, and depth tests. Returns total fragments
    /// that passed all tests and wrote color.
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_triangle<F>(
        v0: QuadVertex,
        v1: QuadVertex,
        v2: QuadVertex,
        front_face: GLenum,
        pipeline: &PerFragmentPipeline,
        hint: DerivativeHint,
        depth_buf: &mut DepthBuffer,
        stencil_buf: &mut StencilBuffer,
        mut on_fragment: F,
    ) -> usize
    where
        F: FnMut(QuadFragmentInvocation),
    {
        let plane = TriangleDepthPlane::from_screen_vertices(v0.pos, v1.pos, v2.pos);
        if plane.signed_area2.abs() <= 1e-12 {
            return 0;
        }
        let facing = plane.facing(front_face);
        let w = stencil_buf.width.min(depth_buf.width);
        let h = stencil_buf.height.min(depth_buf.height);
        if w == 0 || h == 0 {
            return 0;
        }

        let min_x = v0
            .pos[0]
            .min(v1.pos[0])
            .min(v2.pos[0])
            .floor()
            .max(0.0) as u32;
        let max_x = v0
            .pos[0]
            .max(v1.pos[0])
            .max(v2.pos[0])
            .ceil()
            .min((w - 1) as f32) as u32;
        let min_y = v0
            .pos[1]
            .min(v1.pos[1])
            .min(v2.pos[1])
            .floor()
            .max(0.0) as u32;
        let max_y = v0
            .pos[1]
            .max(v1.pos[1])
            .max(v2.pos[1])
            .ceil()
            .min((h - 1) as f32) as u32;

        if min_x > max_x || min_y > max_y {
            return 0;
        }

        // Align bounding box to 2x2 quad boundaries.
        let qx0 = min_x & !1;
        let qy0 = min_y & !1;
        let inv_area = 1.0 / plane.signed_area2;
        let mut passed_count = 0usize;

        let mut y = qy0;
        while y <= max_y {
            let mut x = qx0;
            while x <= max_x {
                let coords = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
                let mut active = [false; 4];
                let mut uvs = [[0.0f32; 2]; 4];
                let mut zs = [0.0f32; 4];
                let mut any_active = false;

                for (lane, &(px, py)) in coords.iter().enumerate() {
                    let fx = px as f32 + 0.5;
                    let fy = py as f32 + 0.5;
                    let w0 = edge_fn(v1.pos, v2.pos, fx, fy) * inv_area;
                    let w1 = edge_fn(v2.pos, v0.pos, fx, fy) * inv_area;
                    let w2 = edge_fn(v0.pos, v1.pos, fx, fy) * inv_area;

                    // Perspective-correct UV evaluated even on helper lanes for valid quad derivatives.
                    let inv_w = w0 * v0.inv_w + w1 * v1.inv_w + w2 * v2.inv_w;
                    let denom = if inv_w.abs() > 1e-12 { inv_w } else { 1.0 };
                    uvs[lane] = [
                        (w0 * v0.uv[0] * v0.inv_w + w1 * v1.uv[0] * v1.inv_w + w2 * v2.uv[0] * v2.inv_w)
                            / denom,
                        (w0 * v0.uv[1] * v0.inv_w + w1 * v1.uv[1] * v1.inv_w + w2 * v2.uv[1] * v2.inv_w)
                            / denom,
                    ];
                    zs[lane] = plane.eval_z(fx, fy);

                    if px < w && py < h && w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        active[lane] = true;
                        any_active = true;
                    }
                }

                if any_active {
                    let uv_quad = Quad2x2::with_mask(uvs, active);
                    let duv_dx = uv_quad.dfdx(hint);
                    let duv_dy = uv_quad.dfdy(hint);
                    let fw_uv = uv_quad.fwidth(hint);

                    for (lane, &(px, py)) in coords.iter().enumerate() {
                        if !active[lane] {
                            continue;
                        }
                        let res = pipeline.process_fragment(
                            px,
                            py,
                            zs[lane],
                            plane.dz_dx,
                            plane.dz_dy,
                            1.0,
                            facing,
                            &mut depth_buf.data,
                            stencil_buf,
                        );
                        if res.write_color {
                            passed_count += 1;
                            on_fragment(QuadFragmentInvocation {
                                x: px,
                                y: py,
                                uv: uvs[lane],
                                duv_dx: duv_dx[lane],
                                duv_dy: duv_dy[lane],
                                fwidth_uv: fw_uv[lane],
                                test_result: res,
                            });
                        }
                    }
                }

                x += 2;
            }
            y += 2;
        }

        passed_count
    }
}

#[inline]
fn edge_fn(a: [f32; 3], b: [f32; 3], px: f32, py: f32) -> f32 {
    (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stencil_ops_saturating_and_wrapping() {
        assert_eq!(StencilOp::Keep.apply(42, 7, 255), 42);
        assert_eq!(StencilOp::Zero.apply(42, 7, 255), 0);
        assert_eq!(StencilOp::Replace.apply(42, 7, 255), 7);
        assert_eq!(StencilOp::Incr.apply(254, 0, 255), 255);
        assert_eq!(StencilOp::Incr.apply(255, 0, 255), 255);
        assert_eq!(StencilOp::Decr.apply(1, 0, 255), 0);
        assert_eq!(StencilOp::Decr.apply(0, 0, 255), 0);
        assert_eq!(StencilOp::Invert.apply(0x0F, 0, 0xFF), 0xF0);
        assert_eq!(StencilOp::IncrWrap.apply(255, 0, 255), 0);
        assert_eq!(StencilOp::DecrWrap.apply(0, 0, 255), 255);
    }

    #[test]
    fn polygon_offset_slope_and_units() {
        let mut po = PolygonOffsetState::new(16);
        po.enabled = true;
        po.set_offset(2.0, 4.0);
        let r = po.minimum_resolvable_difference();
        assert!((r - 1.0 / 65535.0).abs() < 1e-9);

        let plane = TriangleDepthPlane::from_screen_vertices(
            [0.0, 0.0, 0.2],
            [10.0, 0.0, 0.4],
            [0.0, 10.0, 0.3],
        );
        assert!((plane.dz_dx - 0.02).abs() < 1e-6);
        assert!((plane.dz_dy - 0.01).abs() < 1e-6);

        let expected = 0.2 + 0.02 * 2.0 + 4.0 * r;
        assert!((plane.eval_biased_z(0.0, 0.0, &po) - expected).abs() < 1e-6);
    }

    #[test]
    fn quad_derivatives_linear_field() {
        // f(x, y) = 3x + 5y + 1
        let q = Quad2x2::new(1.0f32, 4.0, 6.0, 9.0);
        assert_eq!(dfdx(&q, DerivativeHint::Nicest), [3.0, 3.0, 3.0, 3.0]);
        assert_eq!(dfdy(&q, DerivativeHint::Nicest), [5.0, 5.0, 5.0, 5.0]);
        assert_eq!(fwidth(&q, DerivativeHint::Nicest), [8.0, 8.0, 8.0, 8.0]);
    }
}
