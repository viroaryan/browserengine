//! WebGL 1.0 / OpenGL ES 2.0 `TEXTURE_CUBE_MAP` 6-face storage, mipmap generation,
//! exact Table 3.19 major-axis projection, seamless & standard bilinear/trilinear sampling,
//! completeness verification, and IBL/atlas utilities.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::f32::consts::PI;

use crate::gl::{self, GLenum};

/// Maximum supported cubemap face dimension (width == height).
pub const MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 4096;

/// Maximum mipmap level index (`log2(4096) = 12`).
pub const MAX_CUBE_MAP_MIP_LEVELS: u32 = 13;

/// Number of faces in a cubemap.
pub const CUBE_FACE_COUNT: usize = 6;

/// Opaque handle for a cubemap texture inside [`CubeMapManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CubeMapId(pub u32);

/// One of the six faces of a `TEXTURE_CUBE_MAP`, ordered identically to OpenGL ES 2.0
/// (`0x8515`..=`0x851A`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum CubeFace {
    PositiveX = 0,
    NegativeX = 1,
    PositiveY = 2,
    NegativeY = 3,
    PositiveZ = 4,
    NegativeZ = 5,
}

impl CubeFace {
    /// All six cubemap faces in canonical GLenum order.
    pub const ALL: [CubeFace; CUBE_FACE_COUNT] = [
        CubeFace::PositiveX,
        CubeFace::NegativeX,
        CubeFace::PositiveY,
        CubeFace::NegativeY,
        CubeFace::PositiveZ,
        CubeFace::NegativeZ,
    ];

    /// Converts an OpenGL ES 2.0 cubemap face target (`0x8515`..=`0x851A`) into a [`CubeFace`].
    pub const fn from_gl_target(target: GLenum) -> Option<Self> {
        match target {
            gl::TEXTURE_CUBE_MAP_POSITIVE_X => Some(Self::PositiveX),
            gl::TEXTURE_CUBE_MAP_NEGATIVE_X => Some(Self::NegativeX),
            gl::TEXTURE_CUBE_MAP_POSITIVE_Y => Some(Self::PositiveY),
            gl::TEXTURE_CUBE_MAP_NEGATIVE_Y => Some(Self::NegativeY),
            gl::TEXTURE_CUBE_MAP_POSITIVE_Z => Some(Self::PositiveZ),
            gl::TEXTURE_CUBE_MAP_NEGATIVE_Z => Some(Self::NegativeZ),
            _ => None,
        }
    }

    /// Converts this face back to its OpenGL ES 2.0 `GLenum` target.
    pub const fn to_gl_target(self) -> GLenum {
        match self {
            Self::PositiveX => gl::TEXTURE_CUBE_MAP_POSITIVE_X,
            Self::NegativeX => gl::TEXTURE_CUBE_MAP_NEGATIVE_X,
            Self::PositiveY => gl::TEXTURE_CUBE_MAP_POSITIVE_Y,
            Self::NegativeY => gl::TEXTURE_CUBE_MAP_NEGATIVE_Y,
            Self::PositiveZ => gl::TEXTURE_CUBE_MAP_POSITIVE_Z,
            Self::NegativeZ => gl::TEXTURE_CUBE_MAP_NEGATIVE_Z,
        }
    }

    /// Zero-based index `0..6`.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Constructs a [`CubeFace`] from an index `0..6`.
    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::PositiveX),
            1 => Some(Self::NegativeX),
            2 => Some(Self::PositiveY),
            3 => Some(Self::NegativeY),
            4 => Some(Self::PositiveZ),
            5 => Some(Self::NegativeZ),
            _ => None,
        }
    }

    /// Human-readable short name (`+X`, `-X`, `+Y`, `-Y`, `+Z`, `-Z`).
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::PositiveX => "+X",
            Self::NegativeX => "-X",
            Self::PositiveY => "+Y",
            Self::NegativeY => "-Y",
            Self::PositiveZ => "+Z",
            Self::NegativeZ => "-Z",
        }
    }

    /// Returns the orthonormal basis `(tangent_s, bitangent_t, normal_ma)` for this face
    /// matching OpenGL ES 2.0 Table 3.19:
    /// `dir(u, v) = normal_ma + (2u - 1) * tangent_s + (2v - 1) * bitangent_t`.
    pub const fn basis(self) -> ([f32; 3], [f32; 3], [f32; 3]) {
        match self {
            Self::PositiveX => ([0.0, 0.0, -1.0], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0]),
            Self::NegativeX => ([0.0, 0.0, 1.0], [0.0, -1.0, 0.0], [-1.0, 0.0, 0.0]),
            Self::PositiveY => ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]),
            Self::NegativeY => ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]),
            Self::PositiveZ => ([1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]),
            Self::NegativeZ => ([-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, -1.0]),
        }
    }

    /// Converts normalized face coordinates `(u, v)` in `[0, 1]^2` to a unit 3D direction vector.
    /// This is the exact inverse of [`project_direction_to_cube`].
    pub fn uv_to_direction(self, u: f32, v: f32) -> [f32; 3] {
        let sc = 2.0 * u - 1.0;
        let tc = 2.0 * v - 1.0;
        let (ts, tt, n) = self.basis();
        let dx = n[0] + sc * ts[0] + tc * tt[0];
        let dy = n[1] + sc * ts[1] + tc * tt[1];
        let dz = n[2] + sc * ts[2] + tc * tt[2];
        normalize3([dx, dy, dz])
    }

    /// Converts a texel center `(x, y)` on a face of resolution `size x size` into a unit direction.
    pub fn texel_to_direction(self, x: u32, y: u32, size: u32) -> [f32; 3] {
        if size == 0 {
            return self.basis().2;
        }
        let u = (x as f32 + 0.5) / size as f32;
        let v = (y as f32 + 0.5) / size as f32;
        self.uv_to_direction(u, v)
    }

    /// Computes the solid angle `dOmega` subtended by texel `(x, y)` on a `size x size` face.
    /// Useful for energy-conserving spherical harmonics and IBL convolution.
    pub fn texel_solid_angle(x: u32, y: u32, size: u32) -> f32 {
        if size == 0 {
            return 0.0;
        }
        let inv = 1.0 / size as f32;
        let u = 2.0 * (x as f32 + 0.5) * inv - 1.0;
        let v = 2.0 * (y as f32 + 0.5) * inv - 1.0;
        let x0 = u - inv;
        let y0 = v - inv;
        let x1 = u + inv;
        let y1 = v + inv;
        area_element(x0, y0) - area_element(x0, y1) - area_element(x1, y0) + area_element(x1, y1)
    }
}

/// Helper for exact cubemap texel solid angle (`atan2(x * y, sqrt(x^2 + y^2 + 1))`).
#[inline]
fn area_element(x: f32, y: f32) -> f32 {
    (x * y).atan2((x * x + y * y + 1.0).sqrt())
}

/// Edge of a cubemap face when crossing texel bounds during seamless filtering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CubeEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Result of projecting a 3D direction vector `(rx, ry, rz)` onto a cubemap face
/// per OpenGL ES 2.0 Section 3.7.5 (Table 3.19).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubeProjection {
    pub face: CubeFace,
    /// Horizontal texture coordinate `s` in `[0.0, 1.0]`.
    pub u: f32,
    /// Vertical texture coordinate `t` in `[0.0, 1.0]`.
    pub v: f32,
    /// Raw major-axis magnitude `|ma|` used for perspective division.
    pub major_axis_abs: f32,
}

/// Exact OpenGL ES 2.0 Table 3.19 major-axis direction-vector projection:
/// `(rx, ry, rz) -> (face, u, v)`.
///
/// Table 3.19:
/// - `+X` (`rx >= 0`, `|rx| >= |ry|`, `|rx| >= |rz|`): `sc = -rz`, `tc = -ry`, `ma = rx`
/// - `-X` (`rx < 0`,  `|rx| >= |ry|`, `|rx| >= |rz|`): `sc =  rz`, `tc = -ry`, `ma = -rx`
/// - `+Y` (`ry >= 0`, `|ry| > |rx|`,  `|ry| >= |rz|`): `sc =  rx`, `tc =  rz`, `ma = ry`
/// - `-Y` (`ry < 0`,  `|ry| > |rx|`,  `|ry| >= |rz|`): `sc =  rx`, `tc = -rz`, `ma = -ry`
/// - `+Z` (`rz >= 0`, `|rz| > |rx|`,  `|rz| > |ry|`):  `sc =  rx`, `tc = -ry`, `ma = rz`
/// - `-Z` (`rz < 0`,  `|rz| > |rx|`,  `|rz| > |ry|`):  `sc = -rx`, `tc = -ry`, `ma = -rz`
///
/// Then `u = 0.5 * (sc / |ma| + 1.0)` and `v = 0.5 * (tc / |ma| + 1.0)`.
pub fn project_direction_to_cube(rx: f32, ry: f32, rz: f32) -> CubeProjection {
    if !rx.is_finite() || !ry.is_finite() || !rz.is_finite() {
        return CubeProjection {
            face: CubeFace::PositiveZ,
            u: 0.5,
            v: 0.5,
            major_axis_abs: 0.0,
        };
    }

    let ax = rx.abs();
    let ay = ry.abs();
    let az = rz.abs();

    if ax == 0.0 && ay == 0.0 && az == 0.0 {
        return CubeProjection {
            face: CubeFace::PositiveZ,
            u: 0.5,
            v: 0.5,
            major_axis_abs: 0.0,
        };
    }

    let (face, sc, tc, ma) = if ax >= ay && ax >= az {
        if rx >= 0.0 {
            (CubeFace::PositiveX, -rz, -ry, ax)
        } else {
            (CubeFace::NegativeX, rz, -ry, ax)
        }
    } else if ay >= ax && ay >= az {
        if ry >= 0.0 {
            (CubeFace::PositiveY, rx, rz, ay)
        } else {
            (CubeFace::NegativeY, rx, -rz, ay)
        }
    } else if rz >= 0.0 {
        (CubeFace::PositiveZ, rx, -ry, az)
    } else {
        (CubeFace::NegativeZ, -rx, -ry, az)
    };

    let inv_ma = 1.0 / ma;
    let u = (0.5 * (sc * inv_ma + 1.0)).clamp(0.0, 1.0);
    let v = (0.5 * (tc * inv_ma + 1.0)).clamp(0.0, 1.0);

    CubeProjection {
        face,
        u,
        v,
        major_axis_abs: ma,
    }
}

