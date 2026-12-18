//! Phase 4/10 Part B — `ImageBitmap` & `OffscreenCanvas` 2D Transfer (`F-10`),
//! WHATWG Streams & Compression (`F-11`: `ReadableStream`, `WritableStream`,
//! `TransformStream`, `CompressionStream`, `DecompressionStream` with pure-Rust
//! RFC 1951 DEFLATE / RFC 1952 GZIP / RFC 1950 ZLIB), and Modern DOM/CSSOM
//! Geometry & Compat APIs (`C-01..C-10`: `DOMPoint`, `DOMRect`, `DOMMatrix`,
//! `CSS.supports()`, `matchMedia`, `scrollIntoView`, `structuredClone`).
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BITMAP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MEDIA_LIST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_MEDIA_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

// ============================================================================
// PART 1: C-01..C-03 — DOM Geometry Interfaces (DOMPoint, DOMRect, DOMMatrix)
// ============================================================================

/// Read-only 3D homogeneous point (`DOMPointReadOnly`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DomPointReadOnly {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Default for DomPointReadOnly {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }
}

impl DomPointReadOnly {
    /// Creates a new `DOMPointReadOnly` with coordinates `(x, y, z, w)`.
    pub fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    /// Creates a 2D point `(x, y, 0, 1)`.
    pub fn from_2d(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            z: 0.0,
            w: 1.0,
        }
    }

    /// Creates a point from another point-like value (`DOMPointReadOnly.fromPoint`).
    pub fn from_point(other: &DomPointReadOnly) -> Self {
        *other
    }

    /// Transforms this point by the given `DOMMatrixReadOnly`.
    pub fn matrix_transform(&self, matrix: &DomMatrixReadOnly) -> DomPoint {
        matrix.transform_point(self)
    }

    /// Converts to a mutable `DomPoint`.
    pub fn to_mutable(&self) -> DomPoint {
        DomPoint {
            x: self.x,
            y: self.y,
            z: self.z,
            w: self.w,
        }
    }
}

/// Mutable 3D homogeneous point (`DOMPoint`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DomPoint {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Default for DomPoint {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }
}

impl DomPoint {
    /// Creates a new mutable `DOMPoint`.
    pub fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    /// Creates a 2D mutable `DOMPoint`.
    pub fn from_2d(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            z: 0.0,
            w: 1.0,
        }
    }

    /// Creates a `DOMPoint` from a `DOMPointReadOnly`.
    pub fn from_point(other: &DomPointReadOnly) -> Self {
        Self {
            x: other.x,
            y: other.y,
            z: other.z,
            w: other.w,
        }
    }

    /// Returns a read-only snapshot.
    pub fn as_readonly(&self) -> DomPointReadOnly {
        DomPointReadOnly {
            x: self.x,
            y: self.y,
            z: self.z,
            w: self.w,
        }
    }

    /// Transforms this point by `matrix`.
    pub fn matrix_transform(&self, matrix: &DomMatrixReadOnly) -> DomPoint {
        matrix.transform_point(&self.as_readonly())
    }
}

/// Read-only rectangle (`DOMRectReadOnly`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DomRectReadOnly {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl DomRectReadOnly {
    /// Creates a new `DOMRectReadOnly`.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Spec `DOMRectReadOnly.fromRect(other)`.
    pub fn from_rect(other: &DomRectReadOnly) -> Self {
        *other
    }

    /// Spec `top`: `min(y, y + height)`.
    pub fn top(&self) -> f64 {
        self.y.min(self.y + self.height)
    }

    /// Spec `right`: `max(x, x + width)`.
    pub fn right(&self) -> f64 {
        self.x.max(self.x + self.width)
    }

    /// Spec `bottom`: `max(y, y + height)`.
    pub fn bottom(&self) -> f64 {
        self.y.max(self.y + self.height)
    }

    /// Spec `left`: `min(x, x + width)`.
    pub fn left(&self) -> f64 {
        self.x.min(self.x + self.width)
    }

    /// Returns `true` if `(px, py)` lies within the normalized rectangle bounds.
    pub fn contains_point(&self, px: f64, py: f64) -> bool {
        px >= self.left() && px <= self.right() && py >= self.top() && py <= self.bottom()
    }

    /// Returns `true` if this rectangle intersects `other`.
    pub fn intersects(&self, other: &DomRectReadOnly) -> bool {
        self.left() < other.right()
            && self.right() > other.left()
            && self.top() < other.bottom()
            && self.bottom() > other.top()
    }

    /// Returns the intersection rectangle, if non-empty.
    pub fn intersection(&self, other: &DomRectReadOnly) -> Option<DomRectReadOnly> {
        let l = self.left().max(other.left());
        let t = self.top().max(other.top());
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        if r > l && b > t {
            Some(DomRectReadOnly::new(l, t, r - l, b - t))
        } else {
            None
        }
    }

    /// Converts to a mutable `DomRect`.
    pub fn to_mutable(&self) -> DomRect {
        DomRect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// Mutable rectangle (`DOMRect`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DomRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl DomRect {
    /// Creates a new mutable `DOMRect`.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Spec `DOMRect.fromRect(other)`.
    pub fn from_rect(other: &DomRectReadOnly) -> Self {
        Self {
            x: other.x,
            y: other.y,
            width: other.width,
            height: other.height,
        }
    }

    /// Spec `top`: `min(y, y + height)`.
    pub fn top(&self) -> f64 {
        self.y.min(self.y + self.height)
    }

    /// Spec `right`: `max(x, x + width)`.
    pub fn right(&self) -> f64 {
        self.x.max(self.x + self.width)
    }

    /// Spec `bottom`: `max(y, y + height)`.
    pub fn bottom(&self) -> f64 {
        self.y.max(self.y + self.height)
    }

    /// Spec `left`: `min(x, x + width)`.
    pub fn left(&self) -> f64 {
        self.x.min(self.x + self.width)
    }

    /// Returns a read-only view.
    pub fn as_readonly(&self) -> DomRectReadOnly {
        DomRectReadOnly {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

/// Error returned when parsing a CSS transform string into a `DomMatrix`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DomMatrixParseError {
    pub message: String,
}

impl fmt::Display for DomMatrixParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DomMatrixParseError: {}", self.message)
    }
}

impl std::error::Error for DomMatrixParseError {}

/// Read-only 4x4 transformation matrix (`DOMMatrixReadOnly`), stored in column-major order:
/// `[m11, m12, m13, m14, m21, m22, m23, m24, m31, m32, m33, m34, m41, m42, m43, m44]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DomMatrixReadOnly {
    m: [f64; 16],
    is_2d: bool,
}

impl Default for DomMatrixReadOnly {
    fn default() -> Self {
        Self::identity()
    }
}

impl DomMatrixReadOnly {
    /// Returns the 2D identity matrix.
    pub fn identity() -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, // col 1
                0.0, 1.0, 0.0, 0.0, // col 2
                0.0, 0.0, 1.0, 0.0, // col 3
                0.0, 0.0, 0.0, 1.0, // col 4
            ],
            is_2d: true,
        }
    }

    /// Constructs a 2D matrix from `[a, b, c, d, e, f]`.
    pub fn from_2d(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self {
            m: [
                a, b, 0.0, 0.0, // col 1
                c, d, 0.0, 0.0, // col 2
                0.0, 0.0, 1.0, 0.0, // col 3
                e, f, 0.0, 1.0, // col 4
            ],
            is_2d: true,
        }
    }

    /// Constructs a 3D matrix from 16 column-major elements (`m11..m44`).
    pub fn from_4x4(elements: [f64; 16]) -> Self {
        let is_2d = elements[2] == 0.0
            && elements[3] == 0.0
            && elements[6] == 0.0
            && elements[7] == 0.0
            && elements[8] == 0.0
            && elements[9] == 0.0
            && elements[10] == 1.0
            && elements[11] == 0.0
            && elements[14] == 0.0
            && elements[15] == 1.0;
        Self { m: elements, is_2d }
    }

    /// Constructs from a float slice of length 6 (2D) or 16 (3D).
    pub fn from_float64_slice(values: &[f64]) -> Result<Self, DomMatrixParseError> {
        match values.len() {
            6 => Ok(Self::from_2d(
                values[0], values[1], values[2], values[3], values[4], values[5],
            )),
            16 => {
                let mut arr = [0.0; 16];
                arr.copy_from_slice(values);
                Ok(Self::from_4x4(arr))
            }
            n => Err(DomMatrixParseError {
                message: format!("expected 6 or 16 elements, got {n}"),
            }),
        }
    }

    /// Parses a CSS transform list (`none`, `matrix(...)`, `matrix3d(...)`,
    /// `translate(...)`, `scale(...)`, `rotate(...)`, `skewX(...)`, `skewY(...)`, etc.).
    pub fn from_css_string(input: &str) -> Result<Self, DomMatrixParseError> {
        let trimmed = input.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return Ok(Self::identity());
        }
        let mut acc = DomMatrix::identity();
        let mut rest = trimmed;
        while !rest.is_empty() {
            rest = rest.trim_start();
            if rest.is_empty() {
                break;
            }
            let open = rest.find('(').ok_or_else(|| DomMatrixParseError {
                message: format!("expected '(' in transform function near '{rest}'"),
            })?;
            let fn_name = rest[..open].trim().to_ascii_lowercase();
            let after_open = &rest[open + 1..];
            let close = after_open.find(')').ok_or_else(|| DomMatrixParseError {
                message: format!("unclosed '(' in transform function '{fn_name}'"),
            })?;
            let args_str = after_open[..close].trim();
            rest = &after_open[close + 1..];

            let args: Vec<&str> = args_str
                .split(',')
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();

            match fn_name.as_str() {
                "matrix" => {
                    if args.len() != 6 {
                        return Err(DomMatrixParseError {
                            message: format!("matrix() requires 6 args, got {}", args.len()),
                        });
                    }
                    let v = parse_css_number_list(&args)?;
                    let m = DomMatrixReadOnly::from_2d(v[0], v[1], v[2], v[3], v[4], v[5]);
                    acc.multiply_self(&m);
                }
                "matrix3d" => {
                    if args.len() != 16 {
                        return Err(DomMatrixParseError {
                            message: format!("matrix3d() requires 16 args, got {}", args.len()),
                        });
                    }
                    let v = parse_css_number_list(&args)?;
                    let mut arr = [0.0; 16];
                    arr.copy_from_slice(&v);
                    let mut m = DomMatrixReadOnly::from_4x4(arr);
                    m.is_2d = false;
                    acc.multiply_self(&m);
                }
                "translate" => {
                    if args.is_empty() || args.len() > 2 {
                        return Err(DomMatrixParseError {
                            message: "translate() requires 1 or 2 arguments".into(),
                        });
                    }
                    let tx = parse_css_length_px(args[0])?;
                    let ty = if args.len() == 2 {
                        parse_css_length_px(args[1])?
                    } else {
                        0.0
                    };
                    acc.translate_self(tx, ty, 0.0);
                }
                "translatex" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "translateX() requires 1 argument".into(),
                        });
                    }
                    acc.translate_self(parse_css_length_px(args[0])?, 0.0, 0.0);
                }
                "translatey" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "translateY() requires 1 argument".into(),
                        });
                    }
                    acc.translate_self(0.0, parse_css_length_px(args[0])?, 0.0);
                }
                "translatez" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "translateZ() requires 1 argument".into(),
                        });
                    }
                    acc.translate_self(0.0, 0.0, parse_css_length_px(args[0])?);
                }
                "translate3d" => {
                    if args.len() != 3 {
                        return Err(DomMatrixParseError {
                            message: "translate3d() requires 3 arguments".into(),
                        });
                    }
                    acc.translate_self(
                        parse_css_length_px(args[0])?,
                        parse_css_length_px(args[1])?,
                        parse_css_length_px(args[2])?,
                    );
                }
                "scale" => {
                    if args.is_empty() || args.len() > 2 {
                        return Err(DomMatrixParseError {
                            message: "scale() requires 1 or 2 arguments".into(),
                        });
                    }
                    let sx = parse_css_number(args[0])?;
                    let sy = if args.len() == 2 {
                        parse_css_number(args[1])?
                    } else {
                        sx
                    };
                    acc.scale_self(sx, sy, 1.0, 0.0, 0.0, 0.0);
                }
                "scalex" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "scaleX() requires 1 argument".into(),
                        });
                    }
                    acc.scale_self(parse_css_number(args[0])?, 1.0, 1.0, 0.0, 0.0, 0.0);
                }
                "scaley" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "scaleY() requires 1 argument".into(),
                        });
                    }
                    acc.scale_self(1.0, parse_css_number(args[0])?, 1.0, 0.0, 0.0, 0.0);
                }
                "scalez" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "scaleZ() requires 1 argument".into(),
                        });
                    }
                    acc.scale_self(1.0, 1.0, parse_css_number(args[0])?, 0.0, 0.0, 0.0);
                }
                "scale3d" => {
                    if args.len() != 3 {
                        return Err(DomMatrixParseError {
                            message: "scale3d() requires 3 arguments".into(),
                        });
                    }
                    acc.scale_self(
                        parse_css_number(args[0])?,
                        parse_css_number(args[1])?,
                        parse_css_number(args[2])?,
                        0.0,
                        0.0,
                        0.0,
                    );
                }
                "rotate" | "rotatez" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: format!("{fn_name}() requires 1 argument"),
                        });
                    }
                    let deg = parse_css_angle_deg(args[0])?;
                    if fn_name == "rotatez" {
                        acc.rotate_axis_angle_self(0.0, 0.0, 1.0, deg);
                    } else {
                        acc.rotate_self(0.0, 0.0, deg);
                    }
                }
                "rotatex" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "rotateX() requires 1 argument".into(),
                        });
                    }
                    acc.rotate_axis_angle_self(1.0, 0.0, 0.0, parse_css_angle_deg(args[0])?);
                }
                "rotatey" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "rotateY() requires 1 argument".into(),
                        });
                    }
                    acc.rotate_axis_angle_self(0.0, 1.0, 0.0, parse_css_angle_deg(args[0])?);
                }
                "rotate3d" => {
                    if args.len() != 4 {
                        return Err(DomMatrixParseError {
                            message: "rotate3d() requires 4 arguments".into(),
                        });
                    }
                    acc.rotate_axis_angle_self(
                        parse_css_number(args[0])?,
                        parse_css_number(args[1])?,
                        parse_css_number(args[2])?,
                        parse_css_angle_deg(args[3])?,
                    );
                }
                "skewx" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "skewX() requires 1 argument".into(),
                        });
                    }
                    acc.skew_x_self(parse_css_angle_deg(args[0])?);
                }
                "skewy" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "skewY() requires 1 argument".into(),
                        });
                    }
                    acc.skew_y_self(parse_css_angle_deg(args[0])?);
                }
                "skew" => {
                    if args.is_empty() || args.len() > 2 {
                        return Err(DomMatrixParseError {
                            message: "skew() requires 1 or 2 arguments".into(),
                        });
                    }
                    let ax = parse_css_angle_deg(args[0])?.to_radians().tan();
                    let ay = if args.len() == 2 {
                        parse_css_angle_deg(args[1])?.to_radians().tan()
                    } else {
                        0.0
                    };
                    let skew_m = DomMatrixReadOnly::from_2d(1.0, ay, ax, 1.0, 0.0, 0.0);
                    acc.multiply_self(&skew_m);
                }
                "perspective" => {
                    if args.len() != 1 {
                        return Err(DomMatrixParseError {
                            message: "perspective() requires 1 argument".into(),
                        });
                    }
                    let d = parse_css_length_px(args[0])?;
                    if d <= 0.0 {
                        return Err(DomMatrixParseError {
                            message: "perspective() distance must be positive".into(),
                        });
                    }
                    let mut p = [
                        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -1.0 / d, 0.0,
                        0.0, 0.0, 1.0,
                    ];
                    let pm = DomMatrixReadOnly {
                        m: {
                            p[11] = -1.0 / d;
                            p
                        },
                        is_2d: false,
                    };
                    acc.multiply_self(&pm);
                }
                other => {
                    return Err(DomMatrixParseError {
                        message: format!("unknown CSS transform function '{other}'"),
                    });
                }
            }
        }
        Ok(acc.as_readonly())
    }

    // 2D element accessors
    pub fn a(&self) -> f64 {
        self.m[0]
    }
    pub fn b(&self) -> f64 {
        self.m[1]
    }
    pub fn c(&self) -> f64 {
        self.m[4]
    }
    pub fn d(&self) -> f64 {
        self.m[5]
    }
    pub fn e(&self) -> f64 {
        self.m[12]
    }
    pub fn f(&self) -> f64 {
        self.m[13]
    }

    // 4x4 element accessors (column-major: m{col}{row})
    pub fn m11(&self) -> f64 {
        self.m[0]
    }
    pub fn m12(&self) -> f64 {
        self.m[1]
    }
    pub fn m13(&self) -> f64 {
        self.m[2]
    }
    pub fn m14(&self) -> f64 {
        self.m[3]
    }
    pub fn m21(&self) -> f64 {
        self.m[4]
    }
    pub fn m22(&self) -> f64 {
        self.m[5]
    }
    pub fn m23(&self) -> f64 {
        self.m[6]
    }
    pub fn m24(&self) -> f64 {
        self.m[7]
    }
    pub fn m31(&self) -> f64 {
        self.m[8]
    }
    pub fn m32(&self) -> f64 {
        self.m[9]
    }
    pub fn m33(&self) -> f64 {
        self.m[10]
    }
    pub fn m34(&self) -> f64 {
        self.m[11]
    }
    pub fn m41(&self) -> f64 {
        self.m[12]
    }
    pub fn m42(&self) -> f64 {
        self.m[13]
    }
    pub fn m43(&self) -> f64 {
        self.m[14]
    }
    pub fn m44(&self) -> f64 {
        self.m[15]
    }

    /// Returns whether this matrix is a 2D affine matrix.
    pub fn is_2d(&self) -> bool {
        self.is_2d
    }

    /// Returns whether this matrix is the identity matrix.
    pub fn is_identity(&self) -> bool {
        const EPS: f64 = 1e-12;
        let id = [
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ];
        self.m
            .iter()
            .zip(id.iter())
            .all(|(a, b)| (a - b).abs() <= EPS)
    }

    /// Returns a 16-element `f32` array in column-major order.
    pub fn to_float32_array(&self) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for (dst, src) in out.iter_mut().zip(self.m.iter()) {
            *dst = *src as f32;
        }
        out
    }

    /// Returns a 16-element `f64` array in column-major order.
    pub fn to_float64_array(&self) -> [f64; 16] {
        self.m
    }

    /// Serializes to CSS `matrix(...)` (if 2D) or `matrix3d(...)` (if 3D).
    pub fn to_css_string(&self) -> String {
        if self.is_2d {
            format!(
                "matrix({}, {}, {}, {}, {}, {})",
                fmt_css_num(self.a()),
                fmt_css_num(self.b()),
                fmt_css_num(self.c()),
                fmt_css_num(self.d()),
                fmt_css_num(self.e()),
                fmt_css_num(self.f()),
            )
        } else {
            let parts: Vec<String> = self.m.iter().map(|&v| fmt_css_num(v)).collect();
            format!("matrix3d({})", parts.join(", "))
        }
    }

    /// Returns a mutable copy of this matrix.
    pub fn to_mutable(&self) -> DomMatrix {
        DomMatrix { inner: *self }
    }

    /// Returns a new matrix translated by `(tx, ty, tz)`.
    pub fn translate(&self, tx: f64, ty: f64, tz: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.translate_self(tx, ty, tz);
        m
    }

    /// Returns a new matrix scaled by `(sx, sy, sz)` around `(ox, oy, oz)`.
    pub fn scale(&self, sx: f64, sy: f64, sz: f64, ox: f64, oy: f64, oz: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.scale_self(sx, sy, sz, ox, oy, oz);
        m
    }

    /// Returns a new matrix uniformly scaled in 3D.
    pub fn scale_3d(&self, scale: f64, ox: f64, oy: f64, oz: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.scale_3d_self(scale, ox, oy, oz);
        m
    }

    /// Returns a new matrix rotated by `(rot_x, rot_y, rot_z)` in degrees.
    pub fn rotate(&self, rot_x: f64, rot_y: f64, rot_z: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.rotate_self(rot_x, rot_y, rot_z);
        m
    }

    /// Returns a new matrix rotated by the angle of vector `(x, y)`.
    pub fn rotate_from_vector(&self, x: f64, y: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.rotate_from_vector_self(x, y);
        m
    }

    /// Returns a new matrix rotated by `angle_deg` around axis `(x, y, z)`.
    pub fn rotate_axis_angle(&self, x: f64, y: f64, z: f64, angle_deg: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.rotate_axis_angle_self(x, y, z, angle_deg);
        m
    }

    /// Returns a new matrix skewed along X by `sx_deg` degrees.
    pub fn skew_x(&self, sx_deg: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.skew_x_self(sx_deg);
        m
    }

    /// Returns a new matrix skewed along Y by `sy_deg` degrees.
    pub fn skew_y(&self, sy_deg: f64) -> DomMatrix {
        let mut m = self.to_mutable();
        m.skew_y_self(sy_deg);
        m
    }

    /// Returns a new matrix flipped along the X axis (`scale(-1, 1)`).
    pub fn flip_x(&self) -> DomMatrix {
        let mut m = self.to_mutable();
        m.scale_self(-1.0, 1.0, 1.0, 0.0, 0.0, 0.0);
        m
    }

    /// Returns a new matrix flipped along the Y axis (`scale(1, -1)`).
    pub fn flip_y(&self) -> DomMatrix {
        let mut m = self.to_mutable();
        m.scale_self(1.0, -1.0, 1.0, 0.0, 0.0, 0.0);
        m
    }

    /// Returns `self * other`.
    pub fn multiply(&self, other: &DomMatrixReadOnly) -> DomMatrix {
        let mut m = self.to_mutable();
        m.multiply_self(other);
        m
    }

    /// Returns the inverse matrix. If singular, all elements become `f64::NAN` per W3C Geometry spec.
    pub fn inverse(&self) -> DomMatrix {
        let mut m = self.to_mutable();
        m.invert_self();
        m
    }

    /// Transforms a `DOMPointReadOnly` by this matrix.
    pub fn transform_point(&self, pt: &DomPointReadOnly) -> DomPoint {
        if self.is_2d && pt.z == 0.0 && pt.w == 1.0 {
            let x = self.m[0] * pt.x + self.m[4] * pt.y + self.m[12];
            let y = self.m[1] * pt.x + self.m[5] * pt.y + self.m[13];
            return DomPoint::new(x, y, 0.0, 1.0);
        }
        let x = self.m[0] * pt.x + self.m[4] * pt.y + self.m[8] * pt.z + self.m[12] * pt.w;
        let y = self.m[1] * pt.x + self.m[5] * pt.y + self.m[9] * pt.z + self.m[13] * pt.w;
        let z = self.m[2] * pt.x + self.m[6] * pt.y + self.m[10] * pt.z + self.m[14] * pt.w;
        let w = self.m[3] * pt.x + self.m[7] * pt.y + self.m[11] * pt.z + self.m[15] * pt.w;
        DomPoint::new(x, y, z, w)
    }
}

/// Mutable 4x4 transformation matrix (`DOMMatrix`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DomMatrix {
    inner: DomMatrixReadOnly,
}

impl DomMatrix {
    /// Returns the identity matrix.
    pub fn identity() -> Self {
        Self {
            inner: DomMatrixReadOnly::identity(),
        }
    }

    /// Constructs a 2D matrix from `[a, b, c, d, e, f]`.
    pub fn from_2d(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self {
            inner: DomMatrixReadOnly::from_2d(a, b, c, d, e, f),
        }
    }

    /// Constructs a 4x4 matrix from column-major elements.
    pub fn from_4x4(elements: [f64; 16]) -> Self {
        Self {
            inner: DomMatrixReadOnly::from_4x4(elements),
        }
    }

    /// Parses a CSS transform string.
    pub fn from_css_string(input: &str) -> Result<Self, DomMatrixParseError> {
        Ok(Self {
            inner: DomMatrixReadOnly::from_css_string(input)?,
        })
    }

    /// Returns a read-only view.
    pub fn as_readonly(&self) -> DomMatrixReadOnly {
        self.inner
    }

    pub fn a(&self) -> f64 {
        self.inner.a()
    }
    pub fn b(&self) -> f64 {
        self.inner.b()
    }
    pub fn c(&self) -> f64 {
        self.inner.c()
    }
    pub fn d(&self) -> f64 {
        self.inner.d()
    }
    pub fn e(&self) -> f64 {
        self.inner.e()
    }
    pub fn f(&self) -> f64 {
        self.inner.f()
    }

    pub fn set_a(&mut self, v: f64) {
        self.inner.m[0] = v;
    }
    pub fn set_b(&mut self, v: f64) {
        self.inner.m[1] = v;
    }
    pub fn set_c(&mut self, v: f64) {
        self.inner.m[4] = v;
    }
    pub fn set_d(&mut self, v: f64) {
        self.inner.m[5] = v;
    }
    pub fn set_e(&mut self, v: f64) {
        self.inner.m[12] = v;
    }
    pub fn set_f(&mut self, v: f64) {
        self.inner.m[13] = v;
    }

    pub fn is_2d(&self) -> bool {
        self.inner.is_2d()
    }

    pub fn is_identity(&self) -> bool {
        self.inner.is_identity()
    }

    pub fn to_float32_array(&self) -> [f32; 16] {
        self.inner.to_float32_array()
    }

    pub fn to_float64_array(&self) -> [f64; 16] {
        self.inner.to_float64_array()
    }

    pub fn to_css_string(&self) -> String {
        self.inner.to_css_string()
    }

    pub fn transform_point(&self, pt: &DomPointReadOnly) -> DomPoint {
        self.inner.transform_point(pt)
    }

    /// Post-multiplies `self` by `other` (`self = self * other`).
    pub fn multiply_self(&mut self, other: &DomMatrixReadOnly) -> &mut Self {
        self.inner.m = mat4_mul(&self.inner.m, &other.m);
        if !other.is_2d {
            self.inner.is_2d = false;
        }
        self
    }

    /// Pre-multiplies `self` by `other` (`self = other * self`).
    pub fn pre_multiply_self(&mut self, other: &DomMatrixReadOnly) -> &mut Self {
        self.inner.m = mat4_mul(&other.m, &self.inner.m);
        if !other.is_2d {
            self.inner.is_2d = false;
        }
        self
    }

    /// Post-multiplies by a translation `(tx, ty, tz)`.
    pub fn translate_self(&mut self, tx: f64, ty: f64, tz: f64) -> &mut Self {
        let mut t = DomMatrixReadOnly::identity();
        t.m[12] = tx;
        t.m[13] = ty;
        t.m[14] = tz;
        if tz != 0.0 {
            t.is_2d = false;
        }
        self.multiply_self(&t)
    }

    /// Post-multiplies by a scale `(sx, sy, sz)` around origin `(ox, oy, oz)`.
    pub fn scale_self(
        &mut self,
        sx: f64,
        sy: f64,
        sz: f64,
        ox: f64,
        oy: f64,
        oz: f64,
    ) -> &mut Self {
        let has_origin = ox != 0.0 || oy != 0.0 || oz != 0.0;
        if has_origin {
            self.translate_self(ox, oy, oz);
        }
        let mut s = DomMatrixReadOnly::identity();
        s.m[0] = sx;
        s.m[5] = sy;
        s.m[10] = sz;
        if sz != 1.0 || oz != 0.0 {
            s.is_2d = false;
        }
        self.multiply_self(&s);
        if has_origin {
            self.translate_self(-ox, -oy, -oz);
        }
        self
    }