/// Computes the analytical screen-space partial derivatives `(du/dx, dv/dx, du/dy, dv/dy)`
/// of the cubemap face projection given direction `dir` and its screen-space gradients
/// `ddir_dx` and `ddir_dy`.
pub fn project_direction_derivatives(
    dir: [f32; 3],
    ddir_dx: [f32; 3],
    ddir_dy: [f32; 3],
) -> (CubeProjection, [f32; 2], [f32; 2]) {
    let proj = project_direction_to_cube(dir[0], dir[1], dir[2]);
    if proj.major_axis_abs <= 1e-12 {
        return (proj, [0.0, 0.0], [0.0, 0.0]);
    }

    let (sc, tc, ma, dsc_dx, dtc_dx, dma_dx, dsc_dy, dtc_dy, dma_dy) = match proj.face {
        CubeFace::PositiveX => (
            -dir[2], -dir[1], dir[0],
            -ddir_dx[2], -ddir_dx[1], ddir_dx[0],
            -ddir_dy[2], -ddir_dy[1], ddir_dy[0],
        ),
        CubeFace::NegativeX => (
            dir[2], -dir[1], -dir[0],
            ddir_dx[2], -ddir_dx[1], -ddir_dx[0],
            ddir_dy[2], -ddir_dy[1], -ddir_dy[0],
        ),
        CubeFace::PositiveY => (
            dir[0], dir[2], dir[1],
            ddir_dx[0], ddir_dx[2], ddir_dx[1],
            ddir_dy[0], ddir_dy[2], ddir_dy[1],
        ),
        CubeFace::NegativeY => (
            dir[0], -dir[2], -dir[1],
            ddir_dx[0], -ddir_dx[2], -ddir_dx[1],
            ddir_dy[0], -ddir_dy[2], -ddir_dy[1],
        ),
        CubeFace::PositiveZ => (
            dir[0], -dir[1], dir[2],
            ddir_dx[0], -ddir_dx[1], ddir_dx[2],
            ddir_dy[0], -ddir_dy[1], ddir_dy[2],
        ),
        CubeFace::NegativeZ => (
            -dir[0], -dir[1], -dir[2],
            -ddir_dx[0], -ddir_dx[1], -ddir_dx[2],
            -ddir_dy[0], -ddir_dy[1], -ddir_dy[2],
        ),
    };

    let inv_ma2 = 0.5 / (ma * ma);
    let du_dx = (dsc_dx * ma - sc * dma_dx) * inv_ma2;
    let dv_dx = (dtc_dx * ma - tc * dma_dx) * inv_ma2;
    let du_dy = (dsc_dy * ma - sc * dma_dy) * inv_ma2;
    let dv_dy = (dtc_dy * ma - tc * dma_dy) * inv_ma2;

    (proj, [du_dx, dv_dx], [du_dy, dv_dy])
}

/// Computes the mipmap level-of-detail `lambda = log2(rho)` from face resolution and
/// screen-space UV derivatives per OpenGL ES 2.0 Section 3.7.7.
pub fn compute_cube_lod(face_size: u32, duv_dx: [f32; 2], duv_dy: [f32; 2], bias: f32) -> f32 {
    if face_size == 0 {
        return 0.0;
    }
    let s = face_size as f32;
    let dx2 = (duv_dx[0] * s).powi(2) + (duv_dx[1] * s).powi(2);
    let dy2 = (duv_dy[0] * s).powi(2) + (duv_dy[1] * s).powi(2);
    let rho_sq = dx2.max(dy2);
    if rho_sq <= 1e-20 || !rho_sq.is_finite() {
        return bias;
    }
    0.5 * rho_sq.log2() + bias
}

/// Pixel unpacking parameters matching `gl.pixelStorei` state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnpackParams {
    /// Row alignment in bytes: 1, 2, 4, or 8 (default 4 per OpenGL ES 2.0).
    pub alignment: u32,
    /// `UNPACK_FLIP_Y_WEBGL`.
    pub flip_y: bool,
    /// `UNPACK_PREMULTIPLY_ALPHA_WEBGL`.
    pub premultiply_alpha: bool,
}

impl Default for UnpackParams {
    fn default() -> Self {
        Self {
            alignment: 4,
            flip_y: false,
            premultiply_alpha: false,
        }
    }
}

/// Errors produced by cubemap operations, mapped cleanly to OpenGL ES 2.0 error codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CubeError {
    InvalidEnum(String),
    InvalidValue(String),
    InvalidOperation(String),
}

impl CubeError {
    /// Maps this error to its corresponding WebGL / GLES 2.0 `GLenum`.
    pub const fn gl_error(&self) -> GLenum {
        match self {
            Self::InvalidEnum(_) => gl::INVALID_ENUM,
            Self::InvalidValue(_) => gl::INVALID_VALUE,
            Self::InvalidOperation(_) => gl::INVALID_OPERATION,
        }
    }
}

impl std::fmt::Display for CubeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidEnum(m) => write!(f, "GL_INVALID_ENUM: {m}"),
            Self::InvalidValue(m) => write!(f, "GL_INVALID_VALUE: {m}"),
            Self::InvalidOperation(m) => write!(f, "GL_INVALID_OPERATION: {m}"),
        }
    }
}

impl std::error::Error for CubeError {}

/// Filter kernel used when generating cubemap mipmaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MipFilter {
    /// Standard 2x2 box average in encoded 8-bit space (fast, GLES 2.0 baseline).
    #[default]
    Box,
    /// Gamma-correct sRGB-to-linear 2x2 box average (higher visual quality).
    BoxLinearSrgb,
    /// Solid-angle weighted 2x2 downsample accounting for cubemap corner distortion.
    SolidAngleWeighted,
}

/// Single mipmap image stored on one face of a cubemap (canonical RGBA8 internal storage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CubeMipLevel {
    pub width: u32,
    pub height: u32,
    /// Declared WebGL internal format (`RGBA`, `RGB`, `LUMINANCE`, `LUMINANCE_ALPHA`, `ALPHA`).
    pub internal_format: GLenum,
    /// Canonical RGBA8 pixel buffer (`width * height * 4` bytes).
    pub rgba8: Vec<u8>,
}

impl CubeMipLevel {
    /// Creates a solid-color mip level.
    pub fn solid(width: u32, height: u32, internal_format: GLenum, rgba: [u8; 4]) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut data = Vec::with_capacity(count * 4);
        for _ in 0..count {
            data.extend_from_slice(&rgba);
        }
        Self {
            width,
            height,
            internal_format,
            rgba8: data,
        }
    }

    /// Fetches a single texel at `(x, y)` as normalized `[f32; 4]` in `[0.0, 1.0]`.
    #[inline]
    pub fn fetch_texel(&self, x: u32, y: u32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let idx = (cy * self.width as usize + cx) * 4;
        [
            self.rgba8[idx] as f32 / 255.0,
            self.rgba8[idx + 1] as f32 / 255.0,
            self.rgba8[idx + 2] as f32 / 255.0,
            self.rgba8[idx + 3] as f32 / 255.0,
        ]
    }

    /// Writes a normalized `[f32; 4]` texel at `(x, y)`.
    #[inline]
    pub fn set_texel(&mut self, x: u32, y: u32, color: [f32; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba8[idx] = float_to_u8(color[0]);
        self.rgba8[idx + 1] = float_to_u8(color[1]);
        self.rgba8[idx + 2] = float_to_u8(color[2]);
        self.rgba8[idx + 3] = float_to_u8(color[3]);
    }
}

/// Per-face mipmap pyramid storage for a cubemap.
#[derive(Debug, Clone, Default)]
pub struct CubeFaceStorage {
    /// Map from mip level (`0` = base) to uploaded image.
    pub levels: BTreeMap<u32, CubeMipLevel>,
}

impl CubeFaceStorage {
    /// Returns the base (level 0) mip image, if uploaded.
    pub fn base(&self) -> Option<&CubeMipLevel> {
        self.levels.get(&0)
    }

    /// Returns a mutable reference to the base (level 0) mip image, if uploaded.
    pub fn base_mut(&mut self) -> Option<&mut CubeMipLevel> {
        self.levels.get_mut(&0)
    }

    /// Returns the mip image at `level`, if uploaded.
    pub fn level(&self, level: u32) -> Option<&CubeMipLevel> {
        self.levels.get(&level)
    }

    /// Returns the number of uploaded mip levels on this face.
    pub fn num_levels(&self) -> usize {
        self.levels.len()
    }
}

/// Detailed diagnostic report returned by [`TextureCubeMap::completeness_report`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CubeCompletenessReport {
    pub is_complete: bool,
    pub base_size: u32,
    pub is_pot: bool,
    pub uses_mipmaps: bool,
    pub expected_mip_levels: u32,
    pub reason: Option<String>,
}

/// Complete WebGL 1.0 / OpenGL ES 2.0 `TEXTURE_CUBE_MAP` texture object.
#[derive(Debug, Clone)]
pub struct TextureCubeMap {
    /// Storage for all 6 cubemap faces (`+X`, `-X`, `+Y`, `-Y`, `+Z`, `-Z`).
    pub faces: [CubeFaceStorage; CUBE_FACE_COUNT],
    pub min_filter: GLenum,
    pub mag_filter: GLenum,
    pub wrap_s: GLenum,
    pub wrap_t: GLenum,
    /// When `true`, bilinear taps that cross a face boundary sample from the adjacent face.
    pub seamless_filtering: bool,
}

impl Default for TextureCubeMap {
    fn default() -> Self {
        Self {
            faces: std::array::from_fn(|_| CubeFaceStorage::default()),
            min_filter: gl::NEAREST_MIPMAP_LINEAR,
            mag_filter: gl::LINEAR,
            wrap_s: gl::CLAMP_TO_EDGE,
            wrap_t: gl::CLAMP_TO_EDGE,
            seamless_filtering: false,
        }
    }
}

impl TextureCubeMap {
    /// Creates a new empty cubemap with standard OpenGL ES 2.0 defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a cubemap where every face is initialized to a solid RGBA8 color at level 0.
    pub fn from_solid_faces(size: u32, colors: [[u8; 4]; CUBE_FACE_COUNT]) -> Result<Self, CubeError> {
        if size == 0 || size > MAX_CUBE_MAP_TEXTURE_SIZE {
            return Err(CubeError::InvalidValue(format!(
                "invalid cubemap size {size} (must be 1..={MAX_CUBE_MAP_TEXTURE_SIZE})"
            )));
        }
        let mut cube = Self::new();
        for (i, &rgba) in colors.iter().enumerate() {
            cube.faces[i]
                .levels
                .insert(0, CubeMipLevel::solid(size, size, gl::RGBA, rgba));
        }
        cube.min_filter = gl::LINEAR;
        cube.mag_filter = gl::LINEAR;
        Ok(cube)
    }

    /// Returns immutable storage for a given face.
    pub fn face(&self, face: CubeFace) -> &CubeFaceStorage {
        &self.faces[face.index()]
    }

    /// Returns mutable storage for a given face.
    pub fn face_mut(&mut self, face: CubeFace) -> &mut CubeFaceStorage {
        &mut self.faces[face.index()]
    }

    /// Sets a texture parameter (`texParameteri`) with OpenGL ES 2.0 validation.
    pub fn set_parameter(&mut self, pname: GLenum, param: GLenum) -> Result<(), CubeError> {
        match pname {
            gl::TEXTURE_MIN_FILTER => match param {
                gl::NEAREST
                | gl::LINEAR
                | gl::NEAREST_MIPMAP_NEAREST
                | gl::LINEAR_MIPMAP_NEAREST
                | gl::NEAREST_MIPMAP_LINEAR
                | gl::LINEAR_MIPMAP_LINEAR => {
                    self.min_filter = param;
                    Ok(())
                }
                _ => Err(CubeError::InvalidEnum(format!(
                    "invalid TEXTURE_MIN_FILTER 0x{param:04X}"
                ))),
            },
            gl::TEXTURE_MAG_FILTER => match param {
                gl::NEAREST | gl::LINEAR => {
                    self.mag_filter = param;
                    Ok(())
                }
                _ => Err(CubeError::InvalidEnum(format!(
                    "invalid TEXTURE_MAG_FILTER 0x{param:04X}"
                ))),
            },
            gl::TEXTURE_WRAP_S => match param {
                gl::REPEAT | gl::CLAMP_TO_EDGE | gl::MIRRORED_REPEAT => {
                    self.wrap_s = param;
                    Ok(())
                }
                _ => Err(CubeError::InvalidEnum(format!(
                    "invalid TEXTURE_WRAP_S 0x{param:04X}"
                ))),
            },
            gl::TEXTURE_WRAP_T => match param {
                gl::REPEAT | gl::CLAMP_TO_EDGE | gl::MIRRORED_REPEAT => {
                    self.wrap_t = param;
                    Ok(())
                }
                _ => Err(CubeError::InvalidEnum(format!(
                    "invalid TEXTURE_WRAP_T 0x{param:04X}"
                ))),
            },
            _ => Err(CubeError::InvalidEnum(format!(
                "invalid cubemap parameter 0x{pname:04X}"
            ))),
        }
    }

    /// Queries a texture parameter (`getTexParameter`).
    pub fn get_parameter(&self, pname: GLenum) -> Result<GLenum, CubeError> {
        match pname {
            gl::TEXTURE_MIN_FILTER => Ok(self.min_filter),
            gl::TEXTURE_MAG_FILTER => Ok(self.mag_filter),
            gl::TEXTURE_WRAP_S => Ok(self.wrap_s),
            gl::TEXTURE_WRAP_T => Ok(self.wrap_t),
            _ => Err(CubeError::InvalidEnum(format!(
                "invalid cubemap parameter 0x{pname:04X}"
            ))),
        }
    }

    /// Uploads a cubemap face image (`gl.texImage2D` with a `TEXTURE_CUBE_MAP_*` target).
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d(
        &mut self,
        target: GLenum,
        level: u32,
        internal_format: GLenum,
        width: u32,
        height: u32,
        format: GLenum,
        pixel_type: GLenum,
        pixels: Option<&[u8]>,
        unpack: UnpackParams,
    ) -> Result<(), CubeError> {
        let face = CubeFace::from_gl_target(target).ok_or_else(|| {
            CubeError::InvalidEnum(format!("target 0x{target:04X} is not a cubemap face"))
        })?;
        validate_format_and_type(internal_format, format, pixel_type)?;

        if level >= MAX_CUBE_MAP_MIP_LEVELS {
            return Err(CubeError::InvalidValue(format!(
                "mip level {level} exceeds maximum {MAX_CUBE_MAP_MIP_LEVELS}"
            )));
        }
        let max_dim = MAX_CUBE_MAP_TEXTURE_SIZE >> level;
        if width > max_dim || height > max_dim {
            return Err(CubeError::InvalidValue(format!(
                "dimensions {width}x{height} exceed max {max_dim} for level {level}"
            )));
        }
        // GLES 2.0 Section 3.7.1: cubemap face images must be square (width == height).
        if width != height {
            return Err(CubeError::InvalidValue(format!(
                "cubemap face must be square, got {width}x{height}"
            )));
        }
        validate_unpack_alignment(unpack.alignment)?;

        let rgba8 = unpack_pixels_to_rgba8(width, height, format, pixel_type, pixels, unpack)?;
        self.faces[face.index()].levels.insert(
            level,
            CubeMipLevel {
                width,
                height,
                internal_format,
                rgba8,
            },
        );
        Ok(())
    }

    /// Updates a sub-rectangle of an existing cubemap face mip level (`gl.texSubImage2D`).
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d(
        &mut self,
        target: GLenum,
        level: u32,
        xoffset: u32,
        yoffset: u32,
        width: u32,
        height: u32,
        format: GLenum,
        pixel_type: GLenum,
        pixels: &[u8],
        unpack: UnpackParams,
    ) -> Result<(), CubeError> {
        let face = CubeFace::from_gl_target(target).ok_or_else(|| {
            CubeError::InvalidEnum(format!("target 0x{target:04X} is not a cubemap face"))
        })?;
        validate_unpack_alignment(unpack.alignment)?;

        let existing = self.faces[face.index()]
            .levels
            .get_mut(&level)
            .ok_or_else(|| {
                CubeError::InvalidOperation(format!(
                    "face {} level {level} is not allocated",
                    face.short_name()
                ))
            })?;

        validate_format_and_type(existing.internal_format, format, pixel_type)?;

        if xoffset.saturating_add(width) > existing.width
            || yoffset.saturating_add(height) > existing.height
        {
            return Err(CubeError::InvalidValue(format!(
                "subimage ({xoffset},{yoffset})+{width}x{height} out of bounds {}x{}",
                existing.width, existing.height
            )));
        }

        if width == 0 || height == 0 {
            return Ok(());
        }

        let sub = unpack_pixels_to_rgba8(width, height, format, pixel_type, Some(pixels), unpack)?;
        let dst_w = existing.width as usize;
        for row in 0..height as usize {
            let src_start = row * width as usize * 4;
            let dst_start = ((yoffset as usize + row) * dst_w + xoffset as usize) * 4;
            existing.rgba8[dst_start..dst_start + width as usize * 4]
                .copy_from_slice(&sub[src_start..src_start + width as usize * 4]);
        }
        Ok(())
    }