    /// Post-multiplies by uniform 3D scale around `(ox, oy, oz)`.
    pub fn scale_3d_self(&mut self, scale: f64, ox: f64, oy: f64, oz: f64) -> &mut Self {
        self.scale_self(scale, scale, scale, ox, oy, oz);
        if scale != 1.0 {
            self.inner.is_2d = false;
        }
        self
    }

    /// Post-multiplies by Euler rotations `(rot_x, rot_y, rot_z)` in degrees.
    /// Per W3C Geometry spec: if only `rot_z` is non-zero (or `rot_x == 0 && rot_y == 0`),
    /// stays 2D; otherwise applies Z, then Y, then X rotations and sets `is_2d = false`.
    pub fn rotate_self(&mut self, rot_x: f64, rot_y: f64, rot_z: f64) -> &mut Self {
        if rot_z != 0.0 {
            let rad = rot_z.to_radians();
            let (s, c) = rad.sin_cos();
            let rz = DomMatrixReadOnly::from_2d(c, s, -s, c, 0.0, 0.0);
            self.multiply_self(&rz);
        }
        if rot_y != 0.0 {
            self.rotate_axis_angle_self(0.0, 1.0, 0.0, rot_y);
        }
        if rot_x != 0.0 {
            self.rotate_axis_angle_self(1.0, 0.0, 0.0, rot_x);
        }
        self
    }

    /// Rotates in 2D by `atan2(y, x)`.
    pub fn rotate_from_vector_self(&mut self, x: f64, y: f64) -> &mut Self {
        if x != 0.0 || y != 0.0 {
            let deg = y.atan2(x).to_degrees();
            self.rotate_self(0.0, 0.0, deg);
        }
        self
    }

    /// Post-multiplies by a 3D axis-angle rotation around `(x, y, z)` by `angle_deg` degrees.
    pub fn rotate_axis_angle_self(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        angle_deg: f64,
    ) -> &mut Self {
        let len = (x * x + y * y + z * z).sqrt();
        if len == 0.0 {
            return self;
        }
        let (nx, ny, nz) = (x / len, y / len, z / len);
        let rad = angle_deg.to_radians();
        let (s, c) = rad.sin_cos();
        let t = 1.0 - c;
        let m = [
            t * nx * nx + c,
            t * nx * ny + s * nz,
            t * nx * nz - s * ny,
            0.0,
            t * nx * ny - s * nz,
            t * ny * ny + c,
            t * ny * nz + s * nx,
            0.0,
            t * nx * nz + s * ny,
            t * ny * nz - s * nx,
            t * nz * nz + c,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
        ];
        let is_2d_rot = nx == 0.0 && ny == 0.0;
        let rm = DomMatrixReadOnly {
            m,
            is_2d: is_2d_rot,
        };
        self.multiply_self(&rm)
    }

    /// Post-multiplies by a 2D X skew by `sx_deg` degrees.
    pub fn skew_x_self(&mut self, sx_deg: f64) -> &mut Self {
        let t = sx_deg.to_radians().tan();
        let m = DomMatrixReadOnly::from_2d(1.0, 0.0, t, 1.0, 0.0, 0.0);
        self.multiply_self(&m)
    }

    /// Post-multiplies by a 2D Y skew by `sy_deg` degrees.
    pub fn skew_y_self(&mut self, sy_deg: f64) -> &mut Self {
        let t = sy_deg.to_radians().tan();
        let m = DomMatrixReadOnly::from_2d(1.0, t, 0.0, 1.0, 0.0, 0.0);
        self.multiply_self(&m)
    }

    /// Inverts this matrix in-place. If singular, fills all entries with `f64::NAN`.
    pub fn invert_self(&mut self) -> &mut Self {
        if self.inner.is_2d {
            let a = self.inner.m[0];
            let b = self.inner.m[1];
            let c = self.inner.m[4];
            let d = self.inner.m[5];
            let e = self.inner.m[12];
            let f = self.inner.m[13];
            let det = a * d - b * c;
            if det.abs() < 1e-15 || !det.is_finite() {
                self.inner.m = [f64::NAN; 16];
                self.inner.is_2d = false;
                return self;
            }
            let inv_det = 1.0 / det;
            self.inner = DomMatrixReadOnly::from_2d(
                d * inv_det,
                -b * inv_det,
                -c * inv_det,
                a * inv_det,
                (c * f - d * e) * inv_det,
                (b * e - a * f) * inv_det,
            );
            return self;
        }
        if let Some(inv) = mat4_inverse(&self.inner.m) {
            self.inner.m = inv;
        } else {
            self.inner.m = [f64::NAN; 16];
        }
        self
    }

    /// Returns a new inverted matrix without mutating `self`.
    pub fn inverse(&self) -> DomMatrix {
        self.inner.inverse()
    }

    /// Returns a new multiplied matrix without mutating `self`.
    pub fn multiply(&self, other: &DomMatrixReadOnly) -> DomMatrix {
        self.inner.multiply(other)
    }
}

fn mat4_mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            out[col * 4 + row] = a[row] * b[col * 4]
                + a[4 + row] * b[col * 4 + 1]
                + a[8 + row] * b[col * 4 + 2]
                + a[12 + row] * b[col * 4 + 3];
        }
    }
    out
}

fn mat4_inverse(m: &[f64; 16]) -> Option<[f64; 16]> {
    let mut inv = [0.0; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
        + m[9] * m[7] * m[14]
        + m[13] * m[6] * m[11]
        - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
        - m[8] * m[7] * m[14]
        - m[12] * m[6] * m[11]
        + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
        + m[8] * m[7] * m[13]
        + m[12] * m[5] * m[11]
        - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
        - m[8] * m[6] * m[13]
        - m[12] * m[5] * m[10]
        + m[12] * m[6] * m[9];

    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
        - m[9] * m[3] * m[14]
        - m[13] * m[2] * m[11]
        + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
        + m[8] * m[3] * m[14]
        + m[12] * m[2] * m[11]
        - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
        - m[8] * m[3] * m[13]
        - m[12] * m[1] * m[11]
        + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
        + m[8] * m[2] * m[13]
        + m[12] * m[1] * m[10]
        - m[12] * m[2] * m[9];

    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
        + m[5] * m[3] * m[14]
        + m[13] * m[2] * m[7]
        - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
        - m[4] * m[3] * m[14]
        - m[12] * m[2] * m[7]
        + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
        + m[4] * m[3] * m[13]
        + m[12] * m[1] * m[7]
        - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
        - m[4] * m[2] * m[13]
        - m[12] * m[1] * m[6]
        + m[12] * m[2] * m[5];

    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
        - m[5] * m[3] * m[10]
        - m[9] * m[2] * m[7]
        + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
        + m[4] * m[3] * m[10]
        + m[8] * m[2] * m[7]
        - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
        - m[4] * m[3] * m[9]
        - m[8] * m[1] * m[7]
        + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
        + m[4] * m[2] * m[9]
        + m[8] * m[1] * m[6]
        - m[8] * m[2] * m[5];

    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if det.abs() < 1e-15 || !det.is_finite() {
        return None;
    }
    let inv_det = 1.0 / det;
    for v in &mut inv {
        *v *= inv_det;
    }
    Some(inv)
}

fn fmt_css_num(v: f64) -> String {
    let clean = if v.abs() < 1e-12 { 0.0 } else { v };
    if (clean - clean.round()).abs() < 1e-9 {
        format!("{}", clean.round() as i64)
    } else {
        let s = format!("{clean:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn parse_css_number(s: &str) -> Result<f64, DomMatrixParseError> {
    s.trim().parse::<f64>().map_err(|_| DomMatrixParseError {
        message: format!("invalid number '{s}'"),
    })
}

fn parse_css_number_list(args: &[&str]) -> Result<Vec<f64>, DomMatrixParseError> {
    args.iter().map(|s| parse_css_number(s)).collect()
}

fn parse_css_length_px(s: &str) -> Result<f64, DomMatrixParseError> {
    let t = s.trim();
    if let Some(num) = t.strip_suffix("px") {
        parse_css_number(num)
    } else if let Some(num) = t.strip_suffix("em") {
        Ok(parse_css_number(num)? * 16.0)
    } else if let Some(num) = t.strip_suffix("rem") {
        Ok(parse_css_number(num)? * 16.0)
    } else if let Some(num) = t.strip_suffix("pt") {
        Ok(parse_css_number(num)? * (96.0 / 72.0))
    } else if let Some(num) = t.strip_suffix("in") {
        Ok(parse_css_number(num)? * 96.0)
    } else if let Some(num) = t.strip_suffix("cm") {
        Ok(parse_css_number(num)? * (96.0 / 2.54))
    } else if let Some(num) = t.strip_suffix("mm") {
        Ok(parse_css_number(num)? * (96.0 / 25.4))
    } else {
        parse_css_number(t)
    }
}

fn parse_css_angle_deg(s: &str) -> Result<f64, DomMatrixParseError> {
    let t = s.trim().to_ascii_lowercase();
    if let Some(num) = t.strip_suffix("deg") {
        parse_css_number(num)
    } else if let Some(num) = t.strip_suffix("grad") {
        Ok(parse_css_number(num)? * 0.9)
    } else if let Some(num) = t.strip_suffix("rad") {
        Ok(parse_css_number(num)?.to_degrees())
    } else if let Some(num) = t.strip_suffix("turn") {
        Ok(parse_css_number(num)? * 360.0)
    } else if t == "0" {
        Ok(0.0)
    } else {
        Err(DomMatrixParseError {
            message: format!("invalid CSS angle '{s}'"),
        })
    }
}

// ============================================================================
// PART 2: F-10 — ImageBitmap & OffscreenCanvas 2D Transfer
// ============================================================================

/// Orientation option for `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageOrientation {
    #[default]
    FromImage,
    FlipY,
    None,
}

/// Alpha premultiplication option for `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PremultiplyAlpha {
    None,
    Premultiply,
    #[default]
    Default,
}

/// Color space conversion option for `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpaceConversion {
    None,
    #[default]
    Default,
}

/// Resampling quality for `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResizeQuality {
    Pixelated,
    #[default]
    Low,
    Medium,
    High,
}

/// Options dictionary for `createImageBitmap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ImageBitmapOptions {
    pub image_orientation: ImageOrientation,
    pub premultiply_alpha: PremultiplyAlpha,
    pub color_space_conversion: ColorSpaceConversion,
    pub resize_width: Option<u32>,
    pub resize_height: Option<u32>,
    pub resize_quality: ResizeQuality,
}

/// Errors produced by `ImageBitmap` and `OffscreenCanvas` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageBitmapError {
    ClosedBitmap,
    InvalidDimensions,
    ZeroCropArea,
    BufferLengthMismatch { expected: usize, actual: usize },
    InvalidResizeDimension,
}

impl fmt::Display for ImageBitmapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClosedBitmap => write!(f, "ImageBitmap is closed or detached"),
            Self::InvalidDimensions => write!(f, "image dimensions must be non-zero"),
            Self::ZeroCropArea => write!(f, "crop width and height must be non-zero"),
            Self::BufferLengthMismatch { expected, actual } => {
                write!(f, "RGBA buffer length mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidResizeDimension => {
                write!(f, "resizeWidth and resizeHeight must be positive when specified")
            }
        }
    }
}

impl std::error::Error for ImageBitmapError {}

/// Raw RGBA8888 pixel container (`ImageData`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl ImageData {
    /// Creates a blank transparent `ImageData`.
    pub fn new(width: u32, height: u32) -> Result<Self, ImageBitmapError> {
        if width == 0 || height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(ImageBitmapError::InvalidDimensions)?;
        Ok(Self {
            width,
            height,
            data: vec![0u8; len],
        })
    }

    /// Creates an `ImageData` from an existing RGBA8888 buffer.
    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> Result<Self, ImageBitmapError> {
        if width == 0 || height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(ImageBitmapError::InvalidDimensions)?;
        if data.len() != expected {
            return Err(ImageBitmapError::BufferLengthMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Reads the RGBA pixel at `(x, y)`.
    pub fn get_pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ])
    }

    /// Writes the RGBA pixel at `(x, y)`.
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
            self.data[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
}

/// GPU/compositor-ready immutable bitmap (`ImageBitmap`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageBitmap {
    id: u64,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    premultiplied: bool,
    closed: bool,
}

impl ImageBitmap {
    /// Creates an `ImageBitmap` from validated RGBA bytes.
    pub fn from_rgba(
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Result<Self, ImageBitmapError> {
        if width == 0 || height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(ImageBitmapError::InvalidDimensions)?;
        if pixels.len() != expected {
            return Err(ImageBitmapError::BufferLengthMismatch {
                expected,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            id: NEXT_BITMAP_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            pixels,
            premultiplied,
            closed: false,
        })
    }

    /// Unique bitmap handle ID.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Width in pixels (0 when closed per HTML spec).
    pub fn width(&self) -> u32 {
        if self.closed { 0 } else { self.width }
    }

    /// Height in pixels (0 when closed per HTML spec).
    pub fn height(&self) -> u32 {
        if self.closed { 0 } else { self.height }
    }

    /// Whether `close()` or transfer detachment has occurred.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether RGB channels are premultiplied by alpha.
    pub fn is_premultiplied(&self) -> bool {
        self.premultiplied
    }

    /// Returns the underlying RGBA8888 slice (empty when closed).
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Reads the RGBA pixel at `(x, y)`.
    pub fn get_pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if self.closed || x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ])
    }

    /// Releases the pixel buffer (`ImageBitmap.prototype.close()`).
    pub fn close(&mut self) {
        self.pixels.clear();
        self.pixels.shrink_to_fit();
        self.width = 0;
        self.height = 0;
        self.closed = true;
    }

    /// Zero-copy ownership transfer: moves the pixel buffer into a new `ImageBitmap`
    /// and marks `self` as closed/detached.
    pub fn transfer(&mut self) -> Result<ImageBitmap, ImageBitmapError> {
        if self.closed {
            return Err(ImageBitmapError::ClosedBitmap);
        }
        let moved = ImageBitmap {
            id: NEXT_BITMAP_ID.fetch_add(1, Ordering::Relaxed),
            width: self.width,
            height: self.height,
            pixels: std::mem::take(&mut self.pixels),
            premultiplied: self.premultiplied,
            closed: false,
        };
        self.width = 0;
        self.height = 0;
        self.closed = true;
        Ok(moved)
    }
}

/// Supported input sources for `create_image_bitmap`.
pub enum ImageBitmapSource<'a> {
    ImageData(&'a ImageData),
    ImageBitmap(&'a ImageBitmap),
    OffscreenCanvas(&'a OffscreenCanvas),
    RgbaSlice {
        width: u32,
        height: u32,
        pixels: &'a [u8],
        premultiplied: bool,
    },
}

/// HTML `createImageBitmap(image, [sx, sy, sw, sh], [options])` implementation.
///
/// Supports arbitrary cropping (including out-of-bounds transparent fill and negative
/// crop dimensions), `flipY`, alpha premultiply/unpremultiply, and resampling via
/// `Pixelated` (nearest), `Low` (bilinear), `Medium` (Mitchell-Netravali bicubic),
/// and `High` (Lanczos-3 separable resampling).
pub fn create_image_bitmap(
    source: ImageBitmapSource<'_>,
    crop: Option<(i32, i32, i32, i32)>,
    options: ImageBitmapOptions,
) -> Result<ImageBitmap, ImageBitmapError> {
    let (src_w, src_h, src_pixels, src_premul) = match source {
        ImageBitmapSource::ImageData(img) => {
            if img.width == 0 || img.height == 0 {
                return Err(ImageBitmapError::InvalidDimensions);
            }
            (img.width, img.height, img.data.as_slice(), false)
        }
        ImageBitmapSource::ImageBitmap(bmp) => {
            if bmp.is_closed() {
                return Err(ImageBitmapError::ClosedBitmap);
            }
            (bmp.width, bmp.height, bmp.pixels.as_slice(), bmp.premultiplied)
        }
        ImageBitmapSource::OffscreenCanvas(canvas) => {
            if canvas.width == 0 || canvas.height == 0 {
                return Err(ImageBitmapError::InvalidDimensions);
            }
            (canvas.width, canvas.height, canvas.pixels.as_slice(), false)
        }
        ImageBitmapSource::RgbaSlice {
            width,
            height,
            pixels,
            premultiplied,
        } => {
            if width == 0 || height == 0 {
                return Err(ImageBitmapError::InvalidDimensions);
            }
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or(ImageBitmapError::InvalidDimensions)?;
            if pixels.len() != expected {
                return Err(ImageBitmapError::BufferLengthMismatch {
                    expected,
                    actual: pixels.len(),
                });
            }
            (width, height, pixels, premultiplied)
        }
    };

    // 1. Crop extraction
    let (crop_w, crop_h, mut buf) = if let Some((sx, sy, sw, sh)) = crop {
        if sw == 0 || sh == 0 {
            return Err(ImageBitmapError::ZeroCropArea);
        }
        let (rx, rw) = if sw < 0 {
            (sx + sw, (-sw) as u32)
        } else {
            (sx, sw as u32)
        };
        let (ry, rh) = if sh < 0 {
            (sy + sh, (-sh) as u32)
        } else {
            (sy, sh as u32)
        };
        let mut out = vec![0u8; (rw as usize) * (rh as usize) * 4];
        for dy in 0..rh {
            let src_y = ry + dy as i32;
            if src_y < 0 || src_y >= src_h as i32 {
                continue;
            }
            for dx in 0..rw {
                let src_x = rx + dx as i32;
                if src_x < 0 || src_x >= src_w as i32 {
                    continue;
                }
                let s_idx = ((src_y as usize) * (src_w as usize) + (src_x as usize)) * 4;
                let d_idx = ((dy as usize) * (rw as usize) + (dx as usize)) * 4;
                out[d_idx..d_idx + 4].copy_from_slice(&src_pixels[s_idx..s_idx + 4]);
            }
        }
        (rw, rh, out)
    } else {
        (src_w, src_h, src_pixels.to_vec())
    };

    // 2. FlipY orientation
    if options.image_orientation == ImageOrientation::FlipY {
        let row_bytes = (crop_w as usize) * 4;
        let half_h = (crop_h as usize) / 2;
        for y in 0..half_h {
            let top = y * row_bytes;
            let bot = ((crop_h as usize) - 1 - y) * row_bytes;
            for i in 0..row_bytes {
                buf.swap(top + i, bot + i);
            }
        }
    }

    // 3. Normalize alpha state before resampling if needed
    let mut is_premul = src_premul;
    let target_premul = match options.premultiply_alpha {
        PremultiplyAlpha::Premultiply => true,
        PremultiplyAlpha::None => false,
        PremultiplyAlpha::Default => src_premul,
    };

    // 4. Resize (preserving aspect ratio when only one dimension is provided)
    let (dst_w, dst_h) = match (options.resize_width, options.resize_height) {
        (Some(0), _) | (_, Some(0)) => return Err(ImageBitmapError::InvalidResizeDimension),
        (Some(rw), Some(rh)) => (rw, rh),
        (Some(rw), None) => {
            let rh = ((crop_h as f64) * (rw as f64) / (crop_w as f64))
                .round()
                .max(1.0) as u32;
            (rw, rh)
        }
        (None, Some(rh)) => {
            let rw = ((crop_w as f64) * (rh as f64) / (crop_h as f64))
                .round()
                .max(1.0) as u32;
            (rw, rh)
        }
        (None, None) => (crop_w, crop_h),
    };

    if dst_w != crop_w || dst_h != crop_h {
        // Resample in premultiplied space for smooth filters to avoid dark alpha halos
        if options.resize_quality != ResizeQuality::Pixelated && !is_premul {
            premultiply_rgba_in_place(&mut buf);
            is_premul = true;
        }
        buf = match options.resize_quality {
            ResizeQuality::Pixelated => resample_nearest(&buf, crop_w, crop_h, dst_w, dst_h),
            ResizeQuality::Low => resample_bilinear(&buf, crop_w, crop_h, dst_w, dst_h),
            ResizeQuality::Medium => {
                resample_separable(&buf, crop_w, crop_h, dst_w, dst_h, 2.0, mitchell_netravali)
            }
            ResizeQuality::High => {
                resample_separable(&buf, crop_w, crop_h, dst_w, dst_h, 3.0, lanczos3)
            }
        };
    }

    // 5. Final alpha premultiplication conversion
    if target_premul && !is_premul {
        premultiply_rgba_in_place(&mut buf);
        is_premul = true;
    } else if !target_premul && is_premul {
        unpremultiply_rgba_in_place(&mut buf);
        is_premul = false;
    }

    ImageBitmap::from_rgba(dst_w, dst_h, buf, is_premul)
}

fn premultiply_rgba_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

fn unpremultiply_rgba_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 0 || a == 255 {
            continue;
        }
        px[0] = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
        px[1] = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
        px[2] = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
    }
}

fn resample_nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for dy in 0..dh {
        let sy = (((dy as f64 + 0.5) * sh as f64 / dh as f64).floor() as u32).min(sh - 1);
        for dx in 0..dw {
            let sx = (((dx as f64 + 0.5) * sw as f64 / dw as f64).floor() as u32).min(sw - 1);
            let si = ((sy as usize) * (sw as usize) + (sx as usize)) * 4;
            let di = ((dy as usize) * (dw as usize) + (dx as usize)) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    dst
}

fn resample_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let x_ratio = sw as f64 / dw as f64;
    let y_ratio = sh as f64 / dh as f64;
    for dy in 0..dh {
        let fy = (dy as f64 + 0.5) * y_ratio - 0.5;
        let y0 = (fy.floor() as i64).clamp(0, sh as i64 - 1) as usize;
        let y1 = (y0 + 1).min(sh as usize - 1);
        let wy = (fy - y0 as f64).clamp(0.0, 1.0);
        for dx in 0..dw {
            let fx = (dx as f64 + 0.5) * x_ratio - 0.5;
            let x0 = (fx.floor() as i64).clamp(0, sw as i64 - 1) as usize;
            let x1 = (x0 + 1).min(sw as usize - 1);
            let wx = (fx - x0 as f64).clamp(0.0, 1.0);

            let i00 = (y0 * sw as usize + x0) * 4;
            let i10 = (y0 * sw as usize + x1) * 4;
            let i01 = (y1 * sw as usize + x0) * 4;
            let i11 = (y1 * sw as usize + x1) * 4;
            let di = (dy as usize * dw as usize + dx as usize) * 4;

            for c in 0..4 {
                let top = src[i00 + c] as f64 * (1.0 - wx) + src[i10 + c] as f64 * wx;
                let bot = src[i01 + c] as f64 * (1.0 - wx) + src[i11 + c] as f64 * wx;
                let val = top * (1.0 - wy) + bot * wy;
                dst[di + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

fn mitchell_netravali(x: f64) -> f64 {
    let ax = x.abs();
    const B: f64 = 1.0 / 3.0;
    const C: f64 = 1.0 / 3.0;
    if ax < 1.0 {
        ((12.0 - 9.0 * B - 6.0 * C) * ax * ax * ax
            + (-18.0 + 12.0 * B + 6.0 * C) * ax * ax
            + (6.0 - 2.0 * B))
            / 6.0
    } else if ax < 2.0 {
        ((-B - 6.0 * C) * ax * ax * ax
            + (6.0 * B + 30.0 * C) * ax * ax
            + (-12.0 * B - 48.0 * C) * ax
            + (8.0 * B + 24.0 * C))
            / 6.0
    } else {
        0.0
    }
}

fn lanczos3(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-9 {
        1.0
    } else if ax < 3.0 {
        let px = std::f64::consts::PI * ax;
        let px3 = px / 3.0;
        (px.sin() / px) * (px3.sin() / px3)
    } else {
        0.0
    }
}

fn resample_separable(
    src: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    radius: f64,
    kernel: fn(f64) -> f64,
) -> Vec<u8> {
    // Pass 1: Horizontal (sw x sh -> dw x sh) in f64
    let mut temp = vec![0.0f64; (dw as usize) * (sh as usize) * 4];
    let x_scale = sw as f64 / dw as f64;
    let x_support = if x_scale > 1.0 {
        radius * x_scale
    } else {
        radius
    };
    let x_inv_scale = if x_scale > 1.0 { 1.0 / x_scale } else { 1.0 };

    for dx in 0..dw as usize {
        let center = (dx as f64 + 0.5) * x_scale - 0.5;
        let left = (center - x_support).floor() as i64;
        let right = (center + x_support).ceil() as i64;
        let mut weights = Vec::with_capacity((right - left + 1).max(1) as usize);
        let mut w_sum = 0.0;
        for sx in left..=right {
            let w = kernel((sx as f64 - center) * x_inv_scale);
            if w != 0.0 {
                let clamped = sx.clamp(0, sw as i64 - 1) as usize;
                weights.push((clamped, w));
                w_sum += w;
            }
        }
        let norm = if w_sum.abs() > 1e-12 { 1.0 / w_sum } else { 1.0 };
        for sy in 0..sh as usize {
            let mut acc = [0.0f64; 4];
            for &(sx, w) in &weights {
                let si = (sy * sw as usize + sx) * 4;
                let nw = w * norm;
                acc[0] += src[si] as f64 * nw;
                acc[1] += src[si + 1] as f64 * nw;
                acc[2] += src[si + 2] as f64 * nw;
                acc[3] += src[si + 3] as f64 * nw;
            }
            let ti = (sy * dw as usize + dx) * 4;
            temp[ti..ti + 4].copy_from_slice(&acc);
        }
    }

    // Pass 2: Vertical (dw x sh -> dw x dh)
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    let y_scale = sh as f64 / dh as f64;
    let y_support = if y_scale > 1.0 {
        radius * y_scale
    } else {
        radius
    };
    let y_inv_scale = if y_scale > 1.0 { 1.0 / y_scale } else { 1.0 };

    for dy in 0..dh as usize {
        let center = (dy as f64 + 0.5) * y_scale - 0.5;
        let top = (center - y_support).floor() as i64;
        let bot = (center + y_support).ceil() as i64;
        let mut weights = Vec::with_capacity((bot - top + 1).max(1) as usize);
        let mut w_sum = 0.0;
        for sy in top..=bot {
            let w = kernel((sy as f64 - center) * y_inv_scale);
            if w != 0.0 {
                let clamped = sy.clamp(0, sh as i64 - 1) as usize;
                weights.push((clamped, w));
                w_sum += w;
            }
        }
        let norm = if w_sum.abs() > 1e-12 { 1.0 / w_sum } else { 1.0 };
        for dx in 0..dw as usize {
            let mut acc = [0.0f64; 4];
            for &(sy, w) in &weights {
                let ti = (sy * dw as usize + dx) * 4;
                let nw = w * norm;
                acc[0] += temp[ti] * nw;
                acc[1] += temp[ti + 1] * nw;
                acc[2] += temp[ti + 2] * nw;
                acc[3] += temp[ti + 3] * nw;
            }
            let di = (dy * dw as usize + dx) * 4;
            dst[di] = acc[0].round().clamp(0.0, 255.0) as u8;
            dst[di + 1] = acc[1].round().clamp(0.0, 255.0) as u8;
            dst[di + 2] = acc[2].round().clamp(0.0, 255.0) as u8;
            dst[di + 3] = acc[3].round().clamp(0.0, 255.0) as u8;
        }
    }
    dst
}

/// RGBA color value used by `OffscreenCanvas2DContext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses CSS hex (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`), `rgb(...)`, `rgba(...)`,
    /// or common CSS named colors.
    pub fn parse_css(input: &str) -> Option<Self> {
        let s = input.trim().to_ascii_lowercase();
        if let Some(hex) = s.strip_prefix('#') {
            return match hex.len() {
                3 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                    Some(Self::new(r, g, b, 255))
                }
                4 => {
                    let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                    let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                    let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                    let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
                    Some(Self::new(r, g, b, a))
                }
                6 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    Some(Self::new(r, g, b, 255))
                }
                8 => {
                    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                    let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                    Some(Self::new(r, g, b, a))
                }
                _ => None,
            };
        }
        if let Some(inner) = s
            .strip_prefix("rgba(")
            .or_else(|| s.strip_prefix("rgb("))
            .and_then(|t| t.strip_suffix(')'))
        {
            let parts: Vec<&str> = inner
                .split([',', '/', ' '])
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .collect();
            if parts.len() == 3 || parts.len() == 4 {
                let r = parts[0].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
                let g = parts[1].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
                let b = parts[2].parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8;
                let a = if parts.len() == 4 {
                    let af = parts[3].parse::<f64>().ok()?;
                    if af <= 1.0 {
                        (af * 255.0).round().clamp(0.0, 255.0) as u8
                    } else {
                        af.round().clamp(0.0, 255.0) as u8
                    }
                } else {
                    255
                };
                return Some(Self::new(r, g, b, a));
            }
        }
        match s.as_str() {
            "transparent" => Some(Self::TRANSPARENT),
            "black" => Some(Self::BLACK),
            "white" => Some(Self::WHITE),
            "red" => Some(Self::new(255, 0, 0, 255)),
            "green" => Some(Self::new(0, 128, 0, 255)),
            "lime" => Some(Self::new(0, 255, 0, 255)),
            "blue" => Some(Self::new(0, 0, 255, 255)),
            "yellow" => Some(Self::new(255, 255, 0, 255)),
            "cyan" | "aqua" => Some(Self::new(0, 255, 255, 255)),
            "magenta" | "fuchsia" => Some(Self::new(255, 0, 255, 255)),
            "gray" | "grey" => Some(Self::new(128, 128, 128, 255)),
            "orange" => Some(Self::new(255, 165, 0, 255)),
            "purple" => Some(Self::new(128, 0, 128, 255)),
            _ => None,
        }
    }
}

/// Color stop for linear/radial canvas gradients.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub offset: f64,
    pub color: RgbaColor,
}

/// Linear gradient definition for `OffscreenCanvas2DContext`.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasLinearGradient {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub stops: Vec<GradientStop>,
}