    /// Copies a square region from an RGBA8 framebuffer into a cubemap face (`gl.copyTexImage2D`).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_image_2d(
        &mut self,
        target: GLenum,
        level: u32,
        internal_format: GLenum,
        fb_width: u32,
        fb_height: u32,
        fb_rgba8: &[u8],
        x: i32,
        y: i32,
        size: u32,
    ) -> Result<(), CubeError> {
        let face = CubeFace::from_gl_target(target).ok_or_else(|| {
            CubeError::InvalidEnum(format!("target 0x{target:04X} is not a cubemap face"))
        })?;
        validate_format_and_type(internal_format, internal_format, gl::UNSIGNED_BYTE)?;
        if level >= MAX_CUBE_MAP_MIP_LEVELS {
            return Err(CubeError::InvalidValue("mip level out of range".into()));
        }
        if size > (MAX_CUBE_MAP_TEXTURE_SIZE >> level) {
            return Err(CubeError::InvalidValue("cubemap size out of range".into()));
        }

        let mut rgba8 = vec![0u8; (size as usize) * (size as usize) * 4];
        copy_from_fb_region(
            fb_width,
            fb_height,
            fb_rgba8,
            x,
            y,
            size,
            size,
            internal_format,
            &mut rgba8,
            size,
            0,
            0,
        );
        self.faces[face.index()].levels.insert(
            level,
            CubeMipLevel {
                width: size,
                height: size,
                internal_format,
                rgba8,
            },
        );
        Ok(())
    }

    /// Copies a sub-rectangle from an RGBA8 framebuffer into an existing cubemap face (`gl.copyTexSubImage2D`).
    #[allow(clippy::too_many_arguments)]
    pub fn copy_tex_sub_image_2d(
        &mut self,
        target: GLenum,
        level: u32,
        xoffset: u32,
        yoffset: u32,
        fb_width: u32,
        fb_height: u32,
        fb_rgba8: &[u8],
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<(), CubeError> {
        let face = CubeFace::from_gl_target(target).ok_or_else(|| {
            CubeError::InvalidEnum(format!("target 0x{target:04X} is not a cubemap face"))
        })?;
        let existing = self.faces[face.index()]
            .levels
            .get_mut(&level)
            .ok_or_else(|| {
                CubeError::InvalidOperation("cubemap face level not allocated".into())
            })?;
        if xoffset.saturating_add(width) > existing.width
            || yoffset.saturating_add(height) > existing.height
        {
            return Err(CubeError::InvalidValue("copyTexSubImage2D out of bounds".into()));
        }
        let fmt = existing.internal_format;
        let dst_w = existing.width;
        copy_from_fb_region(
            fb_width,
            fb_height,
            fb_rgba8,
            x,
            y,
            width,
            height,
            fmt,
            &mut existing.rgba8,
            dst_w,
            xoffset,
            yoffset,
        );
        Ok(())
    }

    /// Returns `true` if the cubemap satisfies OpenGL ES 2.0 Section 3.7.10 & 3.8.2 completeness
    /// rules for its currently configured filtering and wrapping parameters.
    pub fn is_cube_complete(&self) -> bool {
        self.completeness_report().is_complete
    }

    /// Returns `true` if level 0 of all 6 faces is present, square, non-zero, and has matching
    /// dimensions and internal formats (cube-complete independent of mipmap completeness).
    pub fn is_base_cube_complete(&self) -> bool {
        let Some(first) = self.faces[0].base() else {
            return false;
        };
        if first.width == 0 || first.width != first.height {
            return false;
        }
        for face in &self.faces[1..] {
            let Some(base) = face.base() else {
                return false;
            };
            if base.width != first.width
                || base.height != first.height
                || base.internal_format != first.internal_format
            {
                return false;
            }
        }
        true
    }

    /// Performs full OpenGL ES 2.0 cubemap completeness validation and returns a detailed report.
    pub fn completeness_report(&self) -> CubeCompletenessReport {
        let uses_mipmaps = filter_uses_mipmaps(self.min_filter);

        let Some(first) = self.faces[0].base() else {
            return CubeCompletenessReport {
                is_complete: false,
                base_size: 0,
                is_pot: false,
                uses_mipmaps,
                expected_mip_levels: 0,
                reason: Some("face +X level 0 is missing".into()),
            };
        };

        if first.width == 0 || first.height == 0 {
            return CubeCompletenessReport {
                is_complete: false,
                base_size: 0,
                is_pot: false,
                uses_mipmaps,
                expected_mip_levels: 0,
                reason: Some("base level has zero dimensions".into()),
            };
        }

        if first.width != first.height {
            return CubeCompletenessReport {
                is_complete: false,
                base_size: first.width,
                is_pot: false,
                uses_mipmaps,
                expected_mip_levels: 0,
                reason: Some(format!(
                    "face +X is not square ({}x{})",
                    first.width, first.height
                )),
            };
        }

        let base_size = first.width;
        let is_pot = base_size.is_power_of_two();
        let expected_mip_levels = if is_pot {
            base_size.trailing_zeros() + 1
        } else {
            1
        };

        // Check all 6 faces at level 0.
        for face_enum in CubeFace::ALL {
            let Some(base) = self.faces[face_enum.index()].base() else {
                return CubeCompletenessReport {
                    is_complete: false,
                    base_size,
                    is_pot,
                    uses_mipmaps,
                    expected_mip_levels,
                    reason: Some(format!("face {} level 0 is missing", face_enum.short_name())),
                };
            };
            if base.width != base_size || base.height != base_size {
                return CubeCompletenessReport {
                    is_complete: false,
                    base_size,
                    is_pot,
                    uses_mipmaps,
                    expected_mip_levels,
                    reason: Some(format!(
                        "face {} size {}x{} does not match +X size {base_size}x{base_size}",
                        face_enum.short_name(),
                        base.width,
                        base.height
                    )),
                };
            }
            if base.internal_format != first.internal_format {
                return CubeCompletenessReport {
                    is_complete: false,
                    base_size,
                    is_pot,
                    uses_mipmaps,
                    expected_mip_levels,
                    reason: Some(format!(
                        "face {} internal format 0x{:04X} mismatches +X 0x{:04X}",
                        face_enum.short_name(),
                        base.internal_format,
                        first.internal_format
                    )),
                };
            }
        }

        // GLES 2.0 Section 3.8.2 NPOT texture restrictions.
        if !is_pot {
            if uses_mipmaps {
                return CubeCompletenessReport {
                    is_complete: false,
                    base_size,
                    is_pot,
                    uses_mipmaps,
                    expected_mip_levels,
                    reason: Some("NPOT cubemap cannot use mipmap minification filter".into()),
                };
            }
            if self.wrap_s != gl::CLAMP_TO_EDGE || self.wrap_t != gl::CLAMP_TO_EDGE {
                return CubeCompletenessReport {
                    is_complete: false,
                    base_size,
                    is_pot,
                    uses_mipmaps,
                    expected_mip_levels,
                    reason: Some("NPOT cubemap requires CLAMP_TO_EDGE wrap modes".into()),
                };
            }
        }

        // If minification uses mipmaps, verify full pyramid 0..=log2(base_size) on all 6 faces.
        if uses_mipmaps {
            for level in 1..expected_mip_levels {
                let expected_dim = (base_size >> level).max(1);
                for face_enum in CubeFace::ALL {
                    let Some(mip) = self.faces[face_enum.index()].level(level) else {
                        return CubeCompletenessReport {
                            is_complete: false,
                            base_size,
                            is_pot,
                            uses_mipmaps,
                            expected_mip_levels,
                            reason: Some(format!(
                                "face {} missing mip level {level}",
                                face_enum.short_name()
                            )),
                        };
                    };
                    if mip.width != expected_dim || mip.height != expected_dim {
                        return CubeCompletenessReport {
                            is_complete: false,
                            base_size,
                            is_pot,
                            uses_mipmaps,
                            expected_mip_levels,
                            reason: Some(format!(
                                "face {} mip level {level} has size {}x{}, expected {expected_dim}x{expected_dim}",
                                face_enum.short_name(),
                                mip.width,
                                mip.height
                            )),
                        };
                    }
                    if mip.internal_format != first.internal_format {
                        return CubeCompletenessReport {
                            is_complete: false,
                            base_size,
                            is_pot,
                            uses_mipmaps,
                            expected_mip_levels,
                            reason: Some(format!(
                                "face {} mip level {level} internal format mismatch",
                                face_enum.short_name()
                            )),
                        };
                    }
                }
            }
        }

        CubeCompletenessReport {
            is_complete: true,
            base_size,
            is_pot,
            uses_mipmaps,
            expected_mip_levels,
            reason: None,
        }
    }

    /// Generates mipmaps for all 6 faces down to 1x1 (`gl.generateMipmap(TEXTURE_CUBE_MAP)`).
    /// Fails with `INVALID_OPERATION` if the cubemap is not base-cube-complete or not power-of-two.
    pub fn generate_mipmap(&mut self) -> Result<(), CubeError> {
        self.generate_mipmap_with_filter(MipFilter::Box)
    }

    /// Generates mipmaps for all 6 faces using the specified filter kernel.
    pub fn generate_mipmap_with_filter(&mut self, filter: MipFilter) -> Result<(), CubeError> {
        if !self.is_base_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "generateMipmap requires all 6 cubemap faces to be square with matching size and format".into(),
            ));
        }
        let base_size = self.faces[0].base().map(|b| b.width).unwrap_or(0);
        if !base_size.is_power_of_two() {
            return Err(CubeError::InvalidOperation(format!(
                "generateMipmap requires power-of-two cubemap dimensions, got {base_size}x{base_size}"
            )));
        }

        let num_levels = base_size.trailing_zeros() + 1;
        for face_idx in 0..CUBE_FACE_COUNT {
            let base = match self.faces[face_idx].base().cloned() {
                Some(b) => b,
                None => continue,
            };
            self.faces[face_idx].levels.clear();
            self.faces[face_idx].levels.insert(0, base);

            for level in 1..num_levels {
                let prev = &self.faces[face_idx].levels[&(level - 1)];
                let next = downsample_mip_level(prev, filter);
                self.faces[face_idx].levels.insert(level, next);
            }
        }
        Ok(())
    }

    /// Returns the maximum valid mip level index (`0` if only base level is available).
    pub fn max_mip_level(&self) -> u32 {
        let Some(base) = self.faces[0].base() else {
            return 0;
        };
        if !base.width.is_power_of_two() {
            return 0;
        }
        base.width.trailing_zeros()
    }

    /// Samples the cubemap along 3D direction `(rx, ry, rz)` at base LOD (0.0).
    /// Returns opaque black `[0.0, 0.0, 0.0, 1.0]` if the cubemap is incomplete per GLES 2.0 §3.8.2.
    pub fn sample_cube(&self, rx: f32, ry: f32, rz: f32) -> [f32; 4] {
        self.sample_cube_lod(rx, ry, rz, 0.0)
    }

    /// Samples the cubemap along `(rx, ry, rz)` with an explicit mipmap `lod`.
    /// Supports all 6 OpenGL ES 2.0 minification filters and both magnification filters.
    pub fn sample_cube_lod(&self, rx: f32, ry: f32, rz: f32, lod: f32) -> [f32; 4] {
        if !self.is_cube_complete() {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let proj = project_direction_to_cube(rx, ry, rz);
        let lod = if lod.is_finite() { lod } else { 0.0 };

        // Magnification when lod <= 0.0 (GLES 2.0 §3.7.8).
        if lod <= 0.0 || !filter_uses_mipmaps(self.min_filter) {
            let filter = if lod <= 0.0 {
                self.mag_filter
            } else {
                self.min_filter
            };
            let linear = filter == gl::LINEAR;
            return self.sample_face_level(proj.face, 0, proj.u, proj.v, linear);
        }

        let max_level = self.max_mip_level();
        let clamped_lod = lod.clamp(0.0, max_level as f32);

        match self.min_filter {
            gl::NEAREST_MIPMAP_NEAREST => {
                let lvl = (clamped_lod + 0.5).floor().min(max_level as f32) as u32;
                self.sample_face_level(proj.face, lvl, proj.u, proj.v, false)
            }
            gl::LINEAR_MIPMAP_NEAREST => {
                let lvl = (clamped_lod + 0.5).floor().min(max_level as f32) as u32;
                self.sample_face_level(proj.face, lvl, proj.u, proj.v, true)
            }
            gl::NEAREST_MIPMAP_LINEAR => {
                let l0 = clamped_lod.floor() as u32;
                let l1 = (l0 + 1).min(max_level);
                let frac = clamped_lod - l0 as f32;
                let c0 = self.sample_face_level(proj.face, l0, proj.u, proj.v, false);
                let c1 = self.sample_face_level(proj.face, l1, proj.u, proj.v, false);
                lerp4(c0, c1, frac)
            }
            gl::LINEAR_MIPMAP_LINEAR => {
                let l0 = clamped_lod.floor() as u32;
                let l1 = (l0 + 1).min(max_level);
                let frac = clamped_lod - l0 as f32;
                let c0 = self.sample_face_level(proj.face, l0, proj.u, proj.v, true);
                let c1 = self.sample_face_level(proj.face, l1, proj.u, proj.v, true);
                lerp4(c0, c1, frac)
            }
            gl::NEAREST => self.sample_face_level(proj.face, 0, proj.u, proj.v, false),
            _ => self.sample_face_level(proj.face, 0, proj.u, proj.v, true),
        }
    }

    /// Samples the cubemap using screen-space direction derivatives (`dFdx(dir)`, `dFdy(dir)`)
    /// and optional LOD bias (matching GLSL ES `textureCube(sampler, dir, bias)`).
    pub fn sample_cube_grad(
        &self,
        dir: [f32; 3],
        ddir_dx: [f32; 3],
        ddir_dy: [f32; 3],
        bias: f32,
    ) -> [f32; 4] {
        if !self.is_cube_complete() {
            return [0.0, 0.0, 0.0, 1.0];
        }
        let base_size = self.faces[0].base().map(|b| b.width).unwrap_or(0);
        let (_proj, duv_dx, duv_dy) = project_direction_derivatives(dir, ddir_dx, ddir_dy);
        let lod = compute_cube_lod(base_size, duv_dx, duv_dy, bias);
        self.sample_cube_lod(dir[0], dir[1], dir[2], lod)
    }

    /// Samples a specific face and mip level at `(u, v)` with nearest or bilinear filtering
    /// (seamless cross-face filtering when `self.seamless_filtering` is enabled).
    pub fn sample_face_level(
        &self,
        face: CubeFace,
        level: u32,
        u: f32,
        v: f32,
        linear: bool,
    ) -> [f32; 4] {
        let Some(mip) = self.faces[face.index()].level(level) else {
            return [0.0, 0.0, 0.0, 1.0];
        };
        let size = mip.width;
        if size == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }

        let su = wrap_cube_coord(u, self.wrap_s);
        let sv = wrap_cube_coord(v, self.wrap_t);

        if !linear {
            let px = ((su * size as f32).floor() as i32).clamp(0, size as i32 - 1) as u32;
            let py = ((sv * size as f32).floor() as i32).clamp(0, size as i32 - 1) as u32;
            return mip.fetch_texel(px, py);
        }

        let fx = su * size as f32 - 0.5;
        let fy = sv * size as f32 - 0.5;
        let x0 = fx.floor() as i32;
        let y0 = fy.floor() as i32;
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        if self.seamless_filtering {
            let c00 = self.fetch_seamless_texel(face, level, x0, y0, size as i32);
            let c10 = self.fetch_seamless_texel(face, level, x0 + 1, y0, size as i32);
            let c01 = self.fetch_seamless_texel(face, level, x0, y0 + 1, size as i32);
            let c11 = self.fetch_seamless_texel(face, level, x0 + 1, y0 + 1, size as i32);
            bilerp4(c00, c10, c01, c11, tx, ty)
        } else {
            let ix0 = wrap_texel_index(x0, size as i32, self.wrap_s);
            let ix1 = wrap_texel_index(x0 + 1, size as i32, self.wrap_s);
            let iy0 = wrap_texel_index(y0, size as i32, self.wrap_t);
            let iy1 = wrap_texel_index(y0 + 1, size as i32, self.wrap_t);

            let c00 = mip.fetch_texel(ix0, iy0);
            let c10 = mip.fetch_texel(ix1, iy0);
            let c01 = mip.fetch_texel(ix0, iy1);
            let c11 = mip.fetch_texel(ix1, iy1);
            bilerp4(c00, c10, c01, c11, tx, ty)
        }
    }

    /// Fetches a texel `(x, y)` on `face` at `level`, seamlessly crossing onto the adjacent face
    /// when `x` or `y` falls outside `0..size` (and averaging the 3 adjacent corner texels when
    /// both `x` and `y` fall outside `0..size`).
    fn fetch_seamless_texel(
        &self,
        face: CubeFace,
        level: u32,
        x: i32,
        y: i32,
        size: i32,
    ) -> [f32; 4] {
        let x_out = x < 0 || x >= size;
        let y_out = y < 0 || y >= size;

        if !x_out && !y_out {
            return self.faces[face.index()]
                .level(level)
                .map(|m| m.fetch_texel(x as u32, y as u32))
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        }

        if x_out && y_out {
            // Cube corner: average the 3 meeting face corner texels for C0 continuity.
            let cx = x.clamp(0, size - 1);
            let cy = y.clamp(0, size - 1);
            let t_self = self.faces[face.index()]
                .level(level)
                .map(|m| m.fetch_texel(cx as u32, cy as u32))
                .unwrap_or([0.0, 0.0, 0.0, 1.0]);
            let (fx, ax, ay) = remap_seamless_edge(face, x, cy, size);
            let t_x = self.faces[fx.index()]
                .level(level)
                .map(|m| m.fetch_texel(ax, ay))
                .unwrap_or(t_self);
            let (fy, bx, by) = remap_seamless_edge(face, cx, y, size);
            let t_y = self.faces[fy.index()]
                .level(level)
                .map(|m| m.fetch_texel(bx, by))
                .unwrap_or(t_self);
            return [
                (t_self[0] + t_x[0] + t_y[0]) / 3.0,
                (t_self[1] + t_x[1] + t_y[1]) / 3.0,
                (t_self[2] + t_x[2] + t_y[2]) / 3.0,
                (t_self[3] + t_x[3] + t_y[3]) / 3.0,
            ];
        }

        let (adj_face, ax, ay) = remap_seamless_edge(face, x, y, size);
        self.faces[adj_face.index()]
            .level(level)
            .map(|m| m.fetch_texel(ax, ay))
            .unwrap_or([0.0, 0.0, 0.0, 1.0])
    }

    /// Convolves this cubemap into a diffuse irradiance cubemap of resolution `out_size x out_size`
    /// by cosine-weighted hemisphere integration across all 6 faces.
    pub fn convolve_diffuse_irradiance(&self, out_size: u32, sample_steps: u32) -> Result<Self, CubeError> {
        if !self.is_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "cannot convolve an incomplete cubemap".into(),
            ));
        }
        if out_size == 0 || out_size > MAX_CUBE_MAP_TEXTURE_SIZE {
            return Err(CubeError::InvalidValue("invalid irradiance output size".into()));
        }
        let steps = sample_steps.max(4);
        let mut out = Self::new();
        out.min_filter = gl::LINEAR;
        out.mag_filter = gl::LINEAR;
        out.seamless_filtering = true;

        let d_phi = 2.0 * PI / (steps * 2) as f32;
        let d_theta = (0.5 * PI) / steps as f32;

        for face in CubeFace::ALL {
            let mut mip = CubeMipLevel::solid(out_size, out_size, gl::RGBA, [0, 0, 0, 255]);
            for y in 0..out_size {
                for x in 0..out_size {
                    let normal = face.texel_to_direction(x, y, out_size);
                    let (right, up) = build_tangent_frame(normal);

                    let mut accum = [0.0f32; 3];
                    let mut weight_sum = 0.0f32;

                    for ti in 0..steps {
                        let theta = (ti as f32 + 0.5) * d_theta;
                        let sin_t = theta.sin();
                        let cos_t = theta.cos();
                        let w = cos_t * sin_t;

                        for pi in 0..(steps * 2) {
                            let phi = (pi as f32 + 0.5) * d_phi;
                            let sx = sin_t * phi.cos();
                            let sy = sin_t * phi.sin();
                            let sz = cos_t;

                            let sample_dir = [
                                sx * right[0] + sy * up[0] + sz * normal[0],
                                sx * right[1] + sy * up[1] + sz * normal[1],
                                sx * right[2] + sy * up[2] + sz * normal[2],
                            ];
                            let c = self.sample_cube(sample_dir[0], sample_dir[1], sample_dir[2]);
                            accum[0] += c[0] * w;
                            accum[1] += c[1] * w;
                            accum[2] += c[2] * w;
                            weight_sum += w;
                        }
                    }

                    let inv = if weight_sum > 0.0 { 1.0 / weight_sum } else { 0.0 };
                    mip.set_texel(x, y, [accum[0] * inv, accum[1] * inv, accum[2] * inv, 1.0]);
                }
            }
            out.faces[face.index()].levels.insert(0, mip);
        }
        Ok(out)
    }

    /// Exports level 0 of all 6 faces into a horizontal-cross RGBA8 atlas (`4*S x 3*S`):
    /// ```text
    ///       [+Y]
    /// [-X]  [+Z]  [+X]  [-Z]
    ///       [-Y]
    /// ```
    pub fn export_horizontal_cross_atlas(&self) -> Result<(u32, u32, Vec<u8>), CubeError> {
        if !self.is_base_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "cubemap must be base-cube-complete to export atlas".into(),
            ));
        }
        let s = self.faces[0].base().unwrap().width;
        let aw = s * 4;
        let ah = s * 3;
        let mut atlas = vec![0u8; (aw as usize) * (ah as usize) * 4];

        let placements = [
            (CubeFace::PositiveY, s, 0),
            (CubeFace::NegativeX, 0, s),
            (CubeFace::PositiveZ, s, s),
            (CubeFace::PositiveX, s * 2, s),
            (CubeFace::NegativeZ, s * 3, s),
            (CubeFace::NegativeY, s, s * 2),
        ];

        for (face, ox, oy) in placements {
            let src = &self.faces[face.index()].base().unwrap().rgba8;
            for row in 0..s as usize {
                let src_start = row * s as usize * 4;
                let dst_start = ((oy as usize + row) * aw as usize + ox as usize) * 4;
                atlas[dst_start..dst_start + s as usize * 4]
                    .copy_from_slice(&src[src_start..src_start + s as usize * 4]);
            }
        }
        Ok((aw, ah, atlas))
    }

    /// Imports a cubemap from a horizontal-cross RGBA8 atlas of dimensions `(4*S, 3*S)`.
    pub fn import_horizontal_cross_atlas(
        atlas_width: u32,
        atlas_height: u32,
        rgba8: &[u8],
    ) -> Result<Self, CubeError> {
        if atlas_width == 0
            || atlas_height == 0
            || !atlas_width.is_multiple_of(4)
            || !atlas_height.is_multiple_of(3)
            || atlas_width / 4 != atlas_height / 3
        {
            return Err(CubeError::InvalidValue(format!(
                "horizontal cross atlas must have 4:3 square tile ratio, got {atlas_width}x{atlas_height}"
            )));
        }
        let expected_bytes = (atlas_width as usize)
            .saturating_mul(atlas_height as usize)
            .saturating_mul(4);
        if rgba8.len() < expected_bytes {
            return Err(CubeError::InvalidValue("atlas pixel buffer too small".into()));
        }

        let s = atlas_width / 4;
        let mut cube = Self::new();
        cube.min_filter = gl::LINEAR;
        cube.mag_filter = gl::LINEAR;

        let placements = [
            (CubeFace::PositiveY, s, 0),
            (CubeFace::NegativeX, 0, s),
            (CubeFace::PositiveZ, s, s),
            (CubeFace::PositiveX, s * 2, s),
            (CubeFace::NegativeZ, s * 3, s),
            (CubeFace::NegativeY, s, s * 2),
        ];

        for (face, ox, oy) in placements {
            let mut face_buf = vec![0u8; (s as usize) * (s as usize) * 4];
            for row in 0..s as usize {
                let src_start = ((oy as usize + row) * atlas_width as usize + ox as usize) * 4;
                let dst_start = row * s as usize * 4;
                face_buf[dst_start..dst_start + s as usize * 4]
                    .copy_from_slice(&rgba8[src_start..src_start + s as usize * 4]);
            }
            cube.faces[face.index()].levels.insert(
                0,
                CubeMipLevel {
                    width: s,
                    height: s,
                    internal_format: gl::RGBA,
                    rgba8: face_buf,
                },
            );
        }
        Ok(cube)
    }
}

/// Remaps an out-of-bounds single-axis texel coordinate `(x, y)` on `face` to its exact
/// adjacent face and texel `(adj_face, ax, ay)` by projecting the 3D point just past the edge.
///
/// Using the canonical OpenGL ES 2.0 basis guarantees exact geometric consistency across all
/// 24 directed face-edge transitions without ad-hoc sign tables that could drift.
pub fn remap_seamless_edge(face: CubeFace, x: i32, y: i32, size: i32) -> (CubeFace, u32, u32) {
    if size <= 0 {
        return (face, 0, 0);
    }
    let last = size - 1;
    let cx = x.clamp(0, last);
    let cy = y.clamp(0, last);

    // Express the out-of-bounds texel center in [-1, 1] face space, slightly past the +/-1 edge.
    let inv = 1.0 / size as f32;
    let sc = 2.0 * (x as f32 + 0.5) * inv - 1.0;
    let tc = 2.0 * (y as f32 + 0.5) * inv - 1.0;

    let (ts, tt, n) = face.basis();
    let dir = [
        n[0] + sc * ts[0] + tc * tt[0],
        n[1] + sc * ts[1] + tc * tt[1],
        n[2] + sc * ts[2] + tc * tt[2],
    ];
    let proj = project_direction_to_cube(dir[0], dir[1], dir[2]);
    if proj.face == face {
        return (face, cx as u32, cy as u32);
    }
    let ax = ((proj.u * size as f32).floor() as i32).clamp(0, last) as u32;
    let ay = ((proj.v * size as f32).floor() as i32).clamp(0, last) as u32;
    (proj.face, ax, ay)
}

/// Returns the adjacent face when crossing a specific [`CubeEdge`] of `face`.
pub fn adjacent_face(face: CubeFace, edge: CubeEdge) -> CubeFace {
    let (x, y) = match edge {
        CubeEdge::Left => (-1, 4),
        CubeEdge::Right => (8, 4),
        CubeEdge::Top => (4, -1),
        CubeEdge::Bottom => (4, 8),
    };
    remap_seamless_edge(face, x, y, 8).0
}

/// Registry managing `TEXTURE_CUBE_MAP` objects and per-texture-unit bindings.
#[derive(Debug, Clone)]
pub struct CubeMapManager {
    next_id: u32,
    textures: BTreeMap<CubeMapId, TextureCubeMap>,
    unit_bindings: Vec<Option<CubeMapId>>,
    active_unit: usize,
}

impl CubeMapManager {
    /// Creates a new cubemap manager supporting `num_texture_units` texture units.
    pub fn new(num_texture_units: usize) -> Self {
        let units = num_texture_units.max(8);
        Self {
            next_id: 1,
            textures: BTreeMap::new(),
            unit_bindings: vec![None; units],
            active_unit: 0,
        }
    }

    /// Allocates a new cubemap texture object.
    pub fn create_cubemap(&mut self) -> CubeMapId {
        let id = CubeMapId(self.next_id);
        self.next_id += 1;
        self.textures.insert(id, TextureCubeMap::new());
        id
    }

    /// Deletes a cubemap and unbinds it from any texture units.
    pub fn delete_cubemap(&mut self, id: CubeMapId) -> bool {
        for slot in &mut self.unit_bindings {
            if *slot == Some(id) {
                *slot = None;
            }
        }
        self.textures.remove(&id).is_some()
    }

    /// Selects the active texture unit (`gl.activeTexture(TEXTURE0 + unit)`).
    pub fn active_texture(&mut self, unit_enum: GLenum) -> Result<(), CubeError> {
        if unit_enum < gl::TEXTURE0 {
            return Err(CubeError::InvalidEnum("activeTexture below TEXTURE0".into()));
        }
        let idx = (unit_enum - gl::TEXTURE0) as usize;
        if idx >= self.unit_bindings.len() {
            return Err(CubeError::InvalidEnum(format!(
                "texture unit {idx} exceeds max {}",
                self.unit_bindings.len()
            )));
        }
        self.active_unit = idx;
        Ok(())
    }

    /// Binds a cubemap to the active texture unit (`gl.bindTexture(TEXTURE_CUBE_MAP, id)`).
    pub fn bind_cubemap(&mut self, id: Option<CubeMapId>) -> Result<(), CubeError> {
        if let Some(cid) = id
            && !self.textures.contains_key(&cid)
        {
            return Err(CubeError::InvalidOperation(format!(
                "cubemap {cid:?} does not exist"
            )));
        }
        self.unit_bindings[self.active_unit] = id;
        Ok(())
    }