impl CanvasLinearGradient {
    pub fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self {
            x0,
            y0,
            x1,
            y1,
            stops: Vec::new(),
        }
    }

    pub fn add_color_stop(&mut self, offset: f64, color: RgbaColor) {
        self.stops.push(GradientStop {
            offset: offset.clamp(0.0, 1.0),
            color,
        });
        self.stops
            .sort_by(|a, b| a.offset.total_cmp(&b.offset));
    }

    pub fn sample(&self, x: f64, y: f64) -> RgbaColor {
        let dx = self.x1 - self.x0;
        let dy = self.y1 - self.y0;
        let len_sq = dx * dx + dy * dy;
        if len_sq < 1e-12 {
            return sample_stops(&self.stops, 0.0);
        }
        let t = (((x - self.x0) * dx + (y - self.y0) * dy) / len_sq).clamp(0.0, 1.0);
        sample_stops(&self.stops, t)
    }
}

/// Radial gradient definition for `OffscreenCanvas2DContext`.
#[derive(Debug, Clone, PartialEq)]
pub struct CanvasRadialGradient {
    pub x0: f64,
    pub y0: f64,
    pub r0: f64,
    pub x1: f64,
    pub y1: f64,
    pub r1: f64,
    pub stops: Vec<GradientStop>,
}

impl CanvasRadialGradient {
    pub fn new(x0: f64, y0: f64, r0: f64, x1: f64, y1: f64, r1: f64) -> Self {
        Self {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops: Vec::new(),
        }
    }

    pub fn add_color_stop(&mut self, offset: f64, color: RgbaColor) {
        self.stops.push(GradientStop {
            offset: offset.clamp(0.0, 1.0),
            color,
        });
        self.stops
            .sort_by(|a, b| a.offset.total_cmp(&b.offset));
    }

    pub fn sample(&self, x: f64, y: f64) -> RgbaColor {
        let dist = ((x - self.x1).powi(2) + (y - self.y1).powi(2)).sqrt();
        let denom = (self.r1 - self.r0).max(1e-9);
        let t = ((dist - self.r0) / denom).clamp(0.0, 1.0);
        sample_stops(&self.stops, t)
    }
}

fn sample_stops(stops: &[GradientStop], t: f64) -> RgbaColor {
    if stops.is_empty() {
        return RgbaColor::TRANSPARENT;
    }
    if t <= stops[0].offset || stops.len() == 1 {
        return stops[0].color;
    }
    let last = stops[stops.len() - 1];
    if t >= last.offset {
        return last.color;
    }
    for pair in stops.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if t >= a.offset && t <= b.offset {
            let span = (b.offset - a.offset).max(1e-12);
            let f = (t - a.offset) / span;
            return RgbaColor::new(
                (a.color.r as f64 + (b.color.r as f64 - a.color.r as f64) * f).round() as u8,
                (a.color.g as f64 + (b.color.g as f64 - a.color.g as f64) * f).round() as u8,
                (a.color.b as f64 + (b.color.b as f64 - a.color.b as f64) * f).round() as u8,
                (a.color.a as f64 + (b.color.a as f64 - a.color.a as f64) * f).round() as u8,
            );
        }
    }
    last.color
}

/// Fill or stroke paint style for `OffscreenCanvas2DContext`.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasStyle {
    Solid(RgbaColor),
    LinearGradient(CanvasLinearGradient),
    RadialGradient(CanvasRadialGradient),
}

impl CanvasStyle {
    fn sample(&self, x: f64, y: f64) -> RgbaColor {
        match self {
            Self::Solid(c) => *c,
            Self::LinearGradient(g) => g.sample(x, y),
            Self::RadialGradient(g) => g.sample(x, y),
        }
    }
}

/// Compositing and blend modes for `OffscreenCanvas2DContext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlobalCompositeOperation {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
}

/// Fill winding rule for path filling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CanvasFillRule {
    #[default]
    NonZero,
    EvenOdd,
}

#[derive(Debug, Clone)]
struct Canvas2DState {
    transform: DomMatrix,
    fill_style: CanvasStyle,
    stroke_style: CanvasStyle,
    global_alpha: f64,
    composite: GlobalCompositeOperation,
    line_width: f64,
    clip_rect: Option<DomRect>,
}

impl Default for Canvas2DState {
    fn default() -> Self {
        Self {
            transform: DomMatrix::identity(),
            fill_style: CanvasStyle::Solid(RgbaColor::BLACK),
            stroke_style: CanvasStyle::Solid(RgbaColor::BLACK),
            global_alpha: 1.0,
            composite: GlobalCompositeOperation::SourceOver,
            line_width: 1.0,
            clip_rect: None,
        }
    }
}

/// Offscreen 2D raster surface (`OffscreenCanvas`) supporting zero-copy
/// `transferToImageBitmap()` transfer.
#[derive(Debug, Clone)]
pub struct OffscreenCanvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    state: Canvas2DState,
    state_stack: Vec<Canvas2DState>,
    subpaths: Vec<Vec<(f64, f64)>>,
}

impl OffscreenCanvas {
    /// Creates a new `OffscreenCanvas` initialized to transparent black.
    pub fn new(width: u32, height: u32) -> Result<Self, ImageBitmapError> {
        if width == 0 || height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(ImageBitmapError::InvalidDimensions)?;
        Ok(Self {
            width,
            height,
            pixels: vec![0u8; len],
            state: Canvas2DState::default(),
            state_stack: Vec::new(),
            subpaths: Vec::new(),
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Resizes the canvas, clearing its pixel buffer and resetting 2D context state per spec.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), ImageBitmapError> {
        if width == 0 || height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(ImageBitmapError::InvalidDimensions)?;
        self.width = width;
        self.height = height;
        self.pixels = vec![0u8; len];
        self.state = Canvas2DState::default();
        self.state_stack.clear();
        self.subpaths.clear();
        Ok(())
    }

    /// Returns a 2D rendering context bound to this `OffscreenCanvas`.
    pub fn get_context_2d(&mut self) -> OffscreenCanvas2DContext<'_> {
        OffscreenCanvas2DContext { canvas: self }
    }

    /// Zero-copy ownership transfer (`OffscreenCanvas.prototype.transferToImageBitmap()`).
    ///
    /// Moves the internal pixel `Vec<u8>` directly into the returned `ImageBitmap`
    /// without cloning, and allocates a fresh transparent buffer of the same size
    /// for subsequent drawing on this `OffscreenCanvas`.
    pub fn transfer_to_image_bitmap(&mut self) -> Result<ImageBitmap, ImageBitmapError> {
        if self.width == 0 || self.height == 0 {
            return Err(ImageBitmapError::InvalidDimensions);
        }
        let len = (self.width as usize) * (self.height as usize) * 4;
        let transferred_pixels = std::mem::replace(&mut self.pixels, vec![0u8; len]);
        ImageBitmap::from_rgba(self.width, self.height, transferred_pixels, false)
    }

    /// Returns the raw RGBA8888 backing buffer.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

/// 2D rendering context for `OffscreenCanvas` (`OffscreenCanvasRenderingContext2D`).
pub struct OffscreenCanvas2DContext<'a> {
    canvas: &'a mut OffscreenCanvas,
}

impl<'a> OffscreenCanvas2DContext<'a> {
    pub fn width(&self) -> u32 {
        self.canvas.width
    }

    pub fn height(&self) -> u32 {
        self.canvas.height
    }

    /// Pushes the current drawing state onto the state stack.
    pub fn save(&mut self) {
        self.canvas.state_stack.push(self.canvas.state.clone());
    }

    /// Pops the most recently saved drawing state.
    pub fn restore(&mut self) {
        if let Some(prev) = self.canvas.state_stack.pop() {
            self.canvas.state = prev;
        }
    }

    pub fn set_fill_color(&mut self, color: RgbaColor) {
        self.canvas.state.fill_style = CanvasStyle::Solid(color);
    }

    pub fn set_fill_style(&mut self, style: CanvasStyle) {
        self.canvas.state.fill_style = style;
    }

    pub fn set_stroke_color(&mut self, color: RgbaColor) {
        self.canvas.state.stroke_style = CanvasStyle::Solid(color);
    }

    pub fn set_stroke_style(&mut self, style: CanvasStyle) {
        self.canvas.state.stroke_style = style;
    }

    pub fn set_global_alpha(&mut self, alpha: f64) {
        if alpha.is_finite() && (0.0..=1.0).contains(&alpha) {
            self.canvas.state.global_alpha = alpha;
        }
    }

    pub fn set_global_composite_operation(&mut self, op: GlobalCompositeOperation) {
        self.canvas.state.composite = op;
    }

    pub fn set_line_width(&mut self, width: f64) {
        if width.is_finite() && width > 0.0 {
            self.canvas.state.line_width = width;
        }
    }

    pub fn set_clip_rect(&mut self, rect: Option<DomRect>) {
        self.canvas.state.clip_rect = rect;
    }

    pub fn reset_transform(&mut self) {
        self.canvas.state.transform = DomMatrix::identity();
    }

    pub fn get_transform(&self) -> DomMatrix {
        self.canvas.state.transform
    }

    pub fn set_transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        self.canvas.state.transform = DomMatrix::from_2d(a, b, c, d, e, f);
    }

    pub fn transform(&mut self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        let m = DomMatrixReadOnly::from_2d(a, b, c, d, e, f);
        self.canvas.state.transform.multiply_self(&m);
    }

    pub fn translate(&mut self, tx: f64, ty: f64) {
        self.canvas.state.transform.translate_self(tx, ty, 0.0);
    }

    pub fn scale(&mut self, sx: f64, sy: f64) {
        self.canvas
            .state
            .transform
            .scale_self(sx, sy, 1.0, 0.0, 0.0, 0.0);
    }

    pub fn rotate(&mut self, radians: f64) {
        self.canvas
            .state
            .transform
            .rotate_self(0.0, 0.0, radians.to_degrees());
    }

    /// Clears a rectangle to transparent black.
    pub fn clear_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let poly = self.transformed_rect_polygon(x, y, w, h);
        self.rasterize_polygon(&poly, CanvasFillRule::NonZero, true);
    }

    /// Fills a rectangle using the current `fill_style`, transform, alpha, and composite op.
    pub fn fill_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let poly = self.transformed_rect_polygon(x, y, w, h);
        self.rasterize_polygon(&poly, CanvasFillRule::NonZero, false);
    }

    /// Strokes a rectangle outline.
    pub fn stroke_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let poly = self.transformed_rect_polygon(x, y, w, h);
        for i in 0..4 {
            let p0 = poly[i];
            let p1 = poly[(i + 1) % 4];
            self.stroke_segment(p0, p1);
        }
    }

    /// Resets the current path.
    pub fn begin_path(&mut self) {
        self.canvas.subpaths.clear();
    }

    /// Starts a new subpath at `(x, y)`.
    pub fn move_to(&mut self, x: f64, y: f64) {
        let pt = self.transform_xy(x, y);
        self.canvas.subpaths.push(vec![pt]);
    }

    /// Adds a straight line segment to `(x, y)`.
    pub fn line_to(&mut self, x: f64, y: f64) {
        let pt = self.transform_xy(x, y);
        if let Some(sub) = self.canvas.subpaths.last_mut() {
            sub.push(pt);
        } else {
            self.canvas.subpaths.push(vec![pt]);
        }
    }

    /// Adds a quadratic Bezier curve from the current point to `(x, y)` via `(cpx, cpy)`.
    pub fn quadratic_curve_to(&mut self, cpx: f64, cpy: f64, x: f64, y: f64) {
        let p0 = self
            .canvas
            .subpaths
            .last()
            .and_then(|s| s.last().copied())
            .unwrap_or_else(|| self.transform_xy(cpx, cpy));
        let p1 = self.transform_xy(cpx, cpy);
        let p2 = self.transform_xy(x, y);
        let steps = 16;
        if self.canvas.subpaths.is_empty() {
            self.canvas.subpaths.push(vec![p0]);
        }
        let sub = self.canvas.subpaths.last_mut().expect("non-empty subpaths");
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let inv = 1.0 - t;
            let px = inv * inv * p0.0 + 2.0 * inv * t * p1.0 + t * t * p2.0;
            let py = inv * inv * p0.1 + 2.0 * inv * t * p1.1 + t * t * p2.1;
            sub.push((px, py));
        }
    }

    /// Adds a cubic Bezier curve from the current point to `(x, y)`.
    pub fn bezier_curve_to(
        &mut self,
        cp1x: f64,
        cp1y: f64,
        cp2x: f64,
        cp2y: f64,
        x: f64,
        y: f64,
    ) {
        let p0 = self
            .canvas
            .subpaths
            .last()
            .and_then(|s| s.last().copied())
            .unwrap_or_else(|| self.transform_xy(cp1x, cp1y));
        let p1 = self.transform_xy(cp1x, cp1y);
        let p2 = self.transform_xy(cp2x, cp2y);
        let p3 = self.transform_xy(x, y);
        let steps = 24;
        if self.canvas.subpaths.is_empty() {
            self.canvas.subpaths.push(vec![p0]);
        }
        let sub = self.canvas.subpaths.last_mut().expect("non-empty subpaths");
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let inv = 1.0 - t;
            let px = inv.powi(3) * p0.0
                + 3.0 * inv * inv * t * p1.0
                + 3.0 * inv * t * t * p2.0
                + t.powi(3) * p3.0;
            let py = inv.powi(3) * p0.1
                + 3.0 * inv * inv * t * p1.1
                + 3.0 * inv * t * t * p2.1
                + t.powi(3) * p3.1;
            sub.push((px, py));
        }
    }

    /// Adds a circular arc centered at `(cx, cy)`.
    pub fn arc(
        &mut self,
        cx: f64,
        cy: f64,
        radius: f64,
        start_angle: f64,
        end_angle: f64,
        counterclockwise: bool,
    ) {
        if radius < 0.0 {
            return;
        }
        let mut sweep = end_angle - start_angle;
        if counterclockwise {
            if sweep >= 0.0 {
                sweep = (sweep % std::f64::consts::TAU) - std::f64::consts::TAU;
            }
        } else if sweep <= 0.0 {
            sweep = (sweep % std::f64::consts::TAU) + std::f64::consts::TAU;
        }
        let steps = ((sweep.abs() * radius.max(4.0) / 2.0).ceil() as usize).clamp(8, 128);
        for i in 0..=steps {
            let ang = start_angle + sweep * (i as f64 / steps as f64);
            let px = cx + radius * ang.cos();
            let py = cy + radius * ang.sin();
            if i == 0 && self.canvas.subpaths.is_empty() {
                self.move_to(px, py);
            } else {
                self.line_to(px, py);
            }
        }
    }

    /// Closes the current subpath back to its starting point.
    pub fn close_path(&mut self) {
        if let Some(sub) = self.canvas.subpaths.last_mut()
            && sub.len() >= 2
        {
            let first = sub[0];
            sub.push(first);
        }
    }

    /// Fills all current subpaths using `rule`.
    pub fn fill(&mut self, rule: CanvasFillRule) {
        let subpaths = self.canvas.subpaths.clone();
        for poly in &subpaths {
            if poly.len() >= 3 {
                self.rasterize_polygon(poly, rule, false);
            }
        }
    }

    /// Strokes all current subpaths.
    pub fn stroke(&mut self) {
        let subpaths = self.canvas.subpaths.clone();
        for poly in &subpaths {
            for seg in poly.windows(2) {
                self.stroke_segment(seg[0], seg[1]);
            }
        }
    }

    /// Draws an `ImageBitmap` onto the canvas at `(dx, dy)`.
    pub fn draw_image_bitmap(
        &mut self,
        bitmap: &ImageBitmap,
        dx: f64,
        dy: f64,
    ) -> Result<(), ImageBitmapError> {
        if bitmap.is_closed() {
            return Err(ImageBitmapError::ClosedBitmap);
        }
        self.draw_image_bitmap_scaled(
            bitmap,
            0.0,
            0.0,
            bitmap.width as f64,
            bitmap.height as f64,
            dx,
            dy,
            bitmap.width as f64,
            bitmap.height as f64,
        )
    }

    /// Draws a cropped and scaled `ImageBitmap` onto the canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_image_bitmap_scaled(
        &mut self,
        bitmap: &ImageBitmap,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> Result<(), ImageBitmapError> {
        if bitmap.is_closed() {
            return Err(ImageBitmapError::ClosedBitmap);
        }
        if dw.abs() < 1e-9 || dh.abs() < 1e-9 || sw.abs() < 1e-9 || sh.abs() < 1e-9 {
            return Ok(());
        }
        let inv = self.canvas.state.transform.inverse();
        let corners = self.transformed_rect_polygon(dx, dy, dw, dh);
        let min_x = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::INFINITY, f64::min)
            .floor()
            .max(0.0) as u32;
        let max_x = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
            .min(self.canvas.width as f64) as u32;
        let min_y = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::INFINITY, f64::min)
            .floor()
            .max(0.0) as u32;
        let max_y = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
            .min(self.canvas.height as f64) as u32;

        for py in min_y..max_y {
            for px in min_x..max_x {
                let local = inv.transform_point(&DomPointReadOnly::from_2d(
                    px as f64 + 0.5,
                    py as f64 + 0.5,
                ));
                let u = (local.x - dx) / dw;
                let v = (local.y - dy) / dh;
                if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
                    continue;
                }
                let src_x = (sx + u * sw).floor() as i64;
                let src_y = (sy + v * sh).floor() as i64;
                if src_x < 0
                    || src_y < 0
                    || src_x >= bitmap.width as i64
                    || src_y >= bitmap.height as i64
                {
                    continue;
                }
                if let Some(mut rgba) = bitmap.get_pixel(src_x as u32, src_y as u32) {
                    if bitmap.is_premultiplied() && rgba[3] > 0 && rgba[3] < 255 {
                        let a = rgba[3] as u32;
                        rgba[0] = ((rgba[0] as u32 * 255 + a / 2) / a).min(255) as u8;
                        rgba[1] = ((rgba[1] as u32 * 255 + a / 2) / a).min(255) as u8;
                        rgba[2] = ((rgba[2] as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                    self.blend_pixel(
                        px,
                        py,
                        RgbaColor::new(rgba[0], rgba[1], rgba[2], rgba[3]),
                    );
                }
            }
        }
        Ok(())
    }

    /// Creates a blank `ImageData`.
    pub fn create_image_data(&self, width: u32, height: u32) -> Result<ImageData, ImageBitmapError> {
        ImageData::new(width, height)
    }

    /// Reads a region of pixels from the canvas.
    pub fn get_image_data(
        &self,
        sx: i32,
        sy: i32,
        sw: u32,
        sh: u32,
    ) -> Result<ImageData, ImageBitmapError> {
        let mut out = ImageData::new(sw, sh)?;
        for dy in 0..sh {
            let cy = sy + dy as i32;
            if cy < 0 || cy >= self.canvas.height as i32 {
                continue;
            }
            for dx in 0..sw {
                let cx = sx + dx as i32;
                if cx < 0 || cx >= self.canvas.width as i32 {
                    continue;
                }
                let si = ((cy as usize) * (self.canvas.width as usize) + (cx as usize)) * 4;
                let di = ((dy as usize) * (sw as usize) + (dx as usize)) * 4;
                out.data[di..di + 4].copy_from_slice(&self.canvas.pixels[si..si + 4]);
            }
        }
        Ok(out)
    }

    /// Writes `ImageData` directly onto the canvas at `(dx, dy)` (bypassing transforms/compositing per spec).
    pub fn put_image_data(&mut self, data: &ImageData, dx: i32, dy: i32) {
        for sy in 0..data.height {
            let cy = dy + sy as i32;
            if cy < 0 || cy >= self.canvas.height as i32 {
                continue;
            }
            for sx in 0..data.width {
                let cx = dx + sx as i32;
                if cx < 0 || cx >= self.canvas.width as i32 {
                    continue;
                }
                let si = ((sy as usize) * (data.width as usize) + (sx as usize)) * 4;
                let di = ((cy as usize) * (self.canvas.width as usize) + (cx as usize)) * 4;
                self.canvas.pixels[di..di + 4].copy_from_slice(&data.data[si..si + 4]);
            }
        }
    }

    fn transform_xy(&self, x: f64, y: f64) -> (f64, f64) {
        let p = self
            .canvas
            .state
            .transform
            .transform_point(&DomPointReadOnly::from_2d(x, y));
        (p.x, p.y)
    }

    fn transformed_rect_polygon(&self, x: f64, y: f64, w: f64, h: f64) -> Vec<(f64, f64)> {
        vec![
            self.transform_xy(x, y),
            self.transform_xy(x + w, y),
            self.transform_xy(x + w, y + h),
            self.transform_xy(x, y + h),
        ]
    }

    fn rasterize_polygon(&mut self, poly: &[(f64, f64)], rule: CanvasFillRule, clear: bool) {
        if poly.len() < 3 {
            return;
        }
        let min_y = poly
            .iter()
            .map(|p| p.1)
            .fold(f64::INFINITY, f64::min)
            .floor()
            .max(0.0) as u32;
        let max_y = poly
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
            .min(self.canvas.height as f64) as u32;
        let min_x = poly
            .iter()
            .map(|p| p.0)
            .fold(f64::INFINITY, f64::min)
            .floor()
            .max(0.0) as u32;
        let max_x = poly
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max)
            .ceil()
            .min(self.canvas.width as f64) as u32;

        for py in min_y..max_y {
            let cy = py as f64 + 0.5;
            for px in min_x..max_x {
                let cx = px as f64 + 0.5;
                if point_in_polygon(cx, cy, poly, rule) {
                    if clear {
                        self.clear_pixel(px, py);
                    } else {
                        let color = self.canvas.state.fill_style.sample(cx, cy);
                        self.blend_pixel(px, py, color);
                    }
                }
            }
        }
    }

    fn stroke_segment(&mut self, p0: (f64, f64), p1: (f64, f64)) {
        let half_w = (self.canvas.state.line_width * 0.5).max(0.5);
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len_sq = dx * dx + dy * dy;
        let min_x = (p0.0.min(p1.0) - half_w - 1.0).floor().max(0.0) as u32;
        let max_x = (p0.0.max(p1.0) + half_w + 1.0)
            .ceil()
            .min(self.canvas.width as f64) as u32;
        let min_y = (p0.1.min(p1.1) - half_w - 1.0).floor().max(0.0) as u32;
        let max_y = (p0.1.max(p1.1) + half_w + 1.0)
            .ceil()
            .min(self.canvas.height as f64) as u32;

        for py in min_y..max_y {
            let cy = py as f64 + 0.5;
            for px in min_x..max_x {
                let cx = px as f64 + 0.5;
                let dist = if len_sq < 1e-12 {
                    ((cx - p0.0).powi(2) + (cy - p0.1).powi(2)).sqrt()
                } else {
                    let t = (((cx - p0.0) * dx + (cy - p0.1) * dy) / len_sq).clamp(0.0, 1.0);
                    let proj_x = p0.0 + t * dx;
                    let proj_y = p0.1 + t * dy;
                    ((cx - proj_x).powi(2) + (cy - proj_y).powi(2)).sqrt()
                };
                if dist <= half_w {
                    let color = self.canvas.state.stroke_style.sample(cx, cy);
                    self.blend_pixel(px, py, color);
                }
            }
        }
    }

    fn clear_pixel(&mut self, x: u32, y: u32) {
        if x >= self.canvas.width || y >= self.canvas.height {
            return;
        }
        if let Some(clip) = self.canvas.state.clip_rect
            && !clip.as_readonly().contains_point(x as f64 + 0.5, y as f64 + 0.5)
        {
            return;
        }
        let idx = ((y as usize) * (self.canvas.width as usize) + (x as usize)) * 4;
        self.canvas.pixels[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
    }

    fn blend_pixel(&mut self, x: u32, y: u32, src_color: RgbaColor) {
        if x >= self.canvas.width || y >= self.canvas.height {
            return;
        }
        if let Some(clip) = self.canvas.state.clip_rect
            && !clip.as_readonly().contains_point(x as f64 + 0.5, y as f64 + 0.5)
        {
            return;
        }
        let idx = ((y as usize) * (self.canvas.width as usize) + (x as usize)) * 4;
        let sa = (src_color.a as f64 / 255.0) * self.canvas.state.global_alpha;
        let sr = src_color.r as f64 / 255.0;
        let sg = src_color.g as f64 / 255.0;
        let sb = src_color.b as f64 / 255.0;

        let dr = self.canvas.pixels[idx] as f64 / 255.0;
        let dg = self.canvas.pixels[idx + 1] as f64 / 255.0;
        let db = self.canvas.pixels[idx + 2] as f64 / 255.0;
        let da = self.canvas.pixels[idx + 3] as f64 / 255.0;

        let (or, og, ob, oa) = composite_rgba(
            (sr, sg, sb, sa),
            (dr, dg, db, da),
            self.canvas.state.composite,
        );
        self.canvas.pixels[idx] = (or * 255.0).round().clamp(0.0, 255.0) as u8;
        self.canvas.pixels[idx + 1] = (og * 255.0).round().clamp(0.0, 255.0) as u8;
        self.canvas.pixels[idx + 2] = (ob * 255.0).round().clamp(0.0, 255.0) as u8;
        self.canvas.pixels[idx + 3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

fn point_in_polygon(x: f64, y: f64, poly: &[(f64, f64)], rule: CanvasFillRule) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    match rule {
        CanvasFillRule::EvenOdd => {
            let mut inside = false;
            let mut j = n - 1;
            for i in 0..n {
                let (xi, yi) = poly[i];
                let (xj, yj) = poly[j];
                if ((yi > y) != (yj > y)) && (x < (xj - xi) * (y - yi) / (yj - yi) + xi) {
                    inside = !inside;
                }
                j = i;
            }
            inside
        }
        CanvasFillRule::NonZero => {
            let mut winding = 0i32;
            for i in 0..n {
                let (x0, y0) = poly[i];
                let (x1, y1) = poly[(i + 1) % n];
                if y0 <= y {
                    if y1 > y && ((x1 - x0) * (y - y0) - (x - x0) * (y1 - y0)) > 0.0 {
                        winding += 1;
                    }
                } else if y1 <= y && ((x1 - x0) * (y - y0) - (x - x0) * (y1 - y0)) < 0.0 {
                    winding -= 1;
                }
            }
            winding != 0
        }
    }
}

fn composite_rgba(
    src: (f64, f64, f64, f64),
    dst: (f64, f64, f64, f64),
    op: GlobalCompositeOperation,
) -> (f64, f64, f64, f64) {
    let (sr, sg, sb, sa) = src;
    let (dr, dg, db, da) = dst;
    let (sp_r, sp_g, sp_b) = (sr * sa, sg * sa, sb * sa);
    let (dp_r, dp_g, dp_b) = (dr * da, dg * da, db * da);

    let (op_r, op_g, op_b, oa) = match op {
        GlobalCompositeOperation::Copy => (sp_r, sp_g, sp_b, sa),
        GlobalCompositeOperation::SourceOver => (
            sp_r + dp_r * (1.0 - sa),
            sp_g + dp_g * (1.0 - sa),
            sp_b + dp_b * (1.0 - sa),
            sa + da * (1.0 - sa),
        ),
        GlobalCompositeOperation::SourceIn => (sp_r * da, sp_g * da, sp_b * da, sa * da),
        GlobalCompositeOperation::SourceOut => (
            sp_r * (1.0 - da),
            sp_g * (1.0 - da),
            sp_b * (1.0 - da),
            sa * (1.0 - da),
        ),
        GlobalCompositeOperation::SourceAtop => (
            sp_r * da + dp_r * (1.0 - sa),
            sp_g * da + dp_g * (1.0 - sa),
            sp_b * da + dp_b * (1.0 - sa),
            da,
        ),
        GlobalCompositeOperation::DestinationOver => (
            dp_r + sp_r * (1.0 - da),
            dp_g + sp_g * (1.0 - da),
            dp_b + sp_b * (1.0 - da),
            da + sa * (1.0 - da),
        ),
        GlobalCompositeOperation::DestinationIn => (dp_r * sa, dp_g * sa, dp_b * sa, da * sa),
        GlobalCompositeOperation::DestinationOut => (
            dp_r * (1.0 - sa),
            dp_g * (1.0 - sa),
            dp_b * (1.0 - sa),
            da * (1.0 - sa),
        ),
        GlobalCompositeOperation::DestinationAtop => (
            dp_r * sa + sp_r * (1.0 - da),
            dp_g * sa + sp_g * (1.0 - da),
            dp_b * sa + sp_b * (1.0 - da),
            sa,
        ),
        GlobalCompositeOperation::Lighter => (
            (sp_r + dp_r).min(1.0),
            (sp_g + dp_g).min(1.0),
            (sp_b + dp_b).min(1.0),
            (sa + da).min(1.0),
        ),
        GlobalCompositeOperation::Xor => (
            sp_r * (1.0 - da) + dp_r * (1.0 - sa),
            sp_g * (1.0 - da) + dp_g * (1.0 - sa),
            sp_b * (1.0 - da) + dp_b * (1.0 - sa),
            sa * (1.0 - da) + da * (1.0 - sa),
        ),
        GlobalCompositeOperation::Multiply => {
            let br = sr * dr;
            let bg = sg * dg;
            let bb = sb * db;
            (
                (1.0 - da) * sp_r + (1.0 - sa) * dp_r + sa * da * br,
                (1.0 - da) * sp_g + (1.0 - sa) * dp_g + sa * da * bg,
                (1.0 - da) * sp_b + (1.0 - sa) * dp_b + sa * da * bb,
                sa + da - sa * da,
            )
        }
        GlobalCompositeOperation::Screen => {
            let br = sr + dr - sr * dr;
            let bg = sg + dg - sg * dg;
            let bb = sb + db - sb * db;
            (
                (1.0 - da) * sp_r + (1.0 - sa) * dp_r + sa * da * br,
                (1.0 - da) * sp_g + (1.0 - sa) * dp_g + sa * da * bg,
                (1.0 - da) * sp_b + (1.0 - sa) * dp_b + sa * da * bb,
                sa + da - sa * da,
            )
        }
    };

    if oa <= 1e-12 {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (
            (op_r / oa).clamp(0.0, 1.0),
            (op_g / oa).clamp(0.0, 1.0),
            (op_b / oa).clamp(0.0, 1.0),
            oa.clamp(0.0, 1.0),
        )
    }
}

// ============================================================================
// PART 3: F-11 — WHATWG Streams & Pure-Rust Compression (DEFLATE / GZIP / ZLIB)
// ============================================================================

/// Chunk payload carried through WHATWG `ReadableStream` / `WritableStream` / `TransformStream`.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamChunk {
    Bytes(Vec<u8>),
    Text(String),
    Number(f64),
}

impl StreamChunk {
    /// Returns the byte length of this chunk for `ByteLengthQueuingStrategy`.
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Bytes(b) => b.len(),
            Self::Text(s) => s.len(),
            Self::Number(_) => 8,
        }
    }

    /// Extracts bytes from `Bytes` or UTF-8 bytes from `Text`.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(b) => Some(b.as_slice()),
            Self::Text(s) => Some(s.as_bytes()),
            Self::Number(_) => None,
        }
    }

    /// Consumes this chunk into a byte vector if byte-representable.
    pub fn into_bytes(self) -> Result<Vec<u8>, StreamError> {
        match self {
            Self::Bytes(b) => Ok(b),
            Self::Text(s) => Ok(s.into_bytes()),
            Self::Number(_) => Err(StreamError::InvalidChunk(
                "expected byte or text chunk, got number".into(),
            )),
        }
    }
}