    /// Returns the cubemap currently bound to the active texture unit.
    pub fn bound(&self) -> Option<&TextureCubeMap> {
        let id = self.unit_bindings[self.active_unit]?;
        self.textures.get(&id)
    }

    /// Returns a mutable reference to the cubemap bound to the active texture unit.
    pub fn bound_mut(&mut self) -> Option<&mut TextureCubeMap> {
        let id = self.unit_bindings[self.active_unit]?;
        self.textures.get_mut(&id)
    }

    /// Returns the cubemap bound to a specific texture unit index `0..N`.
    pub fn bound_at_unit(&self, unit: usize) -> Option<&TextureCubeMap> {
        let id = (*self.unit_bindings.get(unit)?)?;
        self.textures.get(&id)
    }

    /// Looks up a cubemap directly by ID.
    pub fn get(&self, id: CubeMapId) -> Option<&TextureCubeMap> {
        self.textures.get(&id)
    }

    /// Mutable lookup by ID.
    pub fn get_mut(&mut self, id: CubeMapId) -> Option<&mut TextureCubeMap> {
        self.textures.get_mut(&id)
    }

    /// Samples the cubemap bound to texture unit `unit` along `(rx, ry, rz)`.
    /// Returns `[0.0, 0.0, 0.0, 1.0]` if no cubemap is bound or if incomplete.
    pub fn sample_unit(&self, unit: usize, rx: f32, ry: f32, rz: f32) -> [f32; 4] {
        match self.bound_at_unit(unit) {
            Some(cube) => cube.sample_cube(rx, ry, rz),
            None => [0.0, 0.0, 0.0, 1.0],
        }
    }

    /// Returns total number of live cubemap textures.
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    /// Returns `true` if no cubemaps are allocated.
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Internal helpers (pixel unpacking, mipmap downsampling, math)
// ---------------------------------------------------------------------------

fn filter_uses_mipmaps(filter: GLenum) -> bool {
    matches!(
        filter,
        gl::NEAREST_MIPMAP_NEAREST
            | gl::LINEAR_MIPMAP_NEAREST
            | gl::NEAREST_MIPMAP_LINEAR
            | gl::LINEAR_MIPMAP_LINEAR
    )
}

fn validate_unpack_alignment(alignment: u32) -> Result<(), CubeError> {
    if matches!(alignment, 1 | 2 | 4 | 8) {
        Ok(())
    } else {
        Err(CubeError::InvalidValue(format!(
            "UNPACK_ALIGNMENT must be 1, 2, 4, or 8, got {alignment}"
        )))
    }
}

fn validate_format_and_type(
    internal_format: GLenum,
    format: GLenum,
    pixel_type: GLenum,
) -> Result<(), CubeError> {
    if !matches!(
        internal_format,
        gl::RGBA | gl::RGB | gl::ALPHA | gl::LUMINANCE | gl::LUMINANCE_ALPHA
    ) {
        return Err(CubeError::InvalidEnum(format!(
            "unsupported internal format 0x{internal_format:04X}"
        )));
    }
    if internal_format != format {
        return Err(CubeError::InvalidOperation(format!(
            "internal format 0x{internal_format:04X} must match format 0x{format:04X} in WebGL 1.0"
        )));
    }
    match pixel_type {
        gl::UNSIGNED_BYTE => Ok(()),
        gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 => {
            if format == gl::RGBA {
                Ok(())
            } else {
                Err(CubeError::InvalidOperation(
                    "UNSIGNED_SHORT_4_4_4_4 / 5_5_5_1 requires RGBA format".into(),
                ))
            }
        }
        gl::UNSIGNED_SHORT_5_6_5 => {
            if format == gl::RGB {
                Ok(())
            } else {
                Err(CubeError::InvalidOperation(
                    "UNSIGNED_SHORT_5_6_5 requires RGB format".into(),
                ))
            }
        }
        _ => Err(CubeError::InvalidEnum(format!(
            "unsupported pixel type 0x{pixel_type:04X}"
        ))),
    }
}

fn bytes_per_pixel(format: GLenum, pixel_type: GLenum) -> usize {
    match pixel_type {
        gl::UNSIGNED_SHORT_4_4_4_4 | gl::UNSIGNED_SHORT_5_5_5_1 | gl::UNSIGNED_SHORT_5_6_5 => 2,
        _ => match format {
            gl::RGBA => 4,
            gl::RGB => 3,
            gl::LUMINANCE_ALPHA => 2,
            gl::ALPHA | gl::LUMINANCE => 1,
            _ => 4,
        },
    }
}

fn unpack_pixels_to_rgba8(
    width: u32,
    height: u32,
    format: GLenum,
    pixel_type: GLenum,
    pixels: Option<&[u8]>,
    unpack: UnpackParams,
) -> Result<Vec<u8>, CubeError> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    let Some(src) = pixels else {
        return Ok(out);
    };
    if w == 0 || h == 0 {
        return Ok(out);
    }

    let bpp = bytes_per_pixel(format, pixel_type);
    let align = unpack.alignment as usize;
    let unaligned_row = w * bpp;
    let row_stride = unaligned_row.div_ceil(align) * align;
    let min_required = if h == 1 {
        unaligned_row
    } else {
        (h - 1) * row_stride + unaligned_row
    };
    if src.len() < min_required {
        return Err(CubeError::InvalidOperation(format!(
            "pixel buffer too small: got {} bytes, need at least {min_required}",
            src.len()
        )));
    }

    for y in 0..h {
        let src_y = if unpack.flip_y { h - 1 - y } else { y };
        let row_base = src_y * row_stride;
        for x in 0..w {
            let si = row_base + x * bpp;
            let (mut r, mut g, mut b, a) = unpack_single_pixel(src, si, format, pixel_type);
            if unpack.premultiply_alpha && a < 255 {
                r = ((r as u16 * a as u16 + 127) / 255) as u8;
                g = ((g as u16 * a as u16 + 127) / 255) as u8;
                b = ((b as u16 * a as u16 + 127) / 255) as u8;
            }
            let di = (y * w + x) * 4;
            out[di] = r;
            out[di + 1] = g;
            out[di + 2] = b;
            out[di + 3] = a;
        }
    }
    Ok(out)
}

#[inline]
fn unpack_single_pixel(src: &[u8], si: usize, format: GLenum, pixel_type: GLenum) -> (u8, u8, u8, u8) {
    match pixel_type {
        gl::UNSIGNED_SHORT_5_6_5 => {
            let v = u16::from_le_bytes([src[si], src[si + 1]]);
            let r5 = ((v >> 11) & 0x1F) as u8;
            let g6 = ((v >> 5) & 0x3F) as u8;
            let b5 = (v & 0x1F) as u8;
            (
                (r5 << 3) | (r5 >> 2),
                (g6 << 2) | (g6 >> 4),
                (b5 << 3) | (b5 >> 2),
                255,
            )
        }
        gl::UNSIGNED_SHORT_4_4_4_4 => {
            let v = u16::from_le_bytes([src[si], src[si + 1]]);
            let r4 = ((v >> 12) & 0xF) as u8;
            let g4 = ((v >> 8) & 0xF) as u8;
            let b4 = ((v >> 4) & 0xF) as u8;
            let a4 = (v & 0xF) as u8;
            ((r4 << 4) | r4, (g4 << 4) | g4, (b4 << 4) | b4, (a4 << 4) | a4)
        }
        gl::UNSIGNED_SHORT_5_5_5_1 => {
            let v = u16::from_le_bytes([src[si], src[si + 1]]);
            let r5 = ((v >> 11) & 0x1F) as u8;
            let g5 = ((v >> 6) & 0x1F) as u8;
            let b5 = ((v >> 1) & 0x1F) as u8;
            let a1 = if (v & 1) != 0 { 255 } else { 0 };
            (
                (r5 << 3) | (r5 >> 2),
                (g5 << 3) | (g5 >> 2),
                (b5 << 3) | (b5 >> 2),
                a1,
            )
        }
        _ => match format {
            gl::RGBA => (src[si], src[si + 1], src[si + 2], src[si + 3]),
            gl::RGB => (src[si], src[si + 1], src[si + 2], 255),
            gl::LUMINANCE_ALPHA => (src[si], src[si], src[si], src[si + 1]),
            gl::LUMINANCE => (src[si], src[si], src[si], 255),
            gl::ALPHA => (0, 0, 0, src[si]),
            _ => (0, 0, 0, 255),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn copy_from_fb_region(
    fb_width: u32,
    fb_height: u32,
    fb_rgba8: &[u8],
    src_x: i32,
    src_y: i32,
    width: u32,
    height: u32,
    internal_format: GLenum,
    dst: &mut [u8],
    dst_stride_pixels: u32,
    dst_x: u32,
    dst_y: u32,
) {
    for row in 0..height as i32 {
        let fy = src_y + row;
        for col in 0..width as i32 {
            let fx = src_x + col;
            let (r, g, b, a) = if fx >= 0
                && fy >= 0
                && (fx as u32) < fb_width
                && (fy as u32) < fb_height
            {
                let si = (fy as usize * fb_width as usize + fx as usize) * 4;
                if si + 3 < fb_rgba8.len() {
                    (fb_rgba8[si], fb_rgba8[si + 1], fb_rgba8[si + 2], fb_rgba8[si + 3])
                } else {
                    (0, 0, 0, 0)
                }
            } else {
                (0, 0, 0, 0)
            };

            let (or, og, ob, oa) = match internal_format {
                gl::RGB => (r, g, b, 255),
                gl::LUMINANCE => (r, r, r, 255),
                gl::LUMINANCE_ALPHA => (r, r, r, a),
                gl::ALPHA => (0, 0, 0, a),
                _ => (r, g, b, a),
            };
            let di = ((dst_y as usize + row as usize) * dst_stride_pixels as usize
                + (dst_x as usize + col as usize))
                * 4;
            dst[di] = or;
            dst[di + 1] = og;
            dst[di + 2] = ob;
            dst[di + 3] = oa;
        }
    }
}

fn downsample_mip_level(prev: &CubeMipLevel, filter: MipFilter) -> CubeMipLevel {
    let nw = (prev.width / 2).max(1);
    let nh = (prev.height / 2).max(1);
    let mut next = vec![0u8; (nw as usize) * (nh as usize) * 4];

    for y in 0..nh {
        for x in 0..nw {
            let x0 = (x * 2).min(prev.width - 1);
            let x1 = (x * 2 + 1).min(prev.width - 1);
            let y0 = (y * 2).min(prev.height - 1);
            let y1 = (y * 2 + 1).min(prev.height - 1);
            let coords = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)];
            let di = (y as usize * nw as usize + x as usize) * 4;

            match filter {
                MipFilter::Box => {
                    for c in 0..4 {
                        let sum: u32 = coords
                            .iter()
                            .map(|&(sx, sy)| {
                                let idx = (sy as usize * prev.width as usize + sx as usize) * 4 + c;
                                prev.rgba8[idx] as u32
                            })
                            .sum();
                        next[di + c] = ((sum + 2) / 4) as u8;
                    }
                }
                MipFilter::BoxLinearSrgb => {
                    let mut rgb = [0.0f32; 3];
                    let mut a_sum = 0.0f32;
                    for &(sx, sy) in &coords {
                        let t = prev.fetch_texel(sx, sy);
                        rgb[0] += srgb_to_linear(t[0]);
                        rgb[1] += srgb_to_linear(t[1]);
                        rgb[2] += srgb_to_linear(t[2]);
                        a_sum += t[3];
                    }
                    next[di] = float_to_u8(linear_to_srgb(rgb[0] * 0.25));
                    next[di + 1] = float_to_u8(linear_to_srgb(rgb[1] * 0.25));
                    next[di + 2] = float_to_u8(linear_to_srgb(rgb[2] * 0.25));
                    next[di + 3] = float_to_u8(a_sum * 0.25);
                }
                MipFilter::SolidAngleWeighted => {
                    let mut acc = [0.0f32; 4];
                    let mut w_sum = 0.0f32;
                    for &(sx, sy) in &coords {
                        let w = CubeFace::texel_solid_angle(sx, sy, prev.width).max(1e-8);
                        let t = prev.fetch_texel(sx, sy);
                        for c in 0..4 {
                            acc[c] += t[c] * w;
                        }
                        w_sum += w;
                    }
                    let inv = 1.0 / w_sum;
                    for c in 0..4 {
                        next[di + c] = float_to_u8(acc[c] * inv);
                    }
                }
            }
        }
    }

    CubeMipLevel {
        width: nw,
        height: nh,
        internal_format: prev.internal_format,
        rgba8: next,
    }
}

#[inline]
fn wrap_cube_coord(t: f32, mode: GLenum) -> f32 {
    match mode {
        gl::CLAMP_TO_EDGE => t.clamp(0.0, 1.0),
        gl::MIRRORED_REPEAT => {
            let f = t.floor() as i32;
            let frac = t - f as f32;
            if f.rem_euclid(2) == 1 {
                1.0 - frac
            } else {
                frac
            }
        }
        _ => t - t.floor(),
    }
}

#[inline]
fn wrap_texel_index(i: i32, dim: i32, mode: GLenum) -> u32 {
    if dim <= 1 {
        return 0;
    }
    match mode {
        gl::CLAMP_TO_EDGE => i.clamp(0, dim - 1) as u32,
        gl::MIRRORED_REPEAT => {
            let period = dim * 2;
            let m = i.rem_euclid(period);
            if m < dim {
                m as u32
            } else {
                (period - 1 - m) as u32
            }
        }
        _ => i.rem_euclid(dim) as u32,
    }
}

#[inline]
fn lerp4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let it = 1.0 - t;
    [
        a[0] * it + b[0] * t,
        a[1] * it + b[1] * t,
        a[2] * it + b[2] * t,
        a[3] * it + b[3] * t,
    ]
}

#[inline]
fn bilerp4(c00: [f32; 4], c10: [f32; 4], c01: [f32; 4], c11: [f32; 4], tx: f32, ty: f32) -> [f32; 4] {
    let top = lerp4(c00, c10, tx);
    let bot = lerp4(c01, c11, tx);
    lerp4(top, bot, ty)
}

#[inline]
fn float_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-12 {
        [0.0, 0.0, 1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

#[inline]
fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn build_tangent_frame(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let up_hint = if n[1].abs() < 0.999 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let right = normalize3(cross3(up_hint, n));
    let up = cross3(n, right);
    (right, up)
}

/// 9-band (L0, L1, L2) RGB Spherical Harmonics coefficients for fast diffuse IBL.
/// Band ordering matches standard WebGL/Three.js/glTF SH9 layout:
/// `0: Y00`, `1: Y1,-1`, `2: Y1,0`, `3: Y1,1`, `4: Y2,-2`, `5: Y2,-1`, `6: Y2,0`, `7: Y2,1`, `8: Y2,2`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphericalHarmonicsL2 {
    pub coeffs: [[f32; 3]; 9],
}

impl Default for SphericalHarmonicsL2 {
    fn default() -> Self {
        Self {
            coeffs: [[0.0; 3]; 9],
        }
    }
}

impl SphericalHarmonicsL2 {
    /// Evaluates the 9 real spherical harmonic basis functions at unit direction `d`.
    pub fn basis(d: [f32; 3]) -> [f32; 9] {
        let [x, y, z] = normalize3(d);
        [
            0.282_094_8,                                     // Y00
            0.488_602_52 * y,                                // Y1,-1
            0.488_602_52 * z,                                // Y1,0
            0.488_602_52 * x,                                // Y1,1
            1.092_548_5 * x * y,                             // Y2,-2
            1.092_548_5 * y * z,                             // Y2,-1
            0.315_391_57 * (3.0 * z * z - 1.0),              // Y2,0
            1.092_548_5 * x * z,                             // Y2,1
            0.546_274_24 * (x * x - y * y),                  // Y2,2
        ]
    }

    /// Projects a complete cubemap's level 0 into 9-band RGB Spherical Harmonics using exact
    /// per-texel solid-angle weighting (`sum(color * Y_lm(dir) * dOmega)`).
    pub fn from_cubemap(cube: &TextureCubeMap) -> Result<Self, CubeError> {
        if !cube.is_base_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "SH projection requires a base-cube-complete cubemap".into(),
            ));
        }
        let size = cube.faces[0].base().unwrap().width;
        let mut sh = Self::default();
        let mut weight_sum = 0.0f32;

        for face in CubeFace::ALL {
            let mip = cube.faces[face.index()].base().unwrap();
            for y in 0..size {
                for x in 0..size {
                    let dir = face.texel_to_direction(x, y, size);
                    let dw = CubeFace::texel_solid_angle(x, y, size);
                    let col = mip.fetch_texel(x, y);
                    let b = Self::basis(dir);
                    for (coeff, &basis_val) in sh.coeffs.iter_mut().zip(b.iter()) {
                        coeff[0] += col[0] * basis_val * dw;
                        coeff[1] += col[1] * basis_val * dw;
                        coeff[2] += col[2] * basis_val * dw;
                    }
                    weight_sum += dw;
                }
            }
        }

        // Normalize so total integrated solid angle equals exact 4*PI.
        if weight_sum > 1e-6 {
            let norm = (4.0 * PI) / weight_sum;
            for c in &mut sh.coeffs {
                c[0] *= norm;
                c[1] *= norm;
                c[2] *= norm;
            }
        }
        Ok(sh)
    }

    /// Evaluates the reconstructed radiance at unit direction `dir`.
    pub fn evaluate(&self, dir: [f32; 3]) -> [f32; 3] {
        let b = Self::basis(dir);
        let mut out = [0.0f32; 3];
        for (coeff, &basis_val) in self.coeffs.iter().zip(b.iter()) {
            out[0] += coeff[0] * basis_val;
            out[1] += coeff[1] * basis_val;
            out[2] += coeff[2] * basis_val;
        }
        [out[0].max(0.0), out[1].max(0.0), out[2].max(0.0)]
    }

    /// Evaluates cosine-lobe convolved diffuse irradiance (Ramamoorthi & Hanrahan 2001)
    /// divided by `PI`, suitable for Lambertian BRDF evaluation.
    pub fn evaluate_irradiance(&self, normal: [f32; 3]) -> [f32; 3] {
        let b = Self::basis(normal);
        // Lambertian zonal harmonic lobe weights divided by PI:
        // A0/PI = 1.0, A1/PI = 2/3, A2/PI = 1/4.
        const LOBE: [f32; 9] = [
            1.0,
            2.0 / 3.0,
            2.0 / 3.0,
            2.0 / 3.0,
            0.25,
            0.25,
            0.25,
            0.25,
            0.25,
        ];
        let mut out = [0.0f32; 3];
        for i in 0..9 {
            let w = b[i] * LOBE[i];
            out[0] += self.coeffs[i][0] * w;
            out[1] += self.coeffs[i][1] * w;
            out[2] += self.coeffs[i][2] * w;
        }
        [out[0].max(0.0), out[1].max(0.0), out[2].max(0.0)]
    }
}

/// Van der Corput radical inverse in base 2 for Hammersley low-discrepancy sampling.
pub fn radical_inverse_vdc(mut bits: u32) -> f32 {
    bits = bits.rotate_right(16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    (bits as f32) * 2.328_306_4e-10
}

/// 2D Hammersley quasi-random point `i` of `n` in `[0, 1)^2`.
pub fn hammersley_2d(i: u32, n: u32) -> [f32; 2] {
    [i as f32 / n.max(1) as f32, radical_inverse_vdc(i)]
}

/// GGX microfacet importance-sampled half-vector in world space given normal `n` and `roughness`.
pub fn importance_sample_ggx(xi: [f32; 2], n: [f32; 3], roughness: f32) -> [f32; 3] {
    let a = roughness * roughness;
    let phi = 2.0 * PI * xi[0];
    let cos_theta = ((1.0 - xi[1]) / (1.0 + (a * a - 1.0) * xi[1]).max(1e-6)).sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();

    let hx = phi.cos() * sin_theta;
    let hy = phi.sin() * sin_theta;
    let hz = cos_theta;

    let (tangent, bitangent) = build_tangent_frame(n);
    normalize3([
        tangent[0] * hx + bitangent[0] * hy + n[0] * hz,
        tangent[1] * hx + bitangent[1] * hy + n[1] * hz,
        tangent[2] * hx + bitangent[2] * hy + n[2] * hz,
    ])
}

/// Atlas packing layout for cubemap import/export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CubeAtlasLayout {
    /// `4*S x 3*S` horizontal cross.
    HorizontalCross,
    /// `3*S x 4*S` vertical cross.
    VerticalCross,
    /// `6*S x S` horizontal strip (`+X, -X, +Y, -Y, +Z, -Z`).
    HorizontalStrip,
    /// `S x 6*S` vertical strip (`+X, -X, +Y, -Y, +Z, -Z`).
    VerticalStrip,
}