/// Strategy controlling queue high-water mark and chunk sizing (WHATWG Streams).
pub trait QueuingStrategy: Send {
    fn high_water_mark(&self) -> f64;
    fn size(&self, chunk: &StreamChunk) -> f64;
}

/// WHATWG `ByteLengthQueuingStrategy`: sizes chunks by their byte length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ByteLengthQueuingStrategy {
    pub high_water_mark: f64,
}

impl ByteLengthQueuingStrategy {
    pub fn new(high_water_mark: f64) -> Self {
        Self { high_water_mark }
    }
}

impl QueuingStrategy for ByteLengthQueuingStrategy {
    fn high_water_mark(&self) -> f64 {
        self.high_water_mark
    }

    fn size(&self, chunk: &StreamChunk) -> f64 {
        chunk.byte_len() as f64
    }
}

/// WHATWG `CountQueuingStrategy`: sizes every chunk as `1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountQueuingStrategy {
    pub high_water_mark: f64,
}

impl CountQueuingStrategy {
    pub fn new(high_water_mark: f64) -> Self {
        Self { high_water_mark }
    }
}

impl QueuingStrategy for CountQueuingStrategy {
    fn high_water_mark(&self) -> f64 {
        self.high_water_mark
    }

    fn size(&self, _chunk: &StreamChunk) -> f64 {
        1.0
    }
}

/// Lifecycle state of a WHATWG stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamState {
    Open,
    Closed,
    Errored(String),
}

/// Errors produced by WHATWG Streams and Compression APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    Locked,
    Closed,
    Errored(String),
    InvalidChunk(String),
    CompressionError(String),
    DecompressionError(String),
    InvalidState(String),
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Locked => write!(f, "stream is locked to a reader or writer"),
            Self::Closed => write!(f, "stream is closed"),
            Self::Errored(msg) => write!(f, "stream errored: {msg}"),
            Self::InvalidChunk(msg) => write!(f, "invalid stream chunk: {msg}"),
            Self::CompressionError(msg) => write!(f, "compression error: {msg}"),
            Self::DecompressionError(msg) => write!(f, "decompression error: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid stream state: {msg}"),
        }
    }
}

impl std::error::Error for StreamError {}

/// Options for `ReadableStream::pipe_to` and `pipe_through`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StreamPipeOptions {
    pub prevent_close: bool,
    pub prevent_abort: bool,
    pub prevent_cancel: bool,
}

/// Statistics returned by a completed `pipe_to` operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PipeStats {
    pub chunks_transferred: usize,
    pub bytes_transferred: usize,
}

/// Pull-based underlying source for `ReadableStream`.
pub trait ReadableSource: Send {
    fn pull(&mut self) -> Result<Option<StreamChunk>, StreamError>;
    fn cancel(&mut self, _reason: Option<&str>) {}
}

/// Underlying sink for `WritableStream`.
pub trait WritableSink: Send {
    fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError>;
    fn close(&mut self) -> Result<(), StreamError> {
        Ok(())
    }
    fn abort(&mut self, _reason: Option<&str>) {}
}

/// Built-in sink that collects all written chunks into a byte buffer.
#[derive(Debug, Default)]
pub struct ByteCollectorSink {
    pub buffer: Vec<u8>,
    pub chunk_count: usize,
    pub closed: bool,
    pub aborted_reason: Option<String>,
}

impl ByteCollectorSink {
    pub fn new() -> Self {
        Self::default()
    }
}

impl WritableSink for ByteCollectorSink {
    fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        let bytes = chunk.into_bytes()?;
        self.buffer.extend_from_slice(&bytes);
        self.chunk_count += 1;
        Ok(())
    }

    fn close(&mut self) -> Result<(), StreamError> {
        self.closed = true;
        Ok(())
    }

    fn abort(&mut self, reason: Option<&str>) {
        self.aborted_reason = Some(reason.unwrap_or("aborted").to_string());
    }
}

/// Built-in sink that collects chunks verbatim.
#[derive(Debug, Default)]
pub struct ChunkCollectorSink {
    pub chunks: Vec<StreamChunk>,
    pub closed: bool,
}

impl ChunkCollectorSink {
    pub fn new() -> Self {
        Self::default()
    }
}

impl WritableSink for ChunkCollectorSink {
    fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        self.chunks.push(chunk);
        Ok(())
    }

    fn close(&mut self) -> Result<(), StreamError> {
        self.closed = true;
        Ok(())
    }
}

/// WHATWG `ReadableStream` with queuing strategy, backpressure (`desired_size`),
/// reader locking, `tee()`, `pipe_to()`, and `pipe_through()`.
pub struct ReadableStream {
    queue: VecDeque<(StreamChunk, f64)>,
    queue_total_size: f64,
    strategy: Box<dyn QueuingStrategy>,
    state: StreamState,
    locked: bool,
    source: Option<Box<dyn ReadableSource>>,
}

impl ReadableStream {
    /// Creates a push-based `ReadableStream` with a `CountQueuingStrategy(1)`.
    pub fn new() -> Self {
        Self::with_strategy(Box::new(CountQueuingStrategy::new(1.0)))
    }

    /// Creates a push-based `ReadableStream` with a custom queuing strategy.
    pub fn with_strategy(strategy: Box<dyn QueuingStrategy>) -> Self {
        Self {
            queue: VecDeque::new(),
            queue_total_size: 0.0,
            strategy,
            state: StreamState::Open,
            locked: false,
            source: None,
        }
    }

    /// Creates a pull-based `ReadableStream` backed by a `ReadableSource`.
    pub fn from_source(
        source: Box<dyn ReadableSource>,
        strategy: Box<dyn QueuingStrategy>,
    ) -> Self {
        Self {
            queue: VecDeque::new(),
            queue_total_size: 0.0,
            strategy,
            state: StreamState::Open,
            locked: false,
            source: Some(source),
        }
    }

    /// Creates a pre-populated `ReadableStream` from a list of byte chunks and closes it.
    pub fn from_byte_chunks(chunks: Vec<Vec<u8>>) -> Self {
        let mut s = Self::with_strategy(Box::new(ByteLengthQueuingStrategy::new(65_536.0)));
        for c in chunks {
            let _ = s.enqueue(StreamChunk::Bytes(c));
        }
        s.close();
        s
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn state(&self) -> &StreamState {
        &self.state
    }

    /// Returns the WHATWG `desiredSize` (`highWaterMark - queueTotalSize`),
    /// `Some(0.0)` when closed, or `None` when errored.
    pub fn desired_size(&self) -> Option<f64> {
        match &self.state {
            StreamState::Open => Some(self.strategy.high_water_mark() - self.queue_total_size),
            StreamState::Closed => Some(0.0),
            StreamState::Errored(_) => None,
        }
    }

    /// Enqueues a chunk into the internal queue.
    pub fn enqueue(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        match &self.state {
            StreamState::Open => {
                let sz = self.strategy.size(&chunk).max(0.0);
                self.queue_total_size += sz;
                self.queue.push_back((chunk, sz));
                Ok(())
            }
            StreamState::Closed => Err(StreamError::Closed),
            StreamState::Errored(msg) => Err(StreamError::Errored(msg.clone())),
        }
    }

    /// Marks the stream as closed; remaining queued chunks can still be read.
    pub fn close(&mut self) {
        if self.state == StreamState::Open {
            self.state = StreamState::Closed;
        }
    }

    /// Transitions the stream to the errored state and discards buffered chunks.
    pub fn error(&mut self, reason: impl Into<String>) {
        self.queue.clear();
        self.queue_total_size = 0.0;
        self.state = StreamState::Errored(reason.into());
    }

    /// Cancels the stream and notifies any underlying pull source.
    pub fn cancel(&mut self, reason: Option<&str>) -> Result<(), StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.queue.clear();
        self.queue_total_size = 0.0;
        if let Some(src) = &mut self.source {
            src.cancel(reason);
        }
        self.state = StreamState::Closed;
        Ok(())
    }

    /// Acquires an exclusive `ReadableStreamDefaultReader`, locking the stream until released/dropped.
    pub fn get_reader(&mut self) -> Result<ReadableStreamDefaultReader<'_>, StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.locked = true;
        Ok(ReadableStreamDefaultReader { stream: self })
    }

    /// Reads the next chunk directly (fails if locked to an external reader).
    pub fn read_next(&mut self) -> Result<Option<StreamChunk>, StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.read_internal()
    }

    fn read_internal(&mut self) -> Result<Option<StreamChunk>, StreamError> {
        if let StreamState::Errored(msg) = &self.state {
            return Err(StreamError::Errored(msg.clone()));
        }
        if let Some((chunk, sz)) = self.queue.pop_front() {
            self.queue_total_size = (self.queue_total_size - sz).max(0.0);
            return Ok(Some(chunk));
        }
        if self.state == StreamState::Closed {
            return Ok(None);
        }
        if let Some(src) = &mut self.source {
            match src.pull() {
                Ok(Some(chunk)) => return Ok(Some(chunk)),
                Ok(None) => {
                    self.state = StreamState::Closed;
                    return Ok(None);
                }
                Err(err) => {
                    self.state = StreamState::Errored(err.to_string());
                    return Err(err);
                }
            }
        }
        Ok(None)
    }

    /// Splits this stream into two independent `ReadableStream` branches (`ReadableStream.prototype.tee()`).
    pub fn tee(&mut self) -> Result<(ReadableStream, ReadableStream), StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        let mut branch1 = ReadableStream::with_strategy(Box::new(CountQueuingStrategy::new(
            self.strategy.high_water_mark(),
        )));
        let mut branch2 = ReadableStream::with_strategy(Box::new(CountQueuingStrategy::new(
            self.strategy.high_water_mark(),
        )));
        while let Some(chunk) = self.read_internal()? {
            branch1.enqueue(chunk.clone())?;
            branch2.enqueue(chunk)?;
        }
        branch1.close();
        branch2.close();
        self.state = StreamState::Closed;
        Ok((branch1, branch2))
    }

    /// Pipes all chunks from `self` into `dest` (`ReadableStream.prototype.pipeTo()`).
    pub fn pipe_to(
        &mut self,
        dest: &mut WritableStream,
        options: StreamPipeOptions,
    ) -> Result<PipeStats, StreamError> {
        if self.locked || dest.is_locked() {
            return Err(StreamError::Locked);
        }
        self.locked = true;
        dest.locked = true;
        let mut stats = PipeStats::default();
        let res = (|| -> Result<PipeStats, StreamError> {
            loop {
                match self.read_internal() {
                    Ok(Some(chunk)) => {
                        stats.chunks_transferred += 1;
                        stats.bytes_transferred += chunk.byte_len();
                        if let Err(err) = dest.write_internal(chunk) {
                            if !options.prevent_cancel {
                                if let Some(src) = &mut self.source {
                                    src.cancel(Some(&err.to_string()));
                                }
                                self.state = StreamState::Closed;
                            }
                            return Err(err);
                        }
                    }
                    Ok(None) => {
                        if !options.prevent_close {
                            dest.close_internal()?;
                        }
                        return Ok(stats);
                    }
                    Err(err) => {
                        if !options.prevent_abort {
                            dest.abort_internal(Some(&err.to_string()));
                        }
                        return Err(err);
                    }
                }
            }
        })();
        self.locked = false;
        dest.locked = false;
        res
    }

    /// Pipes `self` through `transform` and returns the transform's readable output
    /// (`ReadableStream.prototype.pipeThrough()`).
    pub fn pipe_through(
        &mut self,
        transform: &mut TransformStream,
        options: StreamPipeOptions,
    ) -> Result<ReadableStream, StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.locked = true;
        let res = (|| -> Result<(), StreamError> {
            loop {
                match self.read_internal() {
                    Ok(Some(chunk)) => {
                        if let Err(err) = transform.write(chunk) {
                            if !options.prevent_cancel {
                                if let Some(src) = &mut self.source {
                                    src.cancel(Some(&err.to_string()));
                                }
                                self.state = StreamState::Closed;
                            }
                            return Err(err);
                        }
                    }
                    Ok(None) => {
                        if !options.prevent_close {
                            transform.close()?;
                        }
                        return Ok(());
                    }
                    Err(err) => {
                        if !options.prevent_abort {
                            transform.abort(Some(&err.to_string()));
                        }
                        return Err(err);
                    }
                }
            }
        })();
        self.locked = false;
        res?;
        Ok(transform.take_readable())
    }

    /// Drains all remaining byte chunks into a single contiguous `Vec<u8>`.
    pub fn collect_bytes(&mut self) -> Result<Vec<u8>, StreamError> {
        let mut out = Vec::new();
        while let Some(chunk) = self.read_next()? {
            out.extend_from_slice(&chunk.into_bytes()?);
        }
        Ok(out)
    }
}

impl Default for ReadableStream {
    fn default() -> Self {
        Self::new()
    }
}

/// Exclusive reader lock for a `ReadableStream`.
pub struct ReadableStreamDefaultReader<'a> {
    stream: &'a mut ReadableStream,
}

impl<'a> ReadableStreamDefaultReader<'a> {
    pub fn read(&mut self) -> Result<Option<StreamChunk>, StreamError> {
        self.stream.read_internal()
    }

    pub fn cancel(self, reason: Option<&str>) -> Result<(), StreamError> {
        self.stream.queue.clear();
        self.stream.queue_total_size = 0.0;
        if let Some(src) = &mut self.stream.source {
            src.cancel(reason);
        }
        self.stream.state = StreamState::Closed;
        Ok(())
    }

    pub fn release_lock(self) {
        // Drop releases the lock.
    }
}

impl Drop for ReadableStreamDefaultReader<'_> {
    fn drop(&mut self) {
        self.stream.locked = false;
    }
}

/// WHATWG `WritableStream` with backpressure (`desired_size`), writer locking, and sink dispatch.
pub struct WritableStream {
    sink: Box<dyn WritableSink>,
    strategy: Box<dyn QueuingStrategy>,
    pending_size: f64,
    state: StreamState,
    locked: bool,
}

impl WritableStream {
    /// Creates a `WritableStream` with a sink and queuing strategy.
    pub fn new(sink: Box<dyn WritableSink>, strategy: Box<dyn QueuingStrategy>) -> Self {
        Self {
            sink,
            strategy,
            pending_size: 0.0,
            state: StreamState::Open,
            locked: false,
        }
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn state(&self) -> &StreamState {
        &self.state
    }

    /// Returns `highWaterMark - pendingSize`, `Some(0.0)` when closed, or `None` when errored.
    pub fn desired_size(&self) -> Option<f64> {
        match &self.state {
            StreamState::Open => Some(self.strategy.high_water_mark() - self.pending_size),
            StreamState::Closed => Some(0.0),
            StreamState::Errored(_) => None,
        }
    }

    /// Returns `true` when backpressure is not active (`desired_size > 0`).
    pub fn ready(&self) -> bool {
        self.desired_size().is_some_and(|d| d > 0.0)
    }

    /// Acquires an exclusive `WritableStreamDefaultWriter`.
    pub fn get_writer(&mut self) -> Result<WritableStreamDefaultWriter<'_>, StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.locked = true;
        Ok(WritableStreamDefaultWriter { stream: self })
    }

    /// Writes a chunk directly (fails if locked).
    pub fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.write_internal(chunk)
    }

    /// Closes the stream (fails if locked).
    pub fn close(&mut self) -> Result<(), StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.close_internal()
    }

    /// Aborts the stream with a reason.
    pub fn abort(&mut self, reason: Option<&str>) -> Result<(), StreamError> {
        if self.locked {
            return Err(StreamError::Locked);
        }
        self.abort_internal(reason);
        Ok(())
    }

    fn write_internal(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        match &self.state {
            StreamState::Open => {
                let sz = self.strategy.size(&chunk).max(0.0);
                self.pending_size += sz;
                let res = self.sink.write(chunk);
                self.pending_size = (self.pending_size - sz).max(0.0);
                if let Err(err) = res {
                    self.state = StreamState::Errored(err.to_string());
                    return Err(err);
                }
                Ok(())
            }
            StreamState::Closed => Err(StreamError::Closed),
            StreamState::Errored(msg) => Err(StreamError::Errored(msg.clone())),
        }
    }

    fn close_internal(&mut self) -> Result<(), StreamError> {
        match &self.state {
            StreamState::Open => {
                if let Err(err) = self.sink.close() {
                    self.state = StreamState::Errored(err.to_string());
                    return Err(err);
                }
                self.state = StreamState::Closed;
                Ok(())
            }
            StreamState::Closed => Ok(()),
            StreamState::Errored(msg) => Err(StreamError::Errored(msg.clone())),
        }
    }

    fn abort_internal(&mut self, reason: Option<&str>) {
        self.sink.abort(reason);
        self.state = StreamState::Errored(reason.unwrap_or("aborted").to_string());
    }
}

/// Exclusive writer lock for a `WritableStream`.
pub struct WritableStreamDefaultWriter<'a> {
    stream: &'a mut WritableStream,
}

impl<'a> WritableStreamDefaultWriter<'a> {
    pub fn desired_size(&self) -> Option<f64> {
        self.stream.desired_size()
    }

    pub fn ready(&self) -> bool {
        self.stream.ready()
    }

    pub fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        self.stream.write_internal(chunk)
    }

    pub fn close(self) -> Result<(), StreamError> {
        self.stream.close_internal()
    }

    pub fn abort(self, reason: Option<&str>) {
        self.stream.abort_internal(reason);
    }

    pub fn release_lock(self) {
        // Drop releases the lock.
    }
}

impl Drop for WritableStreamDefaultWriter<'_> {
    fn drop(&mut self) {
        self.stream.locked = false;
    }
}

/// Transformer callback interface for `TransformStream`.
pub trait StreamTransformer: Send {
    fn transform(
        &mut self,
        chunk: StreamChunk,
        output: &mut ReadableStream,
    ) -> Result<(), StreamError>;

    fn flush(&mut self, _output: &mut ReadableStream) -> Result<(), StreamError> {
        Ok(())
    }
}

/// WHATWG `TransformStream` pairing a writable input side with a readable output side.
pub struct TransformStream {
    transformer: Box<dyn StreamTransformer>,
    readable: ReadableStream,
    writable_state: StreamState,
}

impl TransformStream {
    /// Creates a `TransformStream` using a custom transformer and readable queuing strategy.
    pub fn new(
        transformer: Box<dyn StreamTransformer>,
        readable_strategy: Box<dyn QueuingStrategy>,
    ) -> Self {
        Self {
            transformer,
            readable: ReadableStream::with_strategy(readable_strategy),
            writable_state: StreamState::Open,
        }
    }

    /// Writes a chunk into the transform pipeline; transformed output is enqueued on `readable`.
    pub fn write(&mut self, chunk: StreamChunk) -> Result<(), StreamError> {
        match &self.writable_state {
            StreamState::Open => {
                if let Err(err) = self.transformer.transform(chunk, &mut self.readable) {
                    self.writable_state = StreamState::Errored(err.to_string());
                    self.readable.error(err.to_string());
                    return Err(err);
                }
                Ok(())
            }
            StreamState::Closed => Err(StreamError::Closed),
            StreamState::Errored(msg) => Err(StreamError::Errored(msg.clone())),
        }
    }

    /// Flushes the transformer and closes the readable output stream.
    pub fn close(&mut self) -> Result<(), StreamError> {
        match &self.writable_state {
            StreamState::Open => {
                if let Err(err) = self.transformer.flush(&mut self.readable) {
                    self.writable_state = StreamState::Errored(err.to_string());
                    self.readable.error(err.to_string());
                    return Err(err);
                }
                self.writable_state = StreamState::Closed;
                self.readable.close();
                Ok(())
            }
            StreamState::Closed => Ok(()),
            StreamState::Errored(msg) => Err(StreamError::Errored(msg.clone())),
        }
    }

    /// Aborts both writable and readable sides of the transform.
    pub fn abort(&mut self, reason: Option<&str>) {
        let msg = reason.unwrap_or("aborted").to_string();
        self.writable_state = StreamState::Errored(msg.clone());
        self.readable.error(msg);
    }

    /// Reads the next transformed chunk from the readable side.
    pub fn read(&mut self) -> Result<Option<StreamChunk>, StreamError> {
        self.readable.read_next()
    }

    /// Desired size on the readable output queue (for backpressure inspection).
    pub fn readable_desired_size(&self) -> Option<f64> {
        self.readable.desired_size()
    }

    /// Replaces and returns the readable stream (used by `pipe_through`).
    pub fn take_readable(&mut self) -> ReadableStream {
        std::mem::take(&mut self.readable)
    }
}

// ----------------------------------------------------------------------------
// Pure-Rust Checksums: IEEE CRC-32 (RFC 1952 GZIP) & Adler-32 (RFC 1950 ZLIB)
// ----------------------------------------------------------------------------

/// Incremental IEEE 802.3 CRC-32 checksum (polynomial `0xEDB88320`).
#[derive(Debug, Clone)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };

    pub fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut crc = self.state;
        for &b in data {
            let idx = ((crc ^ b as u32) & 0xFF) as usize;
            crc = (crc >> 8) ^ Self::TABLE[idx];
        }
        self.state = crc;
    }

    pub fn finalize(&self) -> u32 {
        !self.state
    }
}

/// Incremental RFC 1950 Adler-32 checksum.
#[derive(Debug, Clone)]
pub struct Adler32 {
    s1: u32,
    s2: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    const MOD_ADLER: u32 = 65_521;

    pub fn new() -> Self {
        Self { s1: 1, s2: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut s1 = self.s1;
        let mut s2 = self.s2;
        for chunk in data.chunks(5552) {
            for &b in chunk {
                s1 += b as u32;
                s2 += s1;
            }
            s1 %= Self::MOD_ADLER;
            s2 %= Self::MOD_ADLER;
        }
        self.s1 = s1;
        self.s2 = s2;
    }

    pub fn finalize(&self) -> u32 {
        (self.s2 << 16) | self.s1
    }
}

// ----------------------------------------------------------------------------
// Pure-Rust RFC 1951 DEFLATE Tables, Bit I/O, Canonical Huffman & LZ77
// ----------------------------------------------------------------------------

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];

const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];

const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn reverse_bits(mut v: u16, len: u8) -> u16 {
    let mut out = 0u16;
    for _ in 0..len {
        out = (out << 1) | (v & 1);
        v >>= 1;
    }
    out
}

/// LSB-first streaming bit writer for RFC 1951 DEFLATE.
struct LsbBitWriter {
    buf: u64,
    bit_count: u8,
}

impl LsbBitWriter {
    fn new() -> Self {
        Self {
            buf: 0,
            bit_count: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u8, out: &mut Vec<u8>) {
        self.buf |= (value as u64) << self.bit_count;
        self.bit_count += count;
        while self.bit_count >= 8 {
            out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bit_count -= 8;
        }
    }

    fn align_to_byte(&mut self, out: &mut Vec<u8>) {
        if self.bit_count > 0 {
            out.push((self.buf & 0xFF) as u8);
            self.buf = 0;
            self.bit_count = 0;
        }
    }
}

/// Canonical Huffman code table for encoding.
struct HuffmanCodeTable {
    codes: Vec<u16>,
    lengths: Vec<u8>,
}

impl HuffmanCodeTable {
    /// Builds canonical LSB-first bit-reversed codes from symbol bit-lengths.
    fn from_lengths(lengths: &[u8]) -> Self {
        let mut bl_count = [0u16; 16];
        for &len in lengths {
            if len > 0 && (len as usize) < 16 {
                bl_count[len as usize] += 1;
            }
        }
        let mut next_code = [0u16; 16];
        let mut code = 0u16;
        for bits in 1..16 {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut codes = vec![0u16; lengths.len()];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let c = next_code[len as usize];
                next_code[len as usize] += 1;
                codes[sym] = reverse_bits(c, len);
            }
        }
        Self {
            codes,
            lengths: lengths.to_vec(),
        }
    }

    /// Fixed RFC 1951 §3.2.6 literal/length Huffman table.
    fn fixed_litlen() -> Self {
        let mut lengths = [0u8; 288];
        for b in &mut lengths[0..=143] {
            *b = 8;
        }
        for b in &mut lengths[144..=255] {
            *b = 9;
        }
        for b in &mut lengths[256..=279] {
            *b = 7;
        }
        for b in &mut lengths[280..=287] {
            *b = 8;
        }
        Self::from_lengths(&lengths)
    }

    /// Fixed RFC 1951 §3.2.6 distance Huffman table.
    fn fixed_dist() -> Self {
        Self::from_lengths(&[5u8; 32])
    }
}

/// Builds length-limited canonical Huffman bit lengths (max `max_bits`, <= 15) from symbol frequencies.
fn build_huffman_lengths(freqs: &[u32], max_bits: u8) -> Vec<u8> {
    let n = freqs.len();
    let mut lengths = vec![0u8; n];
    let mut active: Vec<(u32, usize)> = freqs
        .iter()
        .enumerate()
        .filter(|&(_, &f)| f > 0)
        .map(|(i, &f)| (f, i))
        .collect();

    if active.is_empty() {
        return lengths;
    }
    if active.len() == 1 {
        lengths[active[0].1] = 1;
        return lengths;
    }

    // Standard Huffman tree via sorted min-merge
    struct Node {
        freq: u64,
        sym: Option<usize>,
        left: Option<usize>,
        right: Option<usize>,
    }
    let mut nodes: Vec<Node> = active
        .iter()
        .map(|&(f, s)| Node {
            freq: f as u64,
            sym: Some(s),
            left: None,
            right: None,
        })
        .collect();

    let mut pool: Vec<usize> = (0..nodes.len()).collect();
    while pool.len() > 1 {
        pool.sort_by(|&a, &b| nodes[b].freq.cmp(&nodes[a].freq));
        let i1 = pool.pop().expect("pool >= 2");
        let i2 = pool.pop().expect("pool >= 1");
        let parent_idx = nodes.len();
        nodes.push(Node {
            freq: nodes[i1].freq + nodes[i2].freq,
            sym: None,
            left: Some(i1),
            right: Some(i2),
        });
        pool.push(parent_idx);
    }

    let root = pool[0];
    let mut stack = vec![(root, 0u8)];
    let mut overflow = false;
    while let Some((idx, depth)) = stack.pop() {
        if let Some(sym) = nodes[idx].sym {
            let d = depth.max(1);
            if d > max_bits {
                overflow = true;
            }
            lengths[sym] = d.min(max_bits);
        } else {
            if let Some(l) = nodes[idx].left {
                stack.push((l, depth + 1));
            }
            if let Some(r) = nodes[idx].right {
                stack.push((r, depth + 1));
            }
        }
    }

    // If any code exceeded `max_bits`, enforce Kraft inequality <= 2^max_bits
    if overflow {
        let max_b = max_bits as usize;
        let kraft_limit: u32 = 1u32 << max_b;
        let mut kraft: u32 = 0;
        for &len in &lengths {
            if len > 0 {
                kraft += 1u32 << (max_b - len as usize);
            }
        }
        // Sort active symbols by frequency ascending so we lengthen least-frequent first
        active.sort_by_key(|&(f, _)| f);
        while kraft > kraft_limit {
            for &(_, sym) in &active {
                let len = lengths[sym];
                if len > 0 && len < max_bits {
                    kraft -= 1u32 << (max_b - len as usize);
                    lengths[sym] = len + 1;
                    kraft += 1u32 << (max_b - (len + 1) as usize);
                    if kraft <= kraft_limit {
                        break;
                    }
                }
            }
        }
        // Tighten unused Kraft slack from most-frequent symbols downward
        active.reverse();
        while kraft < kraft_limit {
            let mut changed = false;
            for &(_, sym) in &active {
                let len = lengths[sym];
                if len > 1 {
                    let gain = (1u32 << (max_b - (len - 1) as usize))
                        - (1u32 << (max_b - len as usize));
                    if kraft + gain <= kraft_limit {
                        lengths[sym] = len - 1;
                        kraft += gain;
                        changed = true;
                        break;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    lengths
}

/// Canonical Huffman decoder table (up to 15-bit codes).
#[derive(Debug, Clone)]
struct HuffmanDecoder {
    counts: [u16; 16],
    symbols: Vec<u16>,
    max_len: u8,
}

impl HuffmanDecoder {
    fn from_lengths(lengths: &[u8]) -> Result<Self, StreamError> {
        let mut counts = [0u16; 16];
        let mut max_len = 0u8;
        for &len in lengths {
            if len > 15 {
                return Err(StreamError::DecompressionError(
                    "Huffman code length exceeds 15".into(),
                ));
            }
            if len > 0 {
                counts[len as usize] += 1;
                if len > max_len {
                    max_len = len;
                }
            }
        }
        if max_len == 0 {
            return Ok(Self {
                counts,
                symbols: Vec::new(),
                max_len: 0,
            });
        }
        // Check for oversubscribed tree
        let mut left: i32 = 1;
        for &count in counts.iter().take(16).skip(1) {
            left <<= 1;
            left -= count as i32;
            if left < 0 {
                return Err(StreamError::DecompressionError(
                    "oversubscribed Huffman tree".into(),
                ));
            }
        }

        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += counts[bits];
        }
        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let off = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[off] = sym as u16;
            }
        }
        Ok(Self {
            counts,
            symbols,
            max_len,
        })
    }

    fn fixed_litlen() -> Self {
        let mut lengths = [0u8; 288];
        for b in &mut lengths[0..=143] {
            *b = 8;
        }
        for b in &mut lengths[144..=255] {
            *b = 9;
        }
        for b in &mut lengths[256..=279] {
            *b = 7;
        }
        for b in &mut lengths[280..=287] {
            *b = 8;
        }
        Self::from_lengths(&lengths).expect("valid fixed litlen table")
    }

    fn fixed_dist() -> Self {
        Self::from_lengths(&[5u8; 32]).expect("valid fixed dist table")
    }
}

/// Token emitted by the LZ77 matcher before Huffman encoding.
#[derive(Debug, Clone, Copy)]
enum Lz77Token {
    Literal(u8),
    Match { length: u16, distance: u16 },
}

fn length_to_code(len: u16) -> (usize, u8, u16) {
    if len == 258 {
        return (285, 0, 0);
    }
    for i in 0..28 {
        let base = LEN_BASE[i];
        let next_base = LEN_BASE[i + 1];
        if len >= base && len < next_base {
            return (257 + i, LEN_EXTRA[i], len - base);
        }
    }
    (285, 0, 0)
}

fn distance_to_code(dist: u16) -> (usize, u8, u16) {
    for i in (0..30).rev() {
        if dist >= DIST_BASE[i] {
            return (i, DIST_EXTRA[i], dist - DIST_BASE[i]);
        }
    }
    (0, 0, 0)
}

/// Streaming RFC 1951 DEFLATE encoder with 32 KiB LZ77 hash-chain matcher and
/// automatic Stored / Fixed Huffman / Dynamic Huffman block selection.
pub struct DeflateEncoder {
    writer: LsbBitWriter,
    window: Vec<u8>,
    pending_block: Vec<u8>,
    finished: bool,
}

impl Default for DeflateEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl DeflateEncoder {
    const MAX_BLOCK_SIZE: usize = 32_768;
    const WINDOW_SIZE: usize = 32_768;

    pub fn new() -> Self {
        Self {
            writer: LsbBitWriter::new(),
            window: Vec::with_capacity(Self::WINDOW_SIZE * 2),
            pending_block: Vec::with_capacity(Self::MAX_BLOCK_SIZE),
            finished: false,
        }
    }

    /// Feeds input bytes into the encoder; emits completed blocks into `out`.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), StreamError> {
        if self.finished {
            return Err(StreamError::InvalidState(
                "DeflateEncoder already finished".into(),
            ));
        }
        let mut offset = 0;
        while offset < input.len() {
            let space = Self::MAX_BLOCK_SIZE - self.pending_block.len();
            let take = space.min(input.len() - offset);
            self.pending_block
                .extend_from_slice(&input[offset..offset + take]);
            offset += take;
            if self.pending_block.len() == Self::MAX_BLOCK_SIZE {
                let block = std::mem::take(&mut self.pending_block);
                self.emit_block(&block, false, out);
            }
        }
        Ok(())
    }

    /// Flushes remaining buffered bytes as the final RFC 1951 block (`BFINAL=1`).
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), StreamError> {
        if self.finished {
            return Ok(());
        }
        let block = std::mem::take(&mut self.pending_block);
        self.emit_block(&block, true, out);
        self.writer.align_to_byte(out);
        self.finished = true;
        Ok(())
    }

    fn emit_block(&mut self, block: &[u8], is_final: bool, out: &mut Vec<u8>) {
        if block.is_empty() {
            // Emit minimal empty fixed-Huffman block (BFINAL, BTYPE=01, EOB=256)
            self.writer.write_bits(u32::from(is_final), 1, out);
            self.writer.write_bits(1, 2, out);
            self.writer.write_bits(0, 7, out); // symbol 256 in fixed table is 7 zero bits
            return;
        }

        let tokens = self.lz77_tokenize(block);

        // Compute frequencies for dynamic Huffman evaluation
        let mut lit_freqs = [0u32; 286];
        let mut dist_freqs = [0u32; 30];
        lit_freqs[256] = 1; // End-of-block symbol
        for &tok in &tokens {
            match tok {
                Lz77Token::Literal(b) => lit_freqs[b as usize] += 1,
                Lz77Token::Match { length, distance } => {
                    let (lc, _, _) = length_to_code(length);
                    let (dc, _, _) = distance_to_code(distance);
                    lit_freqs[lc] += 1;
                    dist_freqs[dc] += 1;
                }
            }
        }
        // Ensure at least one distance code exists for valid dynamic header
        if dist_freqs.iter().all(|&f| f == 0) {
            dist_freqs[0] = 1;
        }

        let fixed_lit = HuffmanCodeTable::fixed_litlen();
        let fixed_dist = HuffmanCodeTable::fixed_dist();
        let fixed_bits = estimate_huffman_bits(&tokens, &fixed_lit.lengths, &fixed_dist.lengths);

        let dyn_lit_lens = build_huffman_lengths(&lit_freqs, 15);
        let dyn_dist_lens = build_huffman_lengths(&dist_freqs, 15);
        let (hlit, hdist, cl_rle, cl_lens) = build_dynamic_header(&dyn_lit_lens, &dyn_dist_lens);
        let dyn_header_bits = estimate_dynamic_header_bits(&cl_rle, &cl_lens);
        let dyn_bits =
            dyn_header_bits + estimate_huffman_bits(&tokens, &dyn_lit_lens, &dyn_dist_lens);

        let stored_bits = 3 + 7 + 32 + block.len() * 8;

        if stored_bits <= fixed_bits && stored_bits <= dyn_bits {
            // BTYPE = 00 (Stored uncompressed)
            self.writer.write_bits(u32::from(is_final), 1, out);
            self.writer.write_bits(0, 2, out);
            self.writer.align_to_byte(out);
            let len = block.len() as u16;
            let nlen = !len;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(block);
        } else if dyn_bits < fixed_bits {
            // BTYPE = 10 (Dynamic Huffman)
            self.writer.write_bits(u32::from(is_final), 1, out);
            self.writer.write_bits(2, 2, out);
            write_dynamic_header(&mut self.writer, hlit, hdist, &cl_rle, &cl_lens, out);
            let lit_tbl = HuffmanCodeTable::from_lengths(&dyn_lit_lens);
            let dist_tbl = HuffmanCodeTable::from_lengths(&dyn_dist_lens);
            write_tokens(&mut self.writer, &tokens, &lit_tbl, &dist_tbl, out);
        } else {
            // BTYPE = 01 (Fixed Huffman)
            self.writer.write_bits(u32::from(is_final), 1, out);
            self.writer.write_bits(1, 2, out);
            write_tokens(&mut self.writer, &tokens, &fixed_lit, &fixed_dist, out);
        }

        // Update 32 KiB sliding window
        self.window.extend_from_slice(block);
        if self.window.len() > Self::WINDOW_SIZE {
            let excess = self.window.len() - Self::WINDOW_SIZE;
            self.window.drain(..excess);
        }
    }

    fn lz77_tokenize(&self, block: &[u8]) -> Vec<Lz77Token> {
        let hist_len = self.window.len();
        let mut combined = Vec::with_capacity(hist_len + block.len());
        combined.extend_from_slice(&self.window);
        combined.extend_from_slice(block);

        const HASH_BITS: usize = 15;
        const HASH_SIZE: usize = 1 << HASH_BITS;
        const HASH_MASK: usize = HASH_SIZE - 1;
        const MAX_CHAIN: usize = 48;

        let mut head = vec![u32::MAX; HASH_SIZE];
        let mut prev = vec![u32::MAX; combined.len()];

        let hash3 = |pos: usize, data: &[u8]| -> usize {
            (((data[pos] as usize) << 10)
                ^ ((data[pos + 1] as usize) << 5)
                ^ (data[pos + 2] as usize))
                & HASH_MASK
        };

        // Pre-populate hash table with history window
        if hist_len >= 3 {
            for (pos, slot) in prev.iter_mut().enumerate().take(hist_len.saturating_sub(2)) {
                let h = hash3(pos, &combined);
                *slot = head[h];
                head[h] = pos as u32;
            }
        }

        let mut tokens = Vec::with_capacity(block.len());
        let end = combined.len();
        let mut pos = hist_len;

        while pos < end {
            let mut best_len = 0usize;
            let mut best_dist = 0usize;

            if pos + 2 < end {
                let h = hash3(pos, &combined);
                let mut cand = head[h];
                prev[pos] = cand;
                head[h] = pos as u32;

                let mut steps = 0;
                let max_len = (end - pos).min(258);
                while cand != u32::MAX && steps < MAX_CHAIN {
                    let cpos = cand as usize;
                    let dist = pos - cpos;
                    if dist == 0 || dist > Self::WINDOW_SIZE {
                        break;
                    }
                    if combined[cpos] == combined[pos]
                        && combined[cpos + best_len] == combined[pos + best_len]
                    {
                        let mut mlen = 0;
                        while mlen < max_len && combined[cpos + mlen] == combined[pos + mlen] {
                            mlen += 1;
                        }
                        if mlen >= 3 && mlen > best_len {
                            best_len = mlen;
                            best_dist = dist;
                            if best_len == max_len {
                                break;
                            }
                        }
                    }
                    cand = prev[cpos];
                    steps += 1;
                }
            }

            if best_len >= 3 {
                tokens.push(Lz77Token::Match {
                    length: best_len as u16,
                    distance: best_dist as u16,
                });
                // Insert intermediate positions into hash chain
                for k in 1..best_len {
                    let p = pos + k;
                    if p + 2 < end {
                        let h = hash3(p, &combined);
                        prev[p] = head[h];
                        head[h] = p as u32;
                    }
                }
                pos += best_len;
            } else {
                tokens.push(Lz77Token::Literal(combined[pos]));
                pos += 1;
            }
        }

        tokens
    }
}

fn estimate_huffman_bits(tokens: &[Lz77Token], lit_lens: &[u8], dist_lens: &[u8]) -> usize {
    let mut bits = 3 + lit_lens[256] as usize;
    for &tok in tokens {
        match tok {
            Lz77Token::Literal(b) => bits += lit_lens[b as usize] as usize,
            Lz77Token::Match { length, distance } => {
                let (lc, lextra, _) = length_to_code(length);
                let (dc, dextra, _) = distance_to_code(distance);
                bits += lit_lens[lc] as usize
                    + lextra as usize
                    + dist_lens[dc] as usize
                    + dextra as usize;
            }
        }
    }
    bits
}

/// An indexed image: width, height, RGB palette and one palette index per pixel.
type PalettedImage = (usize, usize, Vec<(u8, u8, u8)>, Vec<u8>);

fn build_dynamic_header(
    lit_lens: &[u8],
    dist_lens: &[u8],
) -> PalettedImage {
    let mut hlit = 286;
    while hlit > 257 && lit_lens[hlit - 1] == 0 {
        hlit -= 1;
    }
    let mut hdist = 30;
    while hdist > 1 && dist_lens[hdist - 1] == 0 {
        hdist -= 1;
    }

    let mut combined = Vec::with_capacity(hlit + hdist);
    combined.extend_from_slice(&lit_lens[..hlit]);
    combined.extend_from_slice(&dist_lens[..hdist]);

    // RLE encode combined code lengths using symbols 0..=18
    let mut rle: Vec<(u8, u8, u8)> = Vec::new(); // (symbol, extra_bits, extra_val)
    let mut i = 0;
    while i < combined.len() {
        let cur = combined[i];
        let mut run = 1;
        while i + run < combined.len() && combined[i + run] == cur {
            run += 1;
        }
        if cur == 0 {
            let mut rem = run;
            while rem >= 11 {
                let take = rem.min(138);
                rle.push((18, 7, (take - 11) as u8));
                rem -= take;
            }
            while rem >= 3 {
                let take = rem.min(10);
                rle.push((17, 3, (take - 3) as u8));
                rem -= take;
            }
            for _ in 0..rem {
                rle.push((0, 0, 0));
            }
        } else {
            rle.push((cur, 0, 0));
            let mut rem = run - 1;
            while rem >= 3 {
                let take = rem.min(6);
                rle.push((16, 2, (take - 3) as u8));
                rem -= take;
            }
            for _ in 0..rem {
                rle.push((cur, 0, 0));
            }
        }
        i += run;
    }

    let mut cl_freqs = [0u32; 19];
    for &(sym, _, _) in &rle {
        cl_freqs[sym as usize] += 1;
    }
    let cl_lens = build_huffman_lengths(&cl_freqs, 7);
    (hlit, hdist, rle, cl_lens)
}

fn estimate_dynamic_header_bits(rle: &[(u8, u8, u8)], cl_lens: &[u8]) -> usize {
    let mut hclen = 19;
    while hclen > 4 && cl_lens[CL_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }
    let mut bits = 5 + 5 + 4 + hclen * 3;
    for &(sym, extra_bits, _) in rle {
        bits += cl_lens[sym as usize] as usize + extra_bits as usize;
    }
    bits
}

fn write_dynamic_header(
    writer: &mut LsbBitWriter,
    hlit: usize,
    hdist: usize,
    rle: &[(u8, u8, u8)],
    cl_lens: &[u8],
    out: &mut Vec<u8>,
) {
    let mut hclen = 19;
    while hclen > 4 && cl_lens[CL_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }
    writer.write_bits((hlit - 257) as u32, 5, out);
    writer.write_bits((hdist - 1) as u32, 5, out);
    writer.write_bits((hclen - 4) as u32, 4, out);
    for &idx in &CL_ORDER[..hclen] {
        writer.write_bits(cl_lens[idx] as u32, 3, out);
    }
    let cl_tbl = HuffmanCodeTable::from_lengths(cl_lens);
    for &(sym, extra_bits, extra_val) in rle {
        writer.write_bits(cl_tbl.codes[sym as usize] as u32, cl_tbl.lengths[sym as usize], out);
        if extra_bits > 0 {
            writer.write_bits(extra_val as u32, extra_bits, out);
        }
    }
}

fn write_tokens(
    writer: &mut LsbBitWriter,
    tokens: &[Lz77Token],
    lit_tbl: &HuffmanCodeTable,
    dist_tbl: &HuffmanCodeTable,
    out: &mut Vec<u8>,
) {
    for &tok in tokens {
        match tok {
            Lz77Token::Literal(b) => {
                writer.write_bits(lit_tbl.codes[b as usize] as u32, lit_tbl.lengths[b as usize], out);
            }
            Lz77Token::Match { length, distance } => {
                let (lc, lextra, lval) = length_to_code(length);
                writer.write_bits(lit_tbl.codes[lc] as u32, lit_tbl.lengths[lc], out);
                if lextra > 0 {
                    writer.write_bits(lval as u32, lextra, out);
                }
                let (dc, dextra, dval) = distance_to_code(distance);
                writer.write_bits(dist_tbl.codes[dc] as u32, dist_tbl.lengths[dc], out);
                if dextra > 0 {
                    writer.write_bits(dval as u32, dextra, out);
                }
            }
        }
    }
    // End-of-block symbol (256)
    writer.write_bits(lit_tbl.codes[256] as u32, lit_tbl.lengths[256], out);
}

// ----------------------------------------------------------------------------
// Pure-Rust Incremental RFC 1951 DEFLATE Decoder State Machine
// ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum DecodeState {
    BlockHeader,
    StoredLen,
    StoredData { remaining: usize },
    DynamicHeader,
    DynamicCodeLenCodes {
        hlit: usize,
        hdist: usize,
        hclen: usize,
        idx: usize,
        cl_lens: [u8; 19],
    },
    DynamicTreeLengths {
        hlit: usize,
        hdist: usize,
        cl_dec: HuffmanDecoder,
        lengths: Vec<u8>,
        pending_repeat_sym: Option<u8>,
    },
    CompressedSymbol,
    CompressedLengthExtra {
        base_len: u16,
        extra_bits: u8,
    },
    CompressedDist {
        length: u16,
    },
    CompressedDistExtra {
        length: u16,
        base_dist: u16,
        extra_bits: u8,
    },
    Done,
}

/// Streaming RFC 1951 DEFLATE decoder that handles arbitrarily split input chunks
/// (down to 1 byte at a time) and preserves a 32 KiB LZ77 sliding window across chunks.
pub struct DeflateDecoder {
    in_buf: VecDeque<u8>,
    bit_buf: u64,
    bit_count: u8,
    state: DecodeState,
    final_block: bool,
    lit_dec: HuffmanDecoder,
    dist_dec: HuffmanDecoder,
    window: [u8; 32_768],
    window_pos: usize,
    window_filled: usize,
}

impl Default for DeflateDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl DeflateDecoder {
    pub fn new() -> Self {
        Self {
            in_buf: VecDeque::new(),
            bit_buf: 0,
            bit_count: 0,
            state: DecodeState::BlockHeader,
            final_block: false,
            lit_dec: HuffmanDecoder::fixed_litlen(),
            dist_dec: HuffmanDecoder::fixed_dist(),
            window: [0u8; 32_768],
            window_pos: 0,
            window_filled: 0,
        }
    }

    /// Returns `true` when the final DEFLATE block has been completely decoded.
    pub fn is_done(&self) -> bool {
        matches!(self.state, DecodeState::Done)
    }