impl TextureCubeMap {
    /// Generates a prefiltered GGX specular environment cubemap with power-of-two `base_size`.
    /// Each mip level `l` encodes roughness `l / max_level`, suitable for split-sum PBR IBL.
    pub fn prefilter_specular_ggx(
        &self,
        base_size: u32,
        samples_per_texel: u32,
    ) -> Result<Self, CubeError> {
        if !self.is_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "cannot prefilter an incomplete cubemap".into(),
            ));
        }
        if base_size == 0 || !base_size.is_power_of_two() || base_size > MAX_CUBE_MAP_TEXTURE_SIZE {
            return Err(CubeError::InvalidValue(format!(
                "prefilter base_size must be a power of two in 1..={MAX_CUBE_MAP_TEXTURE_SIZE}"
            )));
        }

        let num_levels = base_size.trailing_zeros() + 1;
        let num_samples = samples_per_texel.max(8);
        let mut out = Self::new();
        out.min_filter = gl::LINEAR_MIPMAP_LINEAR;
        out.mag_filter = gl::LINEAR;
        out.seamless_filtering = true;

        for level in 0..num_levels {
            let dim = (base_size >> level).max(1);
            let roughness = if num_levels <= 1 {
                0.0
            } else {
                level as f32 / (num_levels - 1) as f32
            };

            for face in CubeFace::ALL {
                let mut mip = CubeMipLevel::solid(dim, dim, gl::RGBA, [0, 0, 0, 255]);
                for y in 0..dim {
                    for x in 0..dim {
                        let n = face.texel_to_direction(x, y, dim);
                        let v = n;
                        let mut color = [0.0f32; 3];
                        let mut total_weight = 0.0f32;

                        for i in 0..num_samples {
                            let xi = hammersley_2d(i, num_samples);
                            let h = importance_sample_ggx(xi, n, roughness);
                            let v_dot_h = (v[0] * h[0] + v[1] * h[1] + v[2] * h[2]).max(0.0);
                            let l = normalize3([
                                2.0 * v_dot_h * h[0] - v[0],
                                2.0 * v_dot_h * h[1] - v[1],
                                2.0 * v_dot_h * h[2] - v[2],
                            ]);
                            let n_dot_l = (n[0] * l[0] + n[1] * l[1] + n[2] * l[2]).max(0.0);
                            if n_dot_l > 0.0 {
                                let c = self.sample_cube(l[0], l[1], l[2]);
                                color[0] += c[0] * n_dot_l;
                                color[1] += c[1] * n_dot_l;
                                color[2] += c[2] * n_dot_l;
                                total_weight += n_dot_l;
                            }
                        }

                        if total_weight > 1e-6 {
                            let inv = 1.0 / total_weight;
                            mip.set_texel(x, y, [color[0] * inv, color[1] * inv, color[2] * inv, 1.0]);
                        }
                    }
                }
                out.faces[face.index()].levels.insert(level, mip);
            }
        }
        Ok(out)
    }

    /// Converts an equirectangular (latitude-longitude) RGBA8 panorama into a cubemap
    /// of face resolution `face_size x face_size`.
    pub fn from_equirectangular(
        eq_width: u32,
        eq_height: u32,
        eq_rgba8: &[u8],
        face_size: u32,
    ) -> Result<Self, CubeError> {
        if eq_width == 0 || eq_height == 0 || face_size == 0 || face_size > MAX_CUBE_MAP_TEXTURE_SIZE
        {
            return Err(CubeError::InvalidValue("invalid equirectangular dimensions".into()));
        }
        let needed = (eq_width as usize)
            .saturating_mul(eq_height as usize)
            .saturating_mul(4);
        if eq_rgba8.len() < needed {
            return Err(CubeError::InvalidValue("equirectangular buffer too small".into()));
        }

        let mut cube = Self::new();
        cube.min_filter = gl::LINEAR;
        cube.mag_filter = gl::LINEAR;

        for face in CubeFace::ALL {
            let mut mip = CubeMipLevel::solid(face_size, face_size, gl::RGBA, [0, 0, 0, 255]);
            for y in 0..face_size {
                for x in 0..face_size {
                    let d = face.texel_to_direction(x, y, face_size);
                    // Spherical coordinates: phi in [-pi, pi], theta in [-pi/2, pi/2].
                    let u = d[2].atan2(d[0]) / (2.0 * PI) + 0.5;
                    let v = (-d[1].clamp(-1.0, 1.0)).asin() / PI + 0.5;
                    let col = sample_equirect_bilinear(eq_rgba8, eq_width, eq_height, u, v);
                    mip.set_texel(x, y, col);
                }
            }
            cube.faces[face.index()].levels.insert(0, mip);
        }
        Ok(cube)
    }

    /// Projects this cubemap into an equirectangular RGBA8 panorama of size `out_width x out_height`.
    pub fn to_equirectangular(&self, out_width: u32, out_height: u32) -> Result<Vec<u8>, CubeError> {
        if !self.is_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "cannot project incomplete cubemap to equirectangular".into(),
            ));
        }
        if out_width == 0 || out_height == 0 {
            return Err(CubeError::InvalidValue("output dimensions must be non-zero".into()));
        }
        let mut out = vec![0u8; (out_width as usize) * (out_height as usize) * 4];
        for y in 0..out_height {
            let v = (y as f32 + 0.5) / out_height as f32;
            let theta = (v - 0.5) * PI; // -pi/2 (top/+Y) to +pi/2 (bottom/-Y)
            let cos_t = theta.cos();
            let sin_t = theta.sin();
            for x in 0..out_width {
                let u = (x as f32 + 0.5) / out_width as f32;
                let phi = (u - 0.5) * 2.0 * PI;
                let dir = [cos_t * phi.cos(), -sin_t, cos_t * phi.sin()];
                let c = self.sample_cube(dir[0], dir[1], dir[2]);
                let di = (y as usize * out_width as usize + x as usize) * 4;
                out[di] = float_to_u8(c[0]);
                out[di + 1] = float_to_u8(c[1]);
                out[di + 2] = float_to_u8(c[2]);
                out[di + 3] = float_to_u8(c[3]);
            }
        }
        Ok(out)
    }

    /// Exports level 0 of all 6 faces using any [`CubeAtlasLayout`].
    pub fn export_atlas(&self, layout: CubeAtlasLayout) -> Result<(u32, u32, Vec<u8>), CubeError> {
        if layout == CubeAtlasLayout::HorizontalCross {
            return self.export_horizontal_cross_atlas();
        }
        if !self.is_base_cube_complete() {
            return Err(CubeError::InvalidOperation(
                "cubemap must be base-cube-complete to export atlas".into(),
            ));
        }
        let s = self.faces[0].base().unwrap().width;
        let (aw, ah, placements): (u32, u32, [(CubeFace, u32, u32); 6]) = match layout {
            CubeAtlasLayout::HorizontalCross => unreachable!(),
            CubeAtlasLayout::VerticalCross => (
                s * 3,
                s * 4,
                [
                    (CubeFace::PositiveY, s, 0),
                    (CubeFace::NegativeX, 0, s),
                    (CubeFace::PositiveZ, s, s),
                    (CubeFace::PositiveX, s * 2, s),
                    (CubeFace::NegativeY, s, s * 2),
                    (CubeFace::NegativeZ, s, s * 3),
                ],
            ),
            CubeAtlasLayout::HorizontalStrip => (
                s * 6,
                s,
                [
                    (CubeFace::PositiveX, 0, 0),
                    (CubeFace::NegativeX, s, 0),
                    (CubeFace::PositiveY, s * 2, 0),
                    (CubeFace::NegativeY, s * 3, 0),
                    (CubeFace::PositiveZ, s * 4, 0),
                    (CubeFace::NegativeZ, s * 5, 0),
                ],
            ),
            CubeAtlasLayout::VerticalStrip => (
                s,
                s * 6,
                [
                    (CubeFace::PositiveX, 0, 0),
                    (CubeFace::NegativeX, 0, s),
                    (CubeFace::PositiveY, 0, s * 2),
                    (CubeFace::NegativeY, 0, s * 3),
                    (CubeFace::PositiveZ, 0, s * 4),
                    (CubeFace::NegativeZ, 0, s * 5),
                ],
            ),
        };

        let mut atlas = vec![0u8; (aw as usize) * (ah as usize) * 4];
        for (face, ox, oy) in placements {
            let src = &self.faces[face.index()].base().unwrap().rgba8;
            for row in 0..s as usize {
                let src_start = row * s as usize * 4;
                let dst_start = ((oy as usize + row) * aw as usize + ox as usize) * 4;
                atlas[dst_start..dst_start + s as usize * 4]
                    .copy_from_slice(&src[src_start..src_start + s as usize * 4]);
            }
        }
        Ok((aw, ah, atlas))
    }

    /// Direct mutable access to a specific face and mip level RGBA8 buffer, enabling
    /// `gl.framebufferTexture2D(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_CUBE_MAP_*, tex, level)`.
    pub fn face_pixels_mut(&mut self, face: CubeFace, level: u32) -> Option<(u32, u32, &mut [u8])> {
        let mip = self.faces[face.index()].levels.get_mut(&level)?;
        Some((mip.width, mip.height, mip.rgba8.as_mut_slice()))
    }
}

fn sample_equirect_bilinear(data: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
    let su = u - u.floor();
    let sv = v.clamp(0.0, 1.0);
    let fx = su * w as f32 - 0.5;
    let fy = sv * h as f32 - 0.5;
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let ix0 = x0.rem_euclid(w as i32) as usize;
    let ix1 = (x0 + 1).rem_euclid(w as i32) as usize;
    let iy0 = y0.clamp(0, h as i32 - 1) as usize;
    let iy1 = (y0 + 1).clamp(0, h as i32 - 1) as usize;

    let fetch = |x: usize, y: usize| -> [f32; 4] {
        let i = (y * w as usize + x) * 4;
        [
            data[i] as f32 / 255.0,
            data[i + 1] as f32 / 255.0,
            data[i + 2] as f32 / 255.0,
            data[i + 3] as f32 / 255.0,
        ]
    };

    bilerp4(
        fetch(ix0, iy0),
        fetch(ix1, iy0),
        fetch(ix0, iy1),
        fetch(ix1, iy1),
        tx,
        ty,
    )
}

/// Validates whether `target` is one of the 6 `TEXTURE_CUBE_MAP_*` face targets.
pub const fn is_cubemap_face_target(target: GLenum) -> bool {
    CubeFace::from_gl_target(target).is_some()
}

/// Returns total RGBA8 memory footprint in bytes across all uploaded faces and mip levels.
pub fn cubemap_memory_bytes(cube: &TextureCubeMap) -> usize {
    cube.faces
        .iter()
        .flat_map(|f| f.levels.values())
        .map(|m| m.rgba8.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_roundtrip_all_six_targets() {
        for (i, face) in CubeFace::ALL.iter().enumerate() {
            assert_eq!(face.index(), i);
            assert_eq!(CubeFace::from_index(i), Some(*face));
            let gl_target = face.to_gl_target();
            assert_eq!(gl_target, gl::TEXTURE_CUBE_MAP_POSITIVE_X + i as u32);
            assert_eq!(CubeFace::from_gl_target(gl_target), Some(*face));
        }
        assert_eq!(CubeFace::from_gl_target(gl::TEXTURE_2D), None);
    }

    #[test]
    fn projection_inverts_uv_to_direction_across_all_faces() {
        let samples = [0.15f32, 0.5, 0.85];
        for face in CubeFace::ALL {
            for &u in &samples {
                for &v in &samples {
                    let dir = face.uv_to_direction(u, v);
                    let proj = project_direction_to_cube(dir[0], dir[1], dir[2]);
                    assert_eq!(proj.face, face);
                    assert!((proj.u - u).abs() < 1e-5, "u mismatch on {face:?}");
                    assert!((proj.v - v).abs() < 1e-5, "v mismatch on {face:?}");
                }
            }
        }
    }

    #[test]
    fn solid_angle_sums_to_four_pi() {
        let size = 16u32;
        let mut total = 0.0f32;
        for _ in CubeFace::ALL {
            for y in 0..size {
                for x in 0..size {
                    total += CubeFace::texel_solid_angle(x, y, size);
                }
            }
        }
        assert!((total - 4.0 * PI).abs() < 1e-3, "total solid angle {total}");
    }

    #[test]
    fn horizontal_cross_atlas_roundtrip() {
        let colors = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 255, 255, 255],
        ];
        let cube = TextureCubeMap::from_solid_faces(4, colors).unwrap();
        let (aw, ah, atlas) = cube.export_horizontal_cross_atlas().unwrap();
        assert_eq!((aw, ah), (16, 12));
        let restored = TextureCubeMap::import_horizontal_cross_atlas(aw, ah, &atlas).unwrap();
        assert!(restored.is_cube_complete());
        for (i, face) in CubeFace::ALL.iter().enumerate() {
            let dir = face.uv_to_direction(0.5, 0.5);
            let c = restored.sample_cube(dir[0], dir[1], dir[2]);
            let exp = colors[i];
            assert!((c[0] - exp[0] as f32 / 255.0).abs() < 1e-3);
            assert!((c[1] - exp[1] as f32 / 255.0).abs() < 1e-3);
            assert!((c[2] - exp[2] as f32 / 255.0).abs() < 1e-3);
        }
    }
}