    /// Drains any unconsumed trailing bytes after the DEFLATE stream ended
    /// (for GZIP/ZLIB trailers).
    pub fn take_unused_bytes(&mut self) -> Vec<u8> {
        // Drop partial padding bits in the final byte of DEFLATE, keep full unread bytes
        let full_bytes_in_bitbuf = (self.bit_count / 8) as usize;
        let discard_bits = self.bit_count % 8;
        self.bit_buf >>= discard_bits;
        self.bit_count -= discard_bits;
        let mut out = Vec::with_capacity(full_bytes_in_bitbuf + self.in_buf.len());
        for _ in 0..full_bytes_in_bitbuf {
            out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
        out.extend(self.in_buf.drain(..));
        out
    }

    /// Feeds compressed bytes and writes decoded output into `out`.
    pub fn push(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), StreamError> {
        self.in_buf.extend(input);
        self.step(out)
    }

    fn fill_bits(&mut self, needed: u8) -> bool {
        while self.bit_count < needed {
            if let Some(b) = self.in_buf.pop_front() {
                self.bit_buf |= (b as u64) << self.bit_count;
                self.bit_count += 8;
            } else {
                return false;
            }
        }
        true
    }

    fn read_bits(&mut self, count: u8) -> Option<u32> {
        if count == 0 {
            return Some(0);
        }
        if !self.fill_bits(count) {
            return None;
        }
        let mask = (1u64 << count) - 1;
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= count;
        self.bit_count -= count;
        Some(val)
    }

    fn align_byte(&mut self) {
        let rem = self.bit_count % 8;
        self.bit_buf >>= rem;
        self.bit_count -= rem;
    }

    fn read_byte_aligned(&mut self) -> Option<u8> {
        if self.bit_count >= 8 {
            let b = (self.bit_buf & 0xFF) as u8;
            self.bit_buf >>= 8;
            self.bit_count -= 8;
            Some(b)
        } else {
            self.in_buf.pop_front()
        }
    }

    fn decode_huffman(&mut self, dec: &HuffmanDecoder) -> Result<Option<u16>, StreamError> {
        if dec.max_len == 0 {
            return Err(StreamError::DecompressionError(
                "empty Huffman table".into(),
            ));
        }
        // Pull as many bits as available up to max_len without consuming until matched
        let _ = self.fill_bits(dec.max_len);
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..=dec.max_len {
            if self.bit_count < len {
                return Ok(None); // Need more input bytes
            }
            let bit = ((self.bit_buf >> (len - 1)) & 1) as i32;
            code = (code << 1) | bit;
            let count = dec.counts[len as usize] as i32;
            if code - count < first {
                let sym = dec.symbols[(index + (code - first)) as usize];
                self.bit_buf >>= len;
                self.bit_count -= len;
                return Ok(Some(sym));
            }
            index += count;
            first = (first + count) << 1;
        }
        Err(StreamError::DecompressionError(
            "invalid Huffman code in DEFLATE stream".into(),
        ))
    }

    fn emit_byte(&mut self, b: u8, out: &mut Vec<u8>) {
        out.push(b);
        self.window[self.window_pos] = b;
        self.window_pos = (self.window_pos + 1) & 32_767;
        if self.window_filled < 32_768 {
            self.window_filled += 1;
        }
    }

    fn emit_copy(&mut self, length: u16, distance: u16, out: &mut Vec<u8>) -> Result<(), StreamError> {
        let dist = distance as usize;
        if dist == 0 || dist > self.window_filled {
            return Err(StreamError::DecompressionError(format!(
                "invalid LZ77 back-reference distance {dist} (window={})",
                self.window_filled
            )));
        }
        for _ in 0..length {
            let src = (self.window_pos + 32_768 - dist) & 32_767;
            let b = self.window[src];
            self.emit_byte(b, out);
        }
        Ok(())
    }

    fn step(&mut self, out: &mut Vec<u8>) -> Result<(), StreamError> {
        loop {
            match std::mem::replace(&mut self.state, DecodeState::Done) {
                DecodeState::Done => {
                    self.state = DecodeState::Done;
                    return Ok(());
                }
                DecodeState::BlockHeader => {
                    let Some(hdr) = self.read_bits(3) else {
                        self.state = DecodeState::BlockHeader;
                        return Ok(());
                    };
                    self.final_block = (hdr & 1) != 0;
                    let btype = (hdr >> 1) & 3;
                    match btype {
                        0 => {
                            self.align_byte();
                            self.state = DecodeState::StoredLen;
                        }
                        1 => {
                            self.lit_dec = HuffmanDecoder::fixed_litlen();
                            self.dist_dec = HuffmanDecoder::fixed_dist();
                            self.state = DecodeState::CompressedSymbol;
                        }
                        2 => {
                            self.state = DecodeState::DynamicHeader;
                        }
                        _ => {
                            return Err(StreamError::DecompressionError(
                                "reserved DEFLATE block type 3".into(),
                            ));
                        }
                    }
                }
                DecodeState::StoredLen => {
                    let avail = (self.bit_count / 8) as usize + self.in_buf.len();
                    if avail < 4 {
                        self.state = DecodeState::StoredLen;
                        return Ok(());
                    }
                    let b0 = self.read_byte_aligned().expect("avail >= 4");
                    let b1 = self.read_byte_aligned().expect("avail >= 3");
                    let b2 = self.read_byte_aligned().expect("avail >= 2");
                    let b3 = self.read_byte_aligned().expect("avail >= 1");
                    let len = u16::from_le_bytes([b0, b1]);
                    let nlen = u16::from_le_bytes([b2, b3]);
                    if len != !nlen {
                        return Err(StreamError::DecompressionError(
                            "stored block LEN/NLEN mismatch".into(),
                        ));
                    }
                    self.state = DecodeState::StoredData {
                        remaining: len as usize,
                    };
                }
                DecodeState::StoredData { mut remaining } => {
                    while remaining > 0 {
                        let Some(b) = self.read_byte_aligned() else {
                            self.state = DecodeState::StoredData { remaining };
                            return Ok(());
                        };
                        self.emit_byte(b, out);
                        remaining -= 1;
                    }
                    self.state = if self.final_block {
                        DecodeState::Done
                    } else {
                        DecodeState::BlockHeader
                    };
                }
                DecodeState::DynamicHeader => {
                    if !self.fill_bits(14) {
                        self.state = DecodeState::DynamicHeader;
                        return Ok(());
                    }
                    let hlit = self.read_bits(5).expect("14 bits") as usize + 257;
                    let hdist = self.read_bits(5).expect("9 bits") as usize + 1;
                    let hclen = self.read_bits(4).expect("4 bits") as usize + 4;
                    if hlit > 286 || hdist > 30 {
                        return Err(StreamError::DecompressionError(
                            "invalid HLIT/HDIST in dynamic Huffman block".into(),
                        ));
                    }
                    self.state = DecodeState::DynamicCodeLenCodes {
                        hlit,
                        hdist,
                        hclen,
                        idx: 0,
                        cl_lens: [0u8; 19],
                    };
                }
                DecodeState::DynamicCodeLenCodes {
                    hlit,
                    hdist,
                    hclen,
                    mut idx,
                    mut cl_lens,
                } => {
                    while idx < hclen {
                        let Some(v) = self.read_bits(3) else {
                            self.state = DecodeState::DynamicCodeLenCodes {
                                hlit,
                                hdist,
                                hclen,
                                idx,
                                cl_lens,
                            };
                            return Ok(());
                        };
                        cl_lens[CL_ORDER[idx]] = v as u8;
                        idx += 1;
                    }
                    let cl_dec = HuffmanDecoder::from_lengths(&cl_lens)?;
                    self.state = DecodeState::DynamicTreeLengths {
                        hlit,
                        hdist,
                        cl_dec,
                        lengths: Vec::with_capacity(hlit + hdist),
                        pending_repeat_sym: None,
                    };
                }
                DecodeState::DynamicTreeLengths {
                    hlit,
                    hdist,
                    cl_dec,
                    mut lengths,
                    mut pending_repeat_sym,
                } => {
                    let total = hlit + hdist;
                    while lengths.len() < total {
                        let sym = if let Some(p) = pending_repeat_sym.take() {
                            p as u16
                        } else {
                            match self.decode_huffman(&cl_dec)? {
                                Some(s) => s,
                                None => {
                                    self.state = DecodeState::DynamicTreeLengths {
                                        hlit,
                                        hdist,
                                        cl_dec,
                                        lengths,
                                        pending_repeat_sym: None,
                                    };
                                    return Ok(());
                                }
                            }
                        };
                        match sym {
                            0..=15 => lengths.push(sym as u8),
                            16 => {
                                let Some(extra) = self.read_bits(2) else {
                                    self.state = DecodeState::DynamicTreeLengths {
                                        hlit,
                                        hdist,
                                        cl_dec,
                                        lengths,
                                        pending_repeat_sym: Some(16),
                                    };
                                    return Ok(());
                                };
                                let prev = *lengths.last().ok_or_else(|| {
                                    StreamError::DecompressionError(
                                        "repeat code 16 with no previous length".into(),
                                    )
                                })?;
                                let repeat = extra as usize + 3;
                                if lengths.len() + repeat > total {
                                    return Err(StreamError::DecompressionError(
                                        "code length repeat overflows HLIT+HDIST".into(),
                                    ));
                                }
                                lengths.resize(lengths.len() + repeat, prev);
                            }
                            17 => {
                                let Some(extra) = self.read_bits(3) else {
                                    self.state = DecodeState::DynamicTreeLengths {
                                        hlit,
                                        hdist,
                                        cl_dec,
                                        lengths,
                                        pending_repeat_sym: Some(17),
                                    };
                                    return Ok(());
                                };
                                let repeat = extra as usize + 3;
                                if lengths.len() + repeat > total {
                                    return Err(StreamError::DecompressionError(
                                        "zero repeat 17 overflows HLIT+HDIST".into(),
                                    ));
                                }
                                lengths.resize(lengths.len() + repeat, 0);
                            }
                            18 => {
                                let Some(extra) = self.read_bits(7) else {
                                    self.state = DecodeState::DynamicTreeLengths {
                                        hlit,
                                        hdist,
                                        cl_dec,
                                        lengths,
                                        pending_repeat_sym: Some(18),
                                    };
                                    return Ok(());
                                };
                                let repeat = extra as usize + 11;
                                if lengths.len() + repeat > total {
                                    return Err(StreamError::DecompressionError(
                                        "zero repeat 18 overflows HLIT+HDIST".into(),
                                    ));
                                }
                                lengths.resize(lengths.len() + repeat, 0);
                            }
                            _ => {
                                return Err(StreamError::DecompressionError(
                                    "invalid code-length symbol".into(),
                                ));
                            }
                        }
                    }
                    self.lit_dec = HuffmanDecoder::from_lengths(&lengths[..hlit])?;
                    self.dist_dec = HuffmanDecoder::from_lengths(&lengths[hlit..])?;
                    self.state = DecodeState::CompressedSymbol;
                }
                DecodeState::CompressedSymbol => {
                    let lit_dec = self.lit_dec.clone();
                    match self.decode_huffman(&lit_dec)? {
                        None => {
                            self.state = DecodeState::CompressedSymbol;
                            return Ok(());
                        }
                        Some(sym) if sym < 256 => {
                            self.emit_byte(sym as u8, out);
                            self.state = DecodeState::CompressedSymbol;
                        }
                        Some(256) => {
                            self.state = if self.final_block {
                                DecodeState::Done
                            } else {
                                DecodeState::BlockHeader
                            };
                        }
                        Some(sym) if sym <= 285 => {
                            let idx = (sym - 257) as usize;
                            let base_len = LEN_BASE[idx];
                            let extra_bits = LEN_EXTRA[idx];
                            if extra_bits == 0 {
                                self.state = DecodeState::CompressedDist { length: base_len };
                            } else {
                                self.state = DecodeState::CompressedLengthExtra {
                                    base_len,
                                    extra_bits,
                                };
                            }
                        }
                        Some(sym) => {
                            return Err(StreamError::DecompressionError(format!(
                                "invalid literal/length symbol {sym}"
                            )));
                        }
                    }
                }
                DecodeState::CompressedLengthExtra {
                    base_len,
                    extra_bits,
                } => {
                    let Some(extra) = self.read_bits(extra_bits) else {
                        self.state = DecodeState::CompressedLengthExtra {
                            base_len,
                            extra_bits,
                        };
                        return Ok(());
                    };
                    self.state = DecodeState::CompressedDist {
                        length: base_len + extra as u16,
                    };
                }
                DecodeState::CompressedDist { length } => {
                    let dist_dec = self.dist_dec.clone();
                    match self.decode_huffman(&dist_dec)? {
                        None => {
                            self.state = DecodeState::CompressedDist { length };
                            return Ok(());
                        }
                        Some(dc) if (dc as usize) < 30 => {
                            let idx = dc as usize;
                            let base_dist = DIST_BASE[idx];
                            let extra_bits = DIST_EXTRA[idx];
                            if extra_bits == 0 {
                                self.emit_copy(length, base_dist, out)?;
                                self.state = DecodeState::CompressedSymbol;
                            } else {
                                self.state = DecodeState::CompressedDistExtra {
                                    length,
                                    base_dist,
                                    extra_bits,
                                };
                            }
                        }
                        Some(dc) => {
                            return Err(StreamError::DecompressionError(format!(
                                "invalid distance symbol {dc}"
                            )));
                        }
                    }
                }
                DecodeState::CompressedDistExtra {
                    length,
                    base_dist,
                    extra_bits,
                } => {
                    let Some(extra) = self.read_bits(extra_bits) else {
                        self.state = DecodeState::CompressedDistExtra {
                            length,
                            base_dist,
                            extra_bits,
                        };
                        return Ok(());
                    };
                    self.emit_copy(length, base_dist + extra as u16, out)?;
                    self.state = DecodeState::CompressedSymbol;
                }
            }
        }
    }
}

// ----------------------------------------------------------------------------
// WHATWG CompressionStream & DecompressionStream (gzip, deflate, deflate-raw)
// ----------------------------------------------------------------------------

/// Supported WHATWG Compression Streams formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionFormat {
    /// RFC 1952 GZIP (header + DEFLATE + CRC-32 + ISIZE).
    Gzip,
    /// RFC 1950 ZLIB (header + DEFLATE + Adler-32).
    Deflate,
    /// RFC 1951 raw DEFLATE.
    DeflateRaw,
}

impl CompressionFormat {
    /// Parses the standard Web API format string (`"gzip"`, `"deflate"`, `"deflate-raw"`).
    pub fn parse(s: &str) -> Result<Self, StreamError> {
        match s {
            "gzip" => Ok(Self::Gzip),
            "deflate" => Ok(Self::Deflate),
            "deflate-raw" => Ok(Self::DeflateRaw),
            other => Err(StreamError::CompressionError(format!(
                "unsupported compression format '{other}'"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Gzip => "gzip",
            Self::Deflate => "deflate",
            Self::DeflateRaw => "deflate-raw",
        }
    }
}

/// WHATWG `CompressionStream` transformer (`gzip`, `deflate`, `deflate-raw`).
pub struct CompressionStream {
    format: CompressionFormat,
    encoder: DeflateEncoder,
    header_emitted: bool,
    crc32: Crc32,
    adler32: Adler32,
    input_size: u32,
}

impl CompressionStream {
    pub fn new(format: CompressionFormat) -> Self {
        Self {
            format,
            encoder: DeflateEncoder::new(),
            header_emitted: false,
            crc32: Crc32::new(),
            adler32: Adler32::new(),
            input_size: 0,
        }
    }

    pub fn format(&self) -> CompressionFormat {
        self.format
    }

    /// Wraps this `CompressionStream` in a WHATWG `TransformStream`.
    pub fn into_transform_stream(self) -> TransformStream {
        TransformStream::new(
            Box::new(self),
            Box::new(ByteLengthQueuingStrategy::new(65_536.0)),
        )
    }

    /// Convenience helper to compress a complete byte slice in one call.
    pub fn compress_bytes(format: CompressionFormat, data: &[u8]) -> Result<Vec<u8>, StreamError> {
        let mut ts = Self::new(format).into_transform_stream();
        ts.write(StreamChunk::Bytes(data.to_vec()))?;
        ts.close()?;
        ts.take_readable().collect_bytes()
    }
}

impl StreamTransformer for CompressionStream {
    fn transform(
        &mut self,
        chunk: StreamChunk,
        output: &mut ReadableStream,
    ) -> Result<(), StreamError> {
        let bytes = chunk.into_bytes()?;
        let mut out = Vec::new();
        if !self.header_emitted {
            match self.format {
                CompressionFormat::Gzip => {
                    // RFC 1952 10-byte GZIP header (ID1, ID2, CM=8, FLG=0, MTIME=0, XFL=0, OS=255)
                    out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
                }
                CompressionFormat::Deflate => {
                    // RFC 1950 2-byte ZLIB header (CMF=0x78, FLG=0x9C; (0x78*256+0x9C) % 31 == 0)
                    out.extend_from_slice(&[0x78, 0x9C]);
                }
                CompressionFormat::DeflateRaw => {}
            }
            self.header_emitted = true;
        }
        match self.format {
            CompressionFormat::Gzip => {
                self.crc32.update(&bytes);
                self.input_size = self.input_size.wrapping_add(bytes.len() as u32);
            }
            CompressionFormat::Deflate => {
                self.adler32.update(&bytes);
            }
            CompressionFormat::DeflateRaw => {}
        }
        self.encoder.push(&bytes, &mut out)?;
        if !out.is_empty() {
            output.enqueue(StreamChunk::Bytes(out))?;
        }
        Ok(())
    }

    fn flush(&mut self, output: &mut ReadableStream) -> Result<(), StreamError> {
        let mut out = Vec::new();
        if !self.header_emitted {
            match self.format {
                CompressionFormat::Gzip => {
                    out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
                }
                CompressionFormat::Deflate => {
                    out.extend_from_slice(&[0x78, 0x9C]);
                }
                CompressionFormat::DeflateRaw => {}
            }
            self.header_emitted = true;
        }
        self.encoder.finish(&mut out)?;
        match self.format {
            CompressionFormat::Gzip => {
                out.extend_from_slice(&self.crc32.finalize().to_le_bytes());
                out.extend_from_slice(&self.input_size.to_le_bytes());
            }
            CompressionFormat::Deflate => {
                out.extend_from_slice(&self.adler32.finalize().to_be_bytes());
            }
            CompressionFormat::DeflateRaw => {}
        }
        if !out.is_empty() {
            output.enqueue(StreamChunk::Bytes(out))?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecompressPhase {
    Header,
    DeflateBody,
    Trailer,
    Finished,
}

/// WHATWG `DecompressionStream` transformer (`gzip`, `deflate`, `deflate-raw`).
pub struct DecompressionStream {
    format: CompressionFormat,
    phase: DecompressPhase,
    header_buf: Vec<u8>,
    trailer_buf: Vec<u8>,
    decoder: DeflateDecoder,
    crc32: Crc32,
    adler32: Adler32,
    output_size: u32,
}

impl DecompressionStream {
    pub fn new(format: CompressionFormat) -> Self {
        let phase = match format {
            CompressionFormat::DeflateRaw => DecompressPhase::DeflateBody,
            CompressionFormat::Gzip | CompressionFormat::Deflate => DecompressPhase::Header,
        };
        Self {
            format,
            phase,
            header_buf: Vec::new(),
            trailer_buf: Vec::new(),
            decoder: DeflateDecoder::new(),
            crc32: Crc32::new(),
            adler32: Adler32::new(),
            output_size: 0,
        }
    }

    pub fn format(&self) -> CompressionFormat {
        self.format
    }

    /// Wraps this `DecompressionStream` in a WHATWG `TransformStream`.
    pub fn into_transform_stream(self) -> TransformStream {
        TransformStream::new(
            Box::new(self),
            Box::new(ByteLengthQueuingStrategy::new(65_536.0)),
        )
    }

    /// Convenience helper to decompress a complete byte slice in one call.
    pub fn decompress_bytes(
        format: CompressionFormat,
        data: &[u8],
    ) -> Result<Vec<u8>, StreamError> {
        let mut ts = Self::new(format).into_transform_stream();
        ts.write(StreamChunk::Bytes(data.to_vec()))?;
        ts.close()?;
        ts.take_readable().collect_bytes()
    }

    fn try_parse_gzip_header(&mut self) -> Result<Option<usize>, StreamError> {
        let buf = &self.header_buf;
        if buf.len() < 10 {
            return Ok(None);
        }
        if buf[0] != 0x1F || buf[1] != 0x8B {
            return Err(StreamError::DecompressionError(
                "invalid GZIP magic bytes".into(),
            ));
        }
        if buf[2] != 8 {
            return Err(StreamError::DecompressionError(
                "unsupported GZIP compression method".into(),
            ));
        }
        let flg = buf[3];
        let mut pos = 10usize;
        // FEXTRA
        if (flg & 0x04) != 0 {
            if buf.len() < pos + 2 {
                return Ok(None);
            }
            let xlen = u16::from_le_bytes([buf[pos], buf[pos + 1]]) as usize;
            pos += 2;
            if buf.len() < pos + xlen {
                return Ok(None);
            }
            pos += xlen;
        }
        // FNAME (zero-terminated)
        if (flg & 0x08) != 0 {
            let Some(rel) = buf[pos..].iter().position(|&b| b == 0) else {
                return Ok(None);
            };
            pos += rel + 1;
        }
        // FCOMMENT (zero-terminated)
        if (flg & 0x10) != 0 {
            let Some(rel) = buf[pos..].iter().position(|&b| b == 0) else {
                return Ok(None);
            };
            pos += rel + 1;
        }
        // FHCRC
        if (flg & 0x02) != 0 {
            if buf.len() < pos + 2 {
                return Ok(None);
            }
            pos += 2;
        }
        Ok(Some(pos))
    }

    fn try_parse_zlib_header(&mut self) -> Result<Option<usize>, StreamError> {
        let buf = &self.header_buf;
        if buf.len() < 2 {
            return Ok(None);
        }
        let cmf = buf[0];
        let flg = buf[1];
        if (cmf & 0x0F) != 8 {
            return Err(StreamError::DecompressionError(
                "unsupported ZLIB compression method".into(),
            ));
        }
        if (cmf >> 4) > 7 {
            return Err(StreamError::DecompressionError(
                "invalid ZLIB window size".into(),
            ));
        }
        if !(((cmf as u16) << 8) | (flg as u16)).is_multiple_of(31) {
            return Err(StreamError::DecompressionError(
                "ZLIB header FCHECK failed".into(),
            ));
        }
        if (flg & 0x20) != 0 {
            return Err(StreamError::DecompressionError(
                "ZLIB preset dictionaries are not supported".into(),
            ));
        }
        Ok(Some(2))
    }

    fn feed_deflate(&mut self, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), StreamError> {
        let before = out.len();
        self.decoder.push(bytes, out)?;
        let produced = &out[before..];
        match self.format {
            CompressionFormat::Gzip => {
                self.crc32.update(produced);
                self.output_size = self.output_size.wrapping_add(produced.len() as u32);
            }
            CompressionFormat::Deflate => {
                self.adler32.update(produced);
            }
            CompressionFormat::DeflateRaw => {}
        }
        if self.decoder.is_done() {
            let leftover = self.decoder.take_unused_bytes();
            match self.format {
                CompressionFormat::DeflateRaw => {
                    self.phase = DecompressPhase::Finished;
                }
                CompressionFormat::Gzip | CompressionFormat::Deflate => {
                    self.trailer_buf.extend_from_slice(&leftover);
                    self.phase = DecompressPhase::Trailer;
                }
            }
        }
        Ok(())
    }
}

impl StreamTransformer for DecompressionStream {
    fn transform(
        &mut self,
        chunk: StreamChunk,
        output: &mut ReadableStream,
    ) -> Result<(), StreamError> {
        let bytes = chunk.into_bytes()?;
        if bytes.is_empty() {
            return Ok(());
        }
        let mut out = Vec::new();
        match self.phase {
            DecompressPhase::Header => {
                self.header_buf.extend_from_slice(&bytes);
                let consumed = match self.format {
                    CompressionFormat::Gzip => self.try_parse_gzip_header()?,
                    CompressionFormat::Deflate => self.try_parse_zlib_header()?,
                    CompressionFormat::DeflateRaw => Some(0),
                };
                if let Some(n) = consumed {
                    let rest = self.header_buf.split_off(n);
                    self.header_buf.clear();
                    self.phase = DecompressPhase::DeflateBody;
                    if !rest.is_empty() {
                        self.feed_deflate(&rest, &mut out)?;
                    }
                }
            }
            DecompressPhase::DeflateBody => {
                self.feed_deflate(&bytes, &mut out)?;
            }
            DecompressPhase::Trailer => {
                self.trailer_buf.extend_from_slice(&bytes);
            }
            DecompressPhase::Finished => {
                return Err(StreamError::DecompressionError(
                    "unexpected trailing data after compressed stream".into(),
                ));
            }
        }
        if !out.is_empty() {
            output.enqueue(StreamChunk::Bytes(out))?;
        }
        Ok(())
    }

    fn flush(&mut self, _output: &mut ReadableStream) -> Result<(), StreamError> {
        if !self.decoder.is_done() {
            return Err(StreamError::DecompressionError(
                "truncated compressed stream".into(),
            ));
        }
        match self.format {
            CompressionFormat::DeflateRaw => {
                self.phase = DecompressPhase::Finished;
                Ok(())
            }
            CompressionFormat::Gzip => {
                if self.trailer_buf.len() < 8 {
                    return Err(StreamError::DecompressionError(
                        "truncated GZIP trailer".into(),
                    ));
                }
                let expected_crc = u32::from_le_bytes([
                    self.trailer_buf[0],
                    self.trailer_buf[1],
                    self.trailer_buf[2],
                    self.trailer_buf[3],
                ]);
                let expected_size = u32::from_le_bytes([
                    self.trailer_buf[4],
                    self.trailer_buf[5],
                    self.trailer_buf[6],
                    self.trailer_buf[7],
                ]);
                let actual_crc = self.crc32.finalize();
                if expected_crc != actual_crc {
                    return Err(StreamError::DecompressionError(format!(
                        "GZIP CRC-32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}"
                    )));
                }
                if expected_size != self.output_size {
                    return Err(StreamError::DecompressionError(format!(
                        "GZIP ISIZE mismatch: expected {expected_size}, got {}",
                        self.output_size
                    )));
                }
                self.phase = DecompressPhase::Finished;
                Ok(())
            }
            CompressionFormat::Deflate => {
                if self.trailer_buf.len() < 4 {
                    return Err(StreamError::DecompressionError(
                        "truncated ZLIB trailer".into(),
                    ));
                }
                let expected_adler = u32::from_be_bytes([
                    self.trailer_buf[0],
                    self.trailer_buf[1],
                    self.trailer_buf[2],
                    self.trailer_buf[3],
                ]);
                let actual_adler = self.adler32.finalize();
                if expected_adler != actual_adler {
                    return Err(StreamError::DecompressionError(format!(
                        "ZLIB Adler-32 mismatch: expected {expected_adler:#010x}, got {actual_adler:#010x}"
                    )));
                }
                self.phase = DecompressPhase::Finished;
                Ok(())
            }
        }
    }
}

// ============================================================================
// PART 4: C-04..C-05 — CSS.supports() Evaluator (Property/Value + @supports)
// ============================================================================

/// Evaluates `CSS.supports(property, value)` and `CSS.supports(conditionText)`
/// including `not`, `and`, `or`, nested parentheses, and `selector(...)`.
#[derive(Debug, Clone)]
pub struct CssSupportsEvaluator {
    custom_supported_properties: HashSet<String>,
    disabled_features: HashSet<String>,
}

impl Default for CssSupportsEvaluator {
    fn default() -> Self {
        Self::new()
    }
}

impl CssSupportsEvaluator {
    pub fn new() -> Self {
        Self {
            custom_supported_properties: HashSet::new(),
            disabled_features: HashSet::new(),
        }
    }

    /// Registers an additional supported CSS property name (lowercase).
    pub fn register_property(&mut self, name: impl Into<String>) {
        self.custom_supported_properties
            .insert(name.into().trim().to_ascii_lowercase());
    }

    /// Explicitly disables a CSS property or selector feature for testing/feature-gating.
    pub fn disable_feature(&mut self, feature: impl Into<String>) {
        self.disabled_features
            .insert(feature.into().trim().to_ascii_lowercase());
    }

    /// Spec `CSS.supports(property, value)`.
    pub fn supports_property(&self, property: &str, value: &str) -> bool {
        let prop = property.trim();
        let val = strip_important(value.trim());
        if prop.is_empty() || val.is_empty() {
            return false;
        }
        // Custom properties (`--foo`) accept almost any balanced token sequence
        if prop.starts_with("--") {
            return prop.len() > 2 && has_balanced_delimiters(val);
        }
        let prop_lower = prop.to_ascii_lowercase();
        if self.disabled_features.contains(&prop_lower) {
            return false;
        }
        if !self.is_known_property(&prop_lower) {
            return false;
        }
        // Reject unbalanced brackets/parens/quotes
        if !has_balanced_delimiters(val) {
            return false;
        }
        // CSS-wide keywords are valid for every known property
        let val_lower = val.to_ascii_lowercase();
        if matches!(
            val_lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
        ) {
            return true;
        }
        // `var(...)` is accepted at parse time for any known property
        if contains_var_function(&val_lower) {
            return true;
        }
        self.validate_property_value(&prop_lower, &val_lower)
    }

    /// Spec `CSS.supports(conditionText)` — parses `<supports-condition>` grammar:
    /// `not <in-parens>`, `<in-parens> and <in-parens> ...`, `<in-parens> or <in-parens> ...`,
    /// `( <supports-condition> )`, `( <declaration> )`, `selector( <complex-selector> )`.
    pub fn supports_condition(&self, condition_text: &str) -> bool {
        let trimmed = condition_text.trim();
        if trimmed.is_empty() {
            return false;
        }
        // Single-argument `CSS.supports("display: grid")` without outer parens is allowed
        // only when wrapped in parens per CSSOM, OR if it parses directly as a condition.
        let tokens = tokenize_supports(trimmed);
        if tokens.is_empty() {
            return false;
        }
        let mut cursor = 0;
        let result = self.parse_condition(&tokens, &mut cursor);
        match result {
            Some(val) if cursor == tokens.len() => val,
            _ => false,
        }
    }

    fn parse_condition(&self, tokens: &[SupportsToken], cursor: &mut usize) -> Option<bool> {
        if *cursor >= tokens.len() {
            return None;
        }
        // `not <in-parens>`
        if matches!(&tokens[*cursor], SupportsToken::Ident(s) if s.eq_ignore_ascii_case("not")) {
            *cursor += 1;
            let inner = self.parse_in_parens(tokens, cursor)?;
            return Some(!inner);
        }
        let first = self.parse_in_parens(tokens, cursor)?;
        if *cursor >= tokens.len() {
            return Some(first);
        }
        // CSS `@supports` forbids mixing `and` and `or` at the same level without parentheses!
        let op = match &tokens[*cursor] {
            SupportsToken::Ident(s) if s.eq_ignore_ascii_case("and") => "and",
            SupportsToken::Ident(s) if s.eq_ignore_ascii_case("or") => "or",
            _ => return Some(first),
        };
        let mut acc = first;
        while *cursor < tokens.len() {
            match &tokens[*cursor] {
                SupportsToken::Ident(s) if s.eq_ignore_ascii_case(op) => {
                    *cursor += 1;
                    let rhs = self.parse_in_parens(tokens, cursor)?;
                    if op == "and" {
                        acc = acc && rhs;
                    } else {
                        acc = acc || rhs;
                    }
                }
                SupportsToken::Ident(s)
                    if s.eq_ignore_ascii_case("and") || s.eq_ignore_ascii_case("or") =>
                {
                    // Mixing `and` and `or` at the same nesting level is a syntax error -> false
                    return None;
                }
                _ => break,
            }
        }
        Some(acc)
    }

    fn parse_in_parens(&self, tokens: &[SupportsToken], cursor: &mut usize) -> Option<bool> {
        if *cursor >= tokens.len() {
            return None;
        }
        match &tokens[*cursor] {
            SupportsToken::Function { name, body } => {
                *cursor += 1;
                if name.eq_ignore_ascii_case("selector") {
                    Some(self.supports_selector(body))
                } else {
                    // Unknown functional supports feature evaluates to false
                    Some(false)
                }
            }
            SupportsToken::Parens(inner) => {
                *cursor += 1;
                let inner_trimmed = inner.trim();
                if inner_trimmed.is_empty() {
                    return Some(false);
                }
                // Check if this is a nested condition (`not ...`, `(...)`, `selector(...)`)
                let inner_tokens = tokenize_supports(inner_trimmed);
                if let Some(first) = inner_tokens.first() {
                    let is_nested = matches!(
                        first,
                        SupportsToken::Parens(_)
                            | SupportsToken::Function { .. }
                    ) || matches!(first, SupportsToken::Ident(s) if s.eq_ignore_ascii_case("not"));
                    if is_nested {
                        let mut sub = 0;
                        if let Some(val) = self.parse_condition(&inner_tokens, &mut sub)
                            && sub == inner_tokens.len()
                        {
                            return Some(val);
                        }
                        return None;
                    }
                }
                // Otherwise parse as `<property> : <value>` declaration
                let colon = find_top_level_colon(inner_trimmed)?;
                let prop = inner_trimmed[..colon].trim();
                let val = inner_trimmed[colon + 1..].trim();
                Some(self.supports_property(prop, val))
            }
            SupportsToken::Ident(_) => None,
        }
    }

    /// Evaluates `selector(<complex-selector>)`.
    pub fn supports_selector(&self, selector: &str) -> bool {
        let s = selector.trim();
        if s.is_empty() || !has_balanced_delimiters(s) {
            return false;
        }
        if s.contains(";;") || s.starts_with('>') || s.starts_with('+') || s.starts_with('~') {
            return false;
        }
        // Check pseudo-classes and pseudo-elements
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b':' {
                let is_pseudo_el = i + 1 < bytes.len() && bytes[i + 1] == b':';
                let start = if is_pseudo_el { i + 2 } else { i + 1 };
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'-')
                {
                    end += 1;
                }
                if end == start {
                    return false;
                }
                let name = s[start..end].to_ascii_lowercase();
                if self.disabled_features.contains(&format!(":{name}"))
                    || self.disabled_features.contains(&format!("::{name}"))
                {
                    return false;
                }
                let supported = if is_pseudo_el {
                    is_supported_pseudo_element(&name)
                } else {
                    is_supported_pseudo_class(&name)
                };
                if !supported {
                    return false;
                }
                i = end;
                continue;
            }
            i += 1;
        }
        true
    }

    fn is_known_property(&self, prop: &str) -> bool {
        if self.custom_supported_properties.contains(prop) {
            return true;
        }
        matches!(
            prop,
            "display"
                | "position"
                | "float"
                | "clear"
                | "visibility"
                | "opacity"
                | "z-index"
                | "overflow"
                | "overflow-x"
                | "overflow-y"
                | "overscroll-behavior"
                | "overscroll-behavior-x"
                | "overscroll-behavior-y"
                | "box-sizing"
                | "width"
                | "height"
                | "min-width"
                | "max-width"
                | "min-height"
                | "max-height"
                | "aspect-ratio"
                | "margin"
                | "margin-top"
                | "margin-right"
                | "margin-bottom"
                | "margin-left"
                | "margin-inline"
                | "margin-block"
                | "padding"
                | "padding-top"
                | "padding-right"
                | "padding-bottom"
                | "padding-left"
                | "padding-inline"
                | "padding-block"
                | "border"
                | "border-radius"
                | "border-color"
                | "border-style"
                | "border-width"
                | "outline"
                | "box-shadow"
                | "color"
                | "background"
                | "background-color"
                | "background-image"
                | "background-size"
                | "background-position"
                | "background-clip"
                | "accent-color"
                | "color-scheme"
                | "font"
                | "font-family"
                | "font-size"
                | "font-weight"
                | "font-style"
                | "line-height"
                | "text-align"
                | "text-decoration"
                | "text-wrap"
                | "white-space"
                | "flex"
                | "flex-direction"
                | "flex-wrap"
                | "flex-grow"
                | "flex-shrink"
                | "flex-basis"
                | "justify-content"
                | "align-items"
                | "align-self"
                | "align-content"
                | "place-items"
                | "place-content"
                | "gap"
                | "row-gap"
                | "column-gap"
                | "grid"
                | "grid-template-columns"
                | "grid-template-rows"
                | "grid-template-areas"
                | "grid-auto-flow"
                | "grid-column"
                | "grid-row"
                | "grid-area"
                | "transform"
                | "transform-origin"
                | "translate"
                | "rotate"
                | "scale"
                | "transition"
                | "animation"
                | "filter"
                | "backdrop-filter"
                | "clip-path"
                | "mix-blend-mode"
                | "isolation"
                | "contain"
                | "content-visibility"
                | "container"
                | "container-type"
                | "container-name"
                | "scroll-behavior"
                | "scroll-snap-type"
                | "scroll-snap-align"
                | "scroll-margin"
                | "scroll-padding"
                | "pointer-events"
                | "user-select"
                | "cursor"
                | "will-change"
                | "inset"
                | "top"
                | "right"
                | "bottom"
                | "left"
                | "object-fit"
                | "object-position"
                | "anchor-name"
                | "position-anchor"
        )
    }

    fn validate_property_value(&self, prop: &str, val: &str) -> bool {
        match prop {
            "display" => matches!(
                val,
                "block"
                    | "inline"
                    | "inline-block"
                    | "flex"
                    | "inline-flex"
                    | "grid"
                    | "inline-grid"
                    | "flow-root"
                    | "none"
                    | "contents"
                    | "table"
                    | "table-row"
                    | "table-cell"
                    | "list-item"
            ),
            "position" => matches!(val, "static" | "relative" | "absolute" | "fixed" | "sticky"),
            "box-sizing" => matches!(val, "content-box" | "border-box"),
            "visibility" => matches!(val, "visible" | "hidden" | "collapse"),
            "overflow" | "overflow-x" | "overflow-y" => {
                matches!(val, "visible" | "hidden" | "clip" | "scroll" | "auto")
            }
            "overscroll-behavior" | "overscroll-behavior-x" | "overscroll-behavior-y" => val
                .split_whitespace()
                .all(|t| matches!(t, "auto" | "contain" | "none")),
            "container-type" => matches!(val, "normal" | "size" | "inline-size"),
            "content-visibility" => matches!(val, "visible" | "auto" | "hidden"),
            "text-wrap" => matches!(val, "wrap" | "nowrap" | "balance" | "pretty" | "stable"),
            "scroll-behavior" => matches!(val, "auto" | "smooth"),
            "isolation" => matches!(val, "auto" | "isolate"),
            "grid-template-columns" | "grid-template-rows" => {
                val == "subgrid"
                    || val == "none"
                    || val.contains("fr")
                    || val.contains("px")
                    || val.contains('%')
                    || val.contains("auto")
                    || val.contains("repeat(")
                    || val.contains("minmax(")
            }
            "aspect-ratio" => {
                val == "auto"
                    || val.parse::<f64>().is_ok_and(|n| n > 0.0)
                    || val.split('/').count() == 2
                        && val
                            .split('/')
                            .all(|p| p.trim().parse::<f64>().is_ok_and(|n| n > 0.0))
            }
            "color" | "background-color" | "border-color" | "accent-color" => {
                RgbaColor::parse_css(val).is_some()
                    || val == "currentcolor"
                    || val.starts_with("hsl(")
                    || val.starts_with("hsla(")
                    || val.starts_with("oklch(")
                    || val.starts_with("oklab(")
                    || val.starts_with("lab(")
                    || val.starts_with("lch(")
                    || val.starts_with("color(")
                    || val.starts_with("color-mix(")
            }
            "backdrop-filter" | "filter" => {
                val == "none"
                    || val.contains("blur(")
                    || val.contains("brightness(")
                    || val.contains("contrast(")
                    || val.contains("grayscale(")
                    || val.contains("saturate(")
                    || val.contains("hue-rotate(")
                    || val.contains("invert(")
                    || val.contains("opacity(")
                    || val.contains("sepia(")
                    || val.contains("drop-shadow(")
            }
            "opacity" => {
                val.parse::<f64>().is_ok_and(|n| n.is_finite())
                    || val
                        .strip_suffix('%')
                        .is_some_and(|p| p.parse::<f64>().is_ok())
            }
            "color-scheme" => val
                .split_whitespace()
                .all(|t| matches!(t, "normal" | "light" | "dark" | "only")),
            _ => {
                // Accept lengths, math functions, keywords, and non-empty valid syntax
                !val.is_empty() && !val.contains('{') && !val.contains('}') && !val.contains(';')
            }
        }
    }
}

#[derive(Debug, Clone)]
enum SupportsToken {
    Ident(String),
    Parens(String),
    Function { name: String, body: String },
}

fn tokenize_supports(input: &str) -> Vec<SupportsToken> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'(' {
            let start = i + 1;
            let mut depth = 1usize;
            i += 1;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'(' {
                    depth += 1;
                } else if bytes[i] == b')' {
                    depth -= 1;
                }
                i += 1;
            }
            if depth != 0 {
                return Vec::new();
            }
            tokens.push(SupportsToken::Parens(input[start..i - 1].to_string()));
        } else {
            let start = i;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'('
                && bytes[i] != b')'
            {
                i += 1;
            }
            let ident = input[start..i].to_string();
            if i < bytes.len() && bytes[i] == b'(' {
                let body_start = i + 1;
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'(' {
                        depth += 1;
                    } else if bytes[i] == b')' {
                        depth -= 1;
                    }
                    i += 1;
                }
                if depth != 0 {
                    return Vec::new();
                }
                tokens.push(SupportsToken::Function {
                    name: ident,
                    body: input[body_start..i - 1].to_string(),
                });
            } else {
                tokens.push(SupportsToken::Ident(ident));
            }
        }
    }
    tokens
}

fn strip_important(val: &str) -> &str {
    let trimmed = val.trim();
    if let Some(idx) = trimmed.rfind('!')
        && trimmed[idx + 1..].trim().eq_ignore_ascii_case("important") {
            return trimmed[..idx].trim();
        }
    trimmed
}

fn has_balanced_delimiters(s: &str) -> bool {
    let mut stack = Vec::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' => stack.push(')'),
            '[' => stack.push(']'),
            '{' => stack.push('}'),
            ')' | ']' | '}'
                if stack.pop() != Some(ch) => {
                    return false;
                }
            _ => {}
        }
    }
    in_quote.is_none() && stack.is_empty()
}

fn contains_var_function(val_lower: &str) -> bool {
    val_lower.contains("var(--")
}

fn find_top_level_colon(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => return Some(idx),
            _ => {}
        }
    }
    None
}

fn is_supported_pseudo_class(name: &str) -> bool {
    matches!(
        name,
        "hover"
            | "active"
            | "focus"
            | "focus-visible"
            | "focus-within"
            | "visited"
            | "link"
            | "any-link"
            | "target"
            | "enabled"
            | "disabled"
            | "checked"
            | "indeterminate"
            | "placeholder-shown"
            | "default"
            | "valid"
            | "invalid"
            | "required"
            | "optional"
            | "read-only"
            | "read-write"
            | "root"
            | "empty"
            | "first-child"
            | "last-child"
            | "only-child"
            | "first-of-type"
            | "last-of-type"
            | "only-of-type"
            | "nth-child"
            | "nth-last-child"
            | "nth-of-type"
            | "nth-last-of-type"
            | "not"
            | "is"
            | "where"
            | "has"
            | "lang"
            | "dir"
            | "scope"
            | "popover-open"
            | "modal"
            | "fullscreen"
            | "defined"
    )
}

fn is_supported_pseudo_element(name: &str) -> bool {
    matches!(
        name,
        "before"
            | "after"
            | "first-line"
            | "first-letter"
            | "selection"
            | "placeholder"
            | "marker"
            | "backdrop"
            | "part"
            | "slotted"
            | "file-selector-button"
            | "view-transition"
            | "view-transition-group"
            | "view-transition-image-pair"
            | "view-transition-old"
            | "view-transition-new"
    )
}

// ============================================================================
// PART 5: C-06..C-07 — MediaQueryListRegistry (`window.matchMedia`)
// ============================================================================

/// Preferred user color scheme (`prefers-color-scheme`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSchemePreference {
    #[default]
    Light,
    Dark,
}

/// Reduced motion preference (`prefers-reduced-motion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReducedMotionPreference {
    #[default]
    NoPreference,
    Reduce,
}

/// Pointer hover capability (`hover` / `any-hover`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoverCapability {
    None,
    #[default]
    Hover,
}

/// Primary pointing device accuracy (`pointer` / `any-pointer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointerCapability {
    None,
    Coarse,
    #[default]
    Fine,
}

/// Contrast preference (`prefers-contrast`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContrastPreference {
    #[default]
    NoPreference,
    More,
    Less,
    Custom,
}

/// Active CSS media type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaType {
    #[default]
    Screen,
    Print,
}

/// Display color gamut (`color-gamut`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorGamut {
    #[default]
    Srgb,
    P3,
    Rec2020,
}

/// Live viewport and user-preference environment for `window.matchMedia()`.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaEnvironment {
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub device_pixel_ratio: f64,
    pub color_scheme: ColorSchemePreference,
    pub reduced_motion: ReducedMotionPreference,
    pub hover: HoverCapability,
    pub pointer: PointerCapability,
    pub prefers_contrast: ContrastPreference,
    pub forced_colors: bool,
    pub media_type: MediaType,
    pub color_gamut: ColorGamut,
    pub root_font_size_px: f64,
}

impl Default for MediaEnvironment {
    fn default() -> Self {
        Self {
            viewport_width: 1280.0,
            viewport_height: 720.0,
            device_pixel_ratio: 1.0,
            color_scheme: ColorSchemePreference::Light,
            reduced_motion: ReducedMotionPreference::NoPreference,
            hover: HoverCapability::Hover,
            pointer: PointerCapability::Fine,
            prefers_contrast: ContrastPreference::NoPreference,
            forced_colors: false,
            media_type: MediaType::Screen,
            color_gamut: ColorGamut::Srgb,
            root_font_size_px: 16.0,
        }
    }
}

/// Handle ID for a registered `MediaQueryList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MediaQueryListId(pub u64);

/// Handle ID for a registered `"change"` listener on a `MediaQueryList`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MediaQueryListenerId(pub u64);

/// Event payload delivered when a `MediaQueryList`'s `matches` state changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaQueryChangeEvent {
    pub list_id: MediaQueryListId,
    pub listener_id: MediaQueryListenerId,
    pub media: String,
    pub matches: bool,
}

#[derive(Debug, Clone)]
struct MediaQueryListEntry {
    media: String,
    matches: bool,
    listeners: Vec<MediaQueryListenerId>,
}

/// Registry implementing `window.matchMedia(query)`, live environment evaluation,
/// and reactive `addEventListener("change", ...)` notifications.
#[derive(Debug, Clone)]
pub struct MediaQueryListRegistry {
    env: MediaEnvironment,
    lists: HashMap<MediaQueryListId, MediaQueryListEntry>,
    order: Vec<MediaQueryListId>,
}

impl Default for MediaQueryListRegistry {
    fn default() -> Self {
        Self::new(MediaEnvironment::default())
    }
}

impl MediaQueryListRegistry {
    pub fn new(env: MediaEnvironment) -> Self {
        Self {
            env,
            lists: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub fn environment(&self) -> &MediaEnvironment {
        &self.env
    }

    /// Evaluates a media query list string against the current environment without registering it.
    pub fn evaluate(&self, query: &str) -> bool {
        evaluate_media_query_list(query, &self.env)
    }

    /// Registers a `MediaQueryList` (`window.matchMedia(query)`) and returns `(id, initial_matches)`.
    pub fn match_media(&mut self, query: &str) -> (MediaQueryListId, bool) {
        let id = MediaQueryListId(NEXT_MEDIA_LIST_ID.fetch_add(1, Ordering::Relaxed));
        let matches = evaluate_media_query_list(query, &self.env);
        self.lists.insert(
            id,
            MediaQueryListEntry {
                media: query.trim().to_string(),
                matches,
                listeners: Vec::new(),
            },
        );
        self.order.push(id);
        (id, matches)
    }

    /// Returns the current `matches` state of a registered `MediaQueryList`.
    pub fn matches(&self, id: MediaQueryListId) -> Option<bool> {
        self.lists.get(&id).map(|e| e.matches)
    }

    /// Returns the serialized media query string of a registered `MediaQueryList`.
    pub fn media(&self, id: MediaQueryListId) -> Option<&str> {
        self.lists.get(&id).map(|e| e.media.as_str())
    }

    /// Attaches a `"change"` event listener to a `MediaQueryList`.
    pub fn add_change_listener(&mut self, id: MediaQueryListId) -> Option<MediaQueryListenerId> {
        let entry = self.lists.get_mut(&id)?;
        let listener_id =
            MediaQueryListenerId(NEXT_MEDIA_LISTENER_ID.fetch_add(1, Ordering::Relaxed));
        entry.listeners.push(listener_id);
        Some(listener_id)
    }

    /// Removes a `"change"` event listener from a `MediaQueryList`.
    pub fn remove_change_listener(
        &mut self,
        id: MediaQueryListId,
        listener_id: MediaQueryListenerId,
    ) -> bool {
        if let Some(entry) = self.lists.get_mut(&id) {
            let before = entry.listeners.len();
            entry.listeners.retain(|&l| l != listener_id);
            return entry.listeners.len() != before;
        }
        false
    }

    /// Updates the live `MediaEnvironment`, re-evaluates all registered `MediaQueryList`s,
    /// and returns `MediaQueryChangeEvent`s for every listener whose query flipped state.
    pub fn update_environment(&mut self, new_env: MediaEnvironment) -> Vec<MediaQueryChangeEvent> {
        self.env = new_env;
        let mut events = Vec::new();
        for &id in &self.order {
            if let Some(entry) = self.lists.get_mut(&id) {
                let now_matches = evaluate_media_query_list(&entry.media, &self.env);
                if now_matches != entry.matches {
                    entry.matches = now_matches;
                    for &listener_id in &entry.listeners {
                        events.push(MediaQueryChangeEvent {
                            list_id: id,
                            listener_id,
                            media: entry.media.clone(),
                            matches: now_matches,
                        });
                    }
                }
            }
        }
        events
    }
}

fn evaluate_media_query_list(query: &str, env: &MediaEnvironment) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed
        .split(',')
        .any(|single| evaluate_single_media_query(single.trim(), env))
}

fn evaluate_single_media_query(query: &str, env: &MediaEnvironment) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut rest = query.trim();
    let mut negate = false;
    if let Some(after) = strip_prefix_keyword(rest, "not") {
        negate = true;
        rest = after;
    } else if let Some(after) = strip_prefix_keyword(rest, "only") {
        rest = after;
    }

    // Optional leading media type (`all`, `screen`, `print`)
    let mut type_matches = true;
    if !rest.starts_with('(') {
        let split_pos = rest
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let media_type = &rest[..split_pos];
        type_matches = match media_type.to_ascii_lowercase().as_str() {
            "all" => true,
            "screen" => env.media_type == MediaType::Screen,
            "print" => env.media_type == MediaType::Print,
            _ => false,
        };
        rest = rest[split_pos..].trim_start();
        if let Some(after_and) = strip_prefix_keyword(rest, "and") {
            rest = after_and;
        } else if !rest.is_empty() {
            return false;
        }
    }

    let cond_matches = if rest.is_empty() {
        true
    } else {
        evaluate_media_condition(rest, env)
    };

    let result = type_matches && cond_matches;
    if negate { !result } else { result }
}

fn strip_prefix_keyword<'a>(input: &'a str, kw: &str) -> Option<&'a str> {
    let bytes = input.as_bytes();
    if bytes.len() < kw.len() {
        return None;
    }
    if !input[..kw.len()].eq_ignore_ascii_case(kw) {
        return None;
    }
    if bytes.len() == kw.len() || bytes[kw.len()].is_ascii_whitespace() || bytes[kw.len()] == b'('
    {
        Some(input[kw.len()..].trim_start())
    } else {
        None
    }
}

fn evaluate_media_condition(cond: &str, env: &MediaEnvironment) -> bool {
    let tokens = tokenize_supports(cond);
    if tokens.is_empty() {
        return false;
    }
    let mut cursor = 0;
    parse_media_cond(&tokens, &mut cursor, env).unwrap_or(false) && cursor == tokens.len()
}

fn parse_media_cond(
    tokens: &[SupportsToken],
    cursor: &mut usize,
    env: &MediaEnvironment,
) -> Option<bool> {
    if *cursor >= tokens.len() {
        return None;
    }
    if matches!(&tokens[*cursor], SupportsToken::Ident(s) if s.eq_ignore_ascii_case("not")) {
        *cursor += 1;
        let inner = parse_media_in_parens(tokens, cursor, env)?;
        return Some(!inner);
    }
    let mut acc = parse_media_in_parens(tokens, cursor, env)?;
    while *cursor < tokens.len() {
        match &tokens[*cursor] {
            SupportsToken::Ident(s) if s.eq_ignore_ascii_case("and") => {
                *cursor += 1;
                let rhs = parse_media_in_parens(tokens, cursor, env)?;
                acc = acc && rhs;
            }
            SupportsToken::Ident(s) if s.eq_ignore_ascii_case("or") => {
                *cursor += 1;
                let rhs = parse_media_in_parens(tokens, cursor, env)?;
                acc = acc || rhs;
            }
            _ => break,
        }
    }
    Some(acc)
}

fn parse_media_in_parens(
    tokens: &[SupportsToken],
    cursor: &mut usize,
    env: &MediaEnvironment,
) -> Option<bool> {
    match tokens.get(*cursor)? {
        SupportsToken::Parens(inner) => {
            *cursor += 1;
            let t = inner.trim();
            if t.starts_with('(') || strip_prefix_keyword(t, "not").is_some() {
                Some(evaluate_media_condition(t, env))
            } else {
                Some(evaluate_media_feature(t, env))
            }
        }
        _ => None,
    }
}

fn evaluate_media_feature(expr: &str, env: &MediaEnvironment) -> bool {
    // 1. Check Media Queries Level 4 range syntax (`width >= 768px`, `400px <= width <= 1200px`)
    if !expr.contains(':') && (expr.contains('<') || expr.contains('>') || expr.contains('=')) {
        return evaluate_media_range(expr, env);
    }

    // 2. Colon syntax (`feature: value`) or boolean feature (`(color)`, `(hover)`)
    if let Some((raw_name, raw_val)) = expr.split_once(':') {
        let name = raw_name.trim().to_ascii_lowercase();
        let val = raw_val.trim().to_ascii_lowercase();
        match name.as_str() {
            "width" => parse_media_length(&val, env)
                .is_some_and(|v| (env.viewport_width - v).abs() < 1e-6),
            "min-width" => parse_media_length(&val, env).is_some_and(|v| env.viewport_width >= v),
            "max-width" => parse_media_length(&val, env).is_some_and(|v| env.viewport_width <= v),
            "height" => parse_media_length(&val, env)
                .is_some_and(|v| (env.viewport_height - v).abs() < 1e-6),
            "min-height" => parse_media_length(&val, env).is_some_and(|v| env.viewport_height >= v),
            "max-height" => parse_media_length(&val, env).is_some_and(|v| env.viewport_height <= v),
            "aspect-ratio" => parse_ratio(&val).is_some_and(|r| {
                let actual = env.viewport_width / env.viewport_height.max(1e-9);
                (actual - r).abs() < 1e-4
            }),
            "min-aspect-ratio" => parse_ratio(&val)
                .is_some_and(|r| (env.viewport_width / env.viewport_height.max(1e-9)) >= r),
            "max-aspect-ratio" => parse_ratio(&val)
                .is_some_and(|r| (env.viewport_width / env.viewport_height.max(1e-9)) <= r),
            "orientation" => match val.as_str() {
                "portrait" => env.viewport_height >= env.viewport_width,
                "landscape" => env.viewport_width > env.viewport_height,
                _ => false,
            },
            "resolution" => parse_resolution_dppx(&val)
                .is_some_and(|r| (env.device_pixel_ratio - r).abs() < 1e-4),
            "min-resolution" | "-webkit-min-device-pixel-ratio" => parse_resolution_dppx(&val)
                .or_else(|| val.parse::<f64>().ok())
                .is_some_and(|r| env.device_pixel_ratio >= r),
            "max-resolution" | "-webkit-max-device-pixel-ratio" => parse_resolution_dppx(&val)
                .or_else(|| val.parse::<f64>().ok())
                .is_some_and(|r| env.device_pixel_ratio <= r),
            "prefers-color-scheme" => match val.as_str() {
                "light" => env.color_scheme == ColorSchemePreference::Light,
                "dark" => env.color_scheme == ColorSchemePreference::Dark,
                _ => false,
            },
            "prefers-reduced-motion" => match val.as_str() {
                "reduce" => env.reduced_motion == ReducedMotionPreference::Reduce,
                "no-preference" => env.reduced_motion == ReducedMotionPreference::NoPreference,
                _ => false,
            },
            "hover" | "any-hover" => match val.as_str() {
                "hover" => env.hover == HoverCapability::Hover,
                "none" => env.hover == HoverCapability::None,
                _ => false,
            },
            "pointer" | "any-pointer" => match val.as_str() {
                "fine" => env.pointer == PointerCapability::Fine,
                "coarse" => env.pointer == PointerCapability::Coarse,
                "none" => env.pointer == PointerCapability::None,
                _ => false,
            },
            "prefers-contrast" => match val.as_str() {
                "no-preference" => env.prefers_contrast == ContrastPreference::NoPreference,
                "more" => env.prefers_contrast == ContrastPreference::More,
                "less" => env.prefers_contrast == ContrastPreference::Less,
                "custom" => env.prefers_contrast == ContrastPreference::Custom,
                _ => false,
            },
            "forced-colors" => match val.as_str() {
                "active" => env.forced_colors,
                "none" => !env.forced_colors,
                _ => false,
            },
            "color-gamut" => match val.as_str() {
                "srgb" => true,
                "p3" => matches!(env.color_gamut, ColorGamut::P3 | ColorGamut::Rec2020),
                "rec2020" => env.color_gamut == ColorGamut::Rec2020,
                _ => false,
            },
            _ => false,
        }
    } else {
        // Boolean context evaluation
        match expr.trim().to_ascii_lowercase().as_str() {
            "color" => true,
            "hover" | "any-hover" => env.hover == HoverCapability::Hover,
            "pointer" | "any-pointer" => env.pointer != PointerCapability::None,
            "prefers-reduced-motion" => env.reduced_motion == ReducedMotionPreference::Reduce,
            "forced-colors" => env.forced_colors,
            _ => false,
        }
    }
}

fn evaluate_media_range(expr: &str, env: &MediaEnvironment) -> bool {
    // Split into operands and comparison operators (`<=`, `>=`, `<`, `>`, `=`)
    let mut parts: Vec<String> = Vec::new();
    let mut ops: Vec<&str> = Vec::new();
    let bytes = expr.as_bytes();
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        let two = if i + 1 < bytes.len() {
            &expr[i..i + 2]
        } else {
            ""
        };
        if two == "<=" || two == ">=" {
            parts.push(expr[start..i].trim().to_string());
            ops.push(if two == "<=" { "<=" } else { ">=" });
            i += 2;
            start = i;
        } else if bytes[i] == b'<' || bytes[i] == b'>' || bytes[i] == b'=' {
            parts.push(expr[start..i].trim().to_string());
            ops.push(match bytes[i] {
                b'<' => "<",
                b'>' => ">",
                _ => "=",
            });
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    parts.push(expr[start..].trim().to_string());
    if parts.len() != ops.len() + 1 || ops.is_empty() || ops.len() > 2 {
        return false;
    }

    let resolve = |tok: &str| -> Option<f64> {
        match tok.to_ascii_lowercase().as_str() {
            "width" => Some(env.viewport_width),
            "height" => Some(env.viewport_height),
            "resolution" => Some(env.device_pixel_ratio),
            "aspect-ratio" => Some(env.viewport_width / env.viewport_height.max(1e-9)),
            other => parse_media_length(other, env)
                .or_else(|| parse_resolution_dppx(other))
                .or_else(|| parse_ratio(other)),
        }
    };

    let vals: Option<Vec<f64>> = parts.iter().map(|p| resolve(p)).collect();
    let Some(vals) = vals else {
        return false;
    };
    for (idx, &op) in ops.iter().enumerate() {
        let a = vals[idx];
        let b = vals[idx + 1];
        let ok = match op {
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            "=" => (a - b).abs() < 1e-6,
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn parse_media_length(s: &str, env: &MediaEnvironment) -> Option<f64> {
    let t = s.trim();
    if let Some(n) = t.strip_suffix("px") {
        n.trim().parse::<f64>().ok()
    } else if let Some(n) = t.strip_suffix("em") {
        n.trim().parse::<f64>().ok().map(|v| v * env.root_font_size_px)
    } else if let Some(n) = t.strip_suffix("rem") {
        n.trim().parse::<f64>().ok().map(|v| v * env.root_font_size_px)
    } else if let Some(n) = t.strip_suffix("pt") {
        n.trim().parse::<f64>().ok().map(|v| v * (96.0 / 72.0))
    } else if let Some(n) = t.strip_suffix("in") {
        n.trim().parse::<f64>().ok().map(|v| v * 96.0)
    } else if let Some(n) = t.strip_suffix("cm") {
        n.trim().parse::<f64>().ok().map(|v| v * (96.0 / 2.54))
    } else if let Some(n) = t.strip_suffix("mm") {
        n.trim().parse::<f64>().ok().map(|v| v * (96.0 / 25.4))
    } else if t == "0" {
        Some(0.0)
    } else {
        None
    }
}

fn parse_resolution_dppx(s: &str) -> Option<f64> {
    let t = s.trim();
    if let Some(n) = t.strip_suffix("dppx") {
        n.trim().parse::<f64>().ok()
    } else if let Some(n) = t.strip_suffix("dpi") {
        n.trim().parse::<f64>().ok().map(|v| v / 96.0)
    } else if let Some(n) = t.strip_suffix("dpcm") {
        n.trim().parse::<f64>().ok().map(|v| v * 2.54 / 96.0)
    } else if let Some(n) = t.strip_suffix('x') {
        n.trim().parse::<f64>().ok()
    } else {
        None
    }
}

fn parse_ratio(s: &str) -> Option<f64> {
    if let Some((num, den)) = s.split_once('/') {
        let a = num.trim().parse::<f64>().ok()?;
        let b = den.trim().parse::<f64>().ok()?;
        if b > 0.0 {
            Some(a / b)
        } else {
            None
        }
    } else {
        s.trim().parse::<f64>().ok().filter(|&v| v > 0.0)
    }
}

// ============================================================================
// PART 6: C-08 — ScrollIntoViewSolver (`Element.scrollIntoView`)
// ============================================================================

/// Scroll animation behavior (`ScrollIntoViewOptions.behavior`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollBehavior {
    #[default]
    Auto,
    Instant,
    Smooth,
}

/// Logical alignment (`ScrollIntoViewOptions.block` / `inline`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollLogicalPosition {
    #[default]
    Start,
    Center,
    End,
    Nearest,
}

/// Options for `Element.scrollIntoView({ behavior, block, inline })`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollIntoViewOptions {
    pub behavior: ScrollBehavior,
    pub block: ScrollLogicalPosition,
    pub inline: ScrollLogicalPosition,
}

impl Default for ScrollIntoViewOptions {
    fn default() -> Self {
        Self {
            behavior: ScrollBehavior::Auto,
            block: ScrollLogicalPosition::Start,
            inline: ScrollLogicalPosition::Nearest,
        }
    }
}

impl ScrollIntoViewOptions {
    /// Spec `scrollIntoView(alignToTop: bool)` legacy overload.
    pub fn from_align_to_top(align_to_top: bool) -> Self {
        if align_to_top {
            Self {
                behavior: ScrollBehavior::Auto,
                block: ScrollLogicalPosition::Start,
                inline: ScrollLogicalPosition::Nearest,
            }
        } else {
            Self {
                behavior: ScrollBehavior::Auto,
                block: ScrollLogicalPosition::End,
                inline: ScrollLogicalPosition::Nearest,
            }
        }
    }
}

/// Scroll container geometry metrics for `ScrollIntoViewSolver`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollContainerMetrics {
    pub container_id: u64,
    pub viewport_rect: DomRect,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub scroll_width: f64,
    pub scroll_height: f64,
    pub client_width: f64,
    pub client_height: f64,
    pub scroll_padding_top: f64,
    pub scroll_padding_right: f64,
    pub scroll_padding_bottom: f64,
    pub scroll_padding_left: f64,
    pub overflow_x_scrollable: bool,
    pub overflow_y_scrollable: bool,
}

/// Target element geometry metrics for `ScrollIntoViewSolver`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollTargetMetrics {
    pub rect: DomRect,
    pub scroll_margin_top: f64,
    pub scroll_margin_right: f64,
    pub scroll_margin_bottom: f64,
    pub scroll_margin_left: f64,
}

/// Resulting scroll offset update for one ancestor scroll container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollStep {
    pub container_id: u64,
    pub target_scroll_x: f64,
    pub target_scroll_y: f64,
    pub delta_x: f64,
    pub delta_y: f64,
    pub behavior: ScrollBehavior,
}

/// CSSOM View `Element.scrollIntoView()` solver supporting `start`, `center`, `end`,
/// `nearest`, `scroll-margin`, `scroll-padding`, clamping, and nested scroll containers.
pub struct ScrollIntoViewSolver;

impl ScrollIntoViewSolver {
    /// Computes scroll steps for a chain of ancestor scroll containers ordered
    /// from innermost to outermost.
    pub fn solve(
        target: &ScrollTargetMetrics,
        containers_innermost_first: &[ScrollContainerMetrics],
        options: ScrollIntoViewOptions,
    ) -> Vec<ScrollStep> {
        let mut steps = Vec::with_capacity(containers_innermost_first.len());
        // Track target's effective bounding box in viewport coordinates as inner containers scroll
        let mut cur_left = target.rect.left() - target.scroll_margin_left;
        let mut cur_right = target.rect.right() + target.scroll_margin_right;
        let mut cur_top = target.rect.top() - target.scroll_margin_top;
        let mut cur_bottom = target.rect.bottom() + target.scroll_margin_bottom;

        for c in containers_innermost_first {
            let port_left = c.viewport_rect.left() + c.scroll_padding_left;
            let port_right = c.viewport_rect.right() - c.scroll_padding_right;
            let port_top = c.viewport_rect.top() + c.scroll_padding_top;
            let port_bottom = c.viewport_rect.bottom() - c.scroll_padding_bottom;

            let raw_dx = if c.overflow_x_scrollable {
                compute_axis_delta(cur_left, cur_right, port_left, port_right, options.inline)
            } else {
                0.0
            };
            let raw_dy = if c.overflow_y_scrollable {
                compute_axis_delta(cur_top, cur_bottom, port_top, port_bottom, options.block)
            } else {
                0.0
            };

            let max_scroll_x = (c.scroll_width - c.client_width).max(0.0);
            let max_scroll_y = (c.scroll_height - c.client_height).max(0.0);
            let target_x = (c.scroll_x + raw_dx).clamp(0.0, max_scroll_x);
            let target_y = (c.scroll_y + raw_dy).clamp(0.0, max_scroll_y);
            let applied_dx = target_x - c.scroll_x;
            let applied_dy = target_y - c.scroll_y;

            steps.push(ScrollStep {
                container_id: c.container_id,
                target_scroll_x: target_x,
                target_scroll_y: target_y,
                delta_x: applied_dx,
                delta_y: applied_dy,
                behavior: options.behavior,
            });

            // Scrolling the container by (+dx, +dy) shifts the target visually by (-dx, -dy)
            cur_left -= applied_dx;
            cur_right -= applied_dx;
            cur_top -= applied_dy;
            cur_bottom -= applied_dy;
        }
        steps
    }
}

fn compute_axis_delta(
    target_start: f64,
    target_end: f64,
    port_start: f64,
    port_end: f64,
    align: ScrollLogicalPosition,
) -> f64 {
    match align {
        ScrollLogicalPosition::Start => target_start - port_start,
        ScrollLogicalPosition::End => target_end - port_end,
        ScrollLogicalPosition::Center => {
            let target_mid = 0.5 * (target_start + target_end);
            let port_mid = 0.5 * (port_start + port_end);
            target_mid - port_mid
        }
        ScrollLogicalPosition::Nearest => {
            let target_size = target_end - target_start;
            let port_size = port_end - port_start;
            // Already fully inside the scrollport
            if target_start >= port_start && target_end <= port_end {
                0.0
            } else if target_size >= port_size {
                // Larger than scrollport: align start edge
                target_start - port_start
            } else if target_start < port_start {
                // Target extends past start edge
                target_start - port_start
            } else {
                // Target extends past end edge
                target_end - port_end
            }
        }
    }
}

// ============================================================================
// PART 7: C-09..C-10 — StructuredCloneEngine (`structuredClone` + Transferables)
// ============================================================================

/// Errors thrown by the HTML structured clone algorithm (`DataCloneError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredCloneError {
    DataCloneError(String),
    DetachedTransferable(String),
    DuplicateTransferable(u64),
    MissingTransferable(u64),
    InvalidNode(usize),
}

impl fmt::Display for StructuredCloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DataCloneError(msg) => write!(f, "DataCloneError: {msg}"),
            Self::DetachedTransferable(msg) => write!(f, "DataCloneError (detached): {msg}"),
            Self::DuplicateTransferable(id) => {
                write!(f, "DataCloneError: duplicate transferable id {id}")
            }
            Self::MissingTransferable(id) => {
                write!(f, "DataCloneError: missing transferable id {id}")
            }
            Self::InvalidNode(id) => write!(f, "DataCloneError: invalid graph node {id}"),
        }
    }
}

impl std::error::Error for StructuredCloneError {}

/// TypedArray element kind for `structuredClone`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedArrayKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
}

/// Transferable `ArrayBuffer` backing store with detachment semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneableArrayBuffer {
    pub id: u64,
    pub bytes: Vec<u8>,
    pub detached: bool,
}

impl CloneableArrayBuffer {
    pub fn new(id: u64, bytes: Vec<u8>) -> Self {
        Self {
            id,
            bytes,
            detached: false,
        }
    }

    pub fn byte_length(&self) -> usize {
        if self.detached { 0 } else { self.bytes.len() }
    }
}

/// Node identifier within a `StructuredValueGraph` (supports arbitrary cyclic references).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructuredNodeId(pub usize);

/// Value node in a `StructuredValueGraph`.
#[derive(Debug, Clone, PartialEq)]
pub enum StructuredNode {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    BigInt(i128),
    String(String),
    Date {
        epoch_ms: f64,
    },
    RegExp {
        pattern: String,
        flags: String,
    },
    ArrayBuffer {
        buffer_id: u64,
    },
    TypedArray {
        kind: TypedArrayKind,
        buffer_id: u64,
        byte_offset: usize,
        byte_length: usize,
    },
    DataView {
        buffer_id: u64,
        byte_offset: usize,
        byte_length: usize,
    },
    Array(Vec<StructuredNodeId>),
    Object(Vec<(String, StructuredNodeId)>),
    Map(Vec<(StructuredNodeId, StructuredNodeId)>),
    Set(Vec<StructuredNodeId>),
    Error {
        name: String,
        message: String,
        stack: Option<String>,
    },
    DomPoint(DomPointReadOnly),
    DomRect(DomRectReadOnly),
    DomMatrix(DomMatrixReadOnly),
    ImageBitmap {
        bitmap_id: u64,
    },
    UncloneableFunction(String),
    UncloneableSymbol(String),
}

/// Arena-based value graph capable of representing cyclic JS object graphs.
#[derive(Debug, Clone, Default)]
pub struct StructuredValueGraph {
    nodes: Vec<StructuredNode>,
}

impl StructuredValueGraph {
    pub fn new() -> Self {
        Self { nodes: Vec::new() }
    }

    pub fn add_node(&mut self, node: StructuredNode) -> StructuredNodeId {
        let id = StructuredNodeId(self.nodes.len());
        self.nodes.push(node);
        id
    }

    pub fn get(&self, id: StructuredNodeId) -> Option<&StructuredNode> {
        self.nodes.get(id.0)
    }

    pub fn get_mut(&mut self, id: StructuredNodeId) -> Option<&mut StructuredNode> {
        self.nodes.get_mut(id.0)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Transferable object reference passed in `structuredClone(value, { transfer })`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transferable {
    ArrayBuffer(u64),
    ImageBitmap(u64),
}

/// External backing store holding transferable `ArrayBuffer`s and `ImageBitmap`s.
#[derive(Debug, Default)]
pub struct StructuredCloneStore {
    pub array_buffers: HashMap<u64, CloneableArrayBuffer>,
    pub image_bitmaps: HashMap<u64, ImageBitmap>,
    next_id: u64,
}

impl StructuredCloneStore {
    pub fn new() -> Self {
        Self {
            array_buffers: HashMap::new(),
            image_bitmaps: HashMap::new(),
            next_id: 1,
        }
    }

    pub fn insert_array_buffer(&mut self, bytes: Vec<u8>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.array_buffers
            .insert(id, CloneableArrayBuffer::new(id, bytes));
        id
    }

    pub fn insert_image_bitmap(&mut self, bitmap: ImageBitmap) -> u64 {
        let id = bitmap.id();
        self.image_bitmaps.insert(id, bitmap);
        id
    }
}

/// HTML `structuredClone(value, { transfer })` engine with full cyclic graph preservation,
/// shared `ArrayBuffer` view deduplication, and zero-copy transferable detachment.
pub struct StructuredCloneEngine;

impl StructuredCloneEngine {
    /// Clones `root` from `src_graph` (with backing `src_store`) into a new graph and store,
    /// transferring (detaching) any objects listed in `transfer_list`.
    pub fn clone_graph(
        src_graph: &StructuredValueGraph,
        root: StructuredNodeId,
        src_store: &mut StructuredCloneStore,
        transfer_list: &[Transferable],
    ) -> Result<(StructuredValueGraph, StructuredNodeId, StructuredCloneStore), StructuredCloneError>
    {
        // 1. Validate transfer list (no duplicates, no already-detached/closed transferables)
        let mut transfer_buffers = HashSet::new();
        let mut transfer_bitmaps = HashSet::new();
        for &item in transfer_list {
            match item {
                Transferable::ArrayBuffer(id) => {
                    if !transfer_buffers.insert(id) {
                        return Err(StructuredCloneError::DuplicateTransferable(id));
                    }
                    let buf = src_store
                        .array_buffers
                        .get(&id)
                        .ok_or(StructuredCloneError::MissingTransferable(id))?;
                    if buf.detached {
                        return Err(StructuredCloneError::DetachedTransferable(format!(
                            "ArrayBuffer {id} is already detached"
                        )));
                    }
                }
                Transferable::ImageBitmap(id) => {
                    if !transfer_bitmaps.insert(id) {
                        return Err(StructuredCloneError::DuplicateTransferable(id));
                    }
                    let bmp = src_store
                        .image_bitmaps
                        .get(&id)
                        .ok_or(StructuredCloneError::MissingTransferable(id))?;
                    if bmp.is_closed() {
                        return Err(StructuredCloneError::DetachedTransferable(format!(
                            "ImageBitmap {id} is already closed/detached"
                        )));
                    }
                }
            }
        }

        let mut dst_graph = StructuredValueGraph::new();
        let mut dst_store = StructuredCloneStore::new();
        let mut visited: HashMap<StructuredNodeId, StructuredNodeId> = HashMap::new();
        let mut buffer_map: HashMap<u64, u64> = HashMap::new();
        let mut bitmap_map: HashMap<u64, u64> = HashMap::new();

        // Pre-transfer listed ArrayBuffers and ImageBitmaps (zero-copy ownership move)
        for &buf_id in &transfer_buffers {
            let src_buf = src_store
                .array_buffers
                .get_mut(&buf_id)
                .ok_or(StructuredCloneError::MissingTransferable(buf_id))?;
            let moved_bytes = std::mem::take(&mut src_buf.bytes);
            src_buf.detached = true;
            let new_id = dst_store.insert_array_buffer(moved_bytes);
            buffer_map.insert(buf_id, new_id);
        }
        for &bmp_id in &transfer_bitmaps {
            let src_bmp = src_store
                .image_bitmaps
                .get_mut(&bmp_id)
                .ok_or(StructuredCloneError::MissingTransferable(bmp_id))?;
            let moved_bmp = src_bmp.transfer().map_err(|e| {
                StructuredCloneError::DetachedTransferable(e.to_string())
            })?;
            let new_id = dst_store.insert_image_bitmap(moved_bmp);
            bitmap_map.insert(bmp_id, new_id);
        }

        let dst_root = clone_node_recursive(
            src_graph,
            root,
            src_store,
            &mut dst_graph,
            &mut dst_store,
            &mut visited,
            &mut buffer_map,
            &mut bitmap_map,
        )?;

        Ok((dst_graph, dst_root, dst_store))
    }
}

#[allow(clippy::too_many_arguments)]
fn clone_node_recursive(
    src_graph: &StructuredValueGraph,
    node_id: StructuredNodeId,
    src_store: &StructuredCloneStore,
    dst_graph: &mut StructuredValueGraph,
    dst_store: &mut StructuredCloneStore,
    visited: &mut HashMap<StructuredNodeId, StructuredNodeId>,
    buffer_map: &mut HashMap<u64, u64>,
    bitmap_map: &mut HashMap<u64, u64>,
) -> Result<StructuredNodeId, StructuredCloneError> {
    if let Some(&existing) = visited.get(&node_id) {
        return Ok(existing);
    }
    let node = src_graph
        .get(node_id)
        .ok_or(StructuredCloneError::InvalidNode(node_id.0))?;

    match node {
        StructuredNode::Undefined
        | StructuredNode::Null
        | StructuredNode::Bool(_)
        | StructuredNode::Number(_)
        | StructuredNode::BigInt(_)
        | StructuredNode::String(_)
        | StructuredNode::Date { .. }
        | StructuredNode::RegExp { .. }
        | StructuredNode::Error { .. }
        | StructuredNode::DomPoint(_)
        | StructuredNode::DomRect(_)
        | StructuredNode::DomMatrix(_) => {
            let new_id = dst_graph.add_node(node.clone());
            visited.insert(node_id, new_id);
            Ok(new_id)
        }
        StructuredNode::UncloneableFunction(name) => Err(StructuredCloneError::DataCloneError(
            format!("function '{name}' could not be cloned"),
        )),
        StructuredNode::UncloneableSymbol(desc) => Err(StructuredCloneError::DataCloneError(
            format!("Symbol({desc}) could not be cloned"),
        )),
        StructuredNode::ArrayBuffer { buffer_id } => {
            let dst_buf_id = resolve_cloned_buffer(*buffer_id, src_store, dst_store, buffer_map)?;
            let new_id = dst_graph.add_node(StructuredNode::ArrayBuffer {
                buffer_id: dst_buf_id,
            });
            visited.insert(node_id, new_id);
            Ok(new_id)
        }
        StructuredNode::TypedArray {
            kind,
            buffer_id,
            byte_offset,
            byte_length,
        } => {
            let dst_buf_id = resolve_cloned_buffer(*buffer_id, src_store, dst_store, buffer_map)?;
            let new_id = dst_graph.add_node(StructuredNode::TypedArray {
                kind: *kind,
                buffer_id: dst_buf_id,
                byte_offset: *byte_offset,
                byte_length: *byte_length,
            });
            visited.insert(node_id, new_id);
            Ok(new_id)
        }
        StructuredNode::DataView {
            buffer_id,
            byte_offset,
            byte_length,
        } => {
            let dst_buf_id = resolve_cloned_buffer(*buffer_id, src_store, dst_store, buffer_map)?;
            let new_id = dst_graph.add_node(StructuredNode::DataView {
                buffer_id: dst_buf_id,
                byte_offset: *byte_offset,
                byte_length: *byte_length,
            });
            visited.insert(node_id, new_id);
            Ok(new_id)
        }
        StructuredNode::ImageBitmap { bitmap_id } => {
            let dst_bmp_id = if let Some(&mapped) = bitmap_map.get(bitmap_id) {
                mapped
            } else {
                let src_bmp = src_store
                    .image_bitmaps
                    .get(bitmap_id)
                    .ok_or(StructuredCloneError::MissingTransferable(*bitmap_id))?;
                if src_bmp.is_closed() {
                    return Err(StructuredCloneError::DetachedTransferable(format!(
                        "ImageBitmap {bitmap_id} is closed"
                    )));
                }
                let cloned = ImageBitmap::from_rgba(
                    src_bmp.width(),
                    src_bmp.height(),
                    src_bmp.pixels().to_vec(),
                    src_bmp.is_premultiplied(),
                )
                .map_err(|e| StructuredCloneError::DataCloneError(e.to_string()))?;
                let new_bmp_id = dst_store.insert_image_bitmap(cloned);
                bitmap_map.insert(*bitmap_id, new_bmp_id);
                new_bmp_id
            };
            let new_id = dst_graph.add_node(StructuredNode::ImageBitmap {
                bitmap_id: dst_bmp_id,
            });
            visited.insert(node_id, new_id);
            Ok(new_id)
        }
        StructuredNode::Array(items) => {
            // Reserve placeholder first to handle self-referential cycles
            let new_id = dst_graph.add_node(StructuredNode::Array(Vec::new()));
            visited.insert(node_id, new_id);
            let mut cloned_items = Vec::with_capacity(items.len());
            for &child in items {
                cloned_items.push(clone_node_recursive(
                    src_graph, child, src_store, dst_graph, dst_store, visited, buffer_map,
                    bitmap_map,
                )?);
            }
            if let Some(StructuredNode::Array(dst_items)) = dst_graph.get_mut(new_id) {
                *dst_items = cloned_items;
            }
            Ok(new_id)
        }
        StructuredNode::Object(props) => {
            let new_id = dst_graph.add_node(StructuredNode::Object(Vec::new()));
            visited.insert(node_id, new_id);
            let mut cloned_props = Vec::with_capacity(props.len());
            for (k, v) in props {
                let cv = clone_node_recursive(
                    src_graph, *v, src_store, dst_graph, dst_store, visited, buffer_map, bitmap_map,
                )?;
                cloned_props.push((k.clone(), cv));
            }
            if let Some(StructuredNode::Object(dst_props)) = dst_graph.get_mut(new_id) {
                *dst_props = cloned_props;
            }
            Ok(new_id)
        }
        StructuredNode::Map(entries) => {
            let new_id = dst_graph.add_node(StructuredNode::Map(Vec::new()));
            visited.insert(node_id, new_id);
            let mut cloned_entries = Vec::with_capacity(entries.len());
            for (k, v) in entries {
                let ck = clone_node_recursive(
                    src_graph, *k, src_store, dst_graph, dst_store, visited, buffer_map, bitmap_map,
                )?;
                let cv = clone_node_recursive(
                    src_graph, *v, src_store, dst_graph, dst_store, visited, buffer_map, bitmap_map,
                )?;
                cloned_entries.push((ck, cv));
            }
            if let Some(StructuredNode::Map(dst_entries)) = dst_graph.get_mut(new_id) {
                *dst_entries = cloned_entries;
            }
            Ok(new_id)
        }
        StructuredNode::Set(entries) => {
            let new_id = dst_graph.add_node(StructuredNode::Set(Vec::new()));
            visited.insert(node_id, new_id);
            let mut cloned_entries = Vec::with_capacity(entries.len());
            for &v in entries {
                let cv = clone_node_recursive(
                    src_graph, v, src_store, dst_graph, dst_store, visited, buffer_map, bitmap_map,
                )?;
                cloned_entries.push(cv);
            }
            if let Some(StructuredNode::Set(dst_entries)) = dst_graph.get_mut(new_id) {
                *dst_entries = cloned_entries;
            }
            Ok(new_id)
        }
    }
}

fn resolve_cloned_buffer(
    src_buf_id: u64,
    src_store: &StructuredCloneStore,
    dst_store: &mut StructuredCloneStore,
    buffer_map: &mut HashMap<u64, u64>,
) -> Result<u64, StructuredCloneError> {
    if let Some(&mapped) = buffer_map.get(&src_buf_id) {
        return Ok(mapped);
    }
    let src_buf = src_store
        .array_buffers
        .get(&src_buf_id)
        .ok_or(StructuredCloneError::MissingTransferable(src_buf_id))?;
    if src_buf.detached {
        return Err(StructuredCloneError::DetachedTransferable(format!(
            "ArrayBuffer {src_buf_id} is detached"
        )));
    }
    let new_id = dst_store.insert_array_buffer(src_buf.bytes.clone());
    buffer_map.insert(src_buf_id, new_id);
    Ok(new_id)
}
