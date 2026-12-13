//! GLSL ES 1.00 Static Semantic Validator & Program Link Verifier.
//!
//! Validates OpenGL ES Shading Language 1.00 / WebGL 1.0 rules before shader compilation or
//! program linking:
//! - Default & explicit precision qualifier rules (including mandatory fragment `float` precision)
//! - Full GLSL ES 1.00 reserved keyword & `gl_`/`__` identifier checks
//! - Storage qualifier & stage legality (`attribute` forbidden in fragment shader, `gl_FragColor`
//!   and `discard` forbidden in vertex shader, read-only built-in write protection)
//! - Exact swizzle validation (component bounds `.z` on `vec2`, mixed sets `.xg`, length <= 4,
//!   and duplicate L-value swizzle rejection)
//! - Expression & statement type checking with strict GLSL ES 1.00 no-implicit-conversion rules
//! - Vertex-to-fragment link verification (matching varying types/precisions/arrays, matching
//!   shared uniform types/precisions, and WebGL 1.0 resource limits).
#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use crate::glsl_es::preprocess_glsl_es;

/// GLSL ES 1.00 shader stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShaderStage {
    Vertex,
    Fragment,
}

/// GLSL ES 1.00 precision qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrecisionQualifier {
    Lowp,
    Mediump,
    Highp,
}

impl PrecisionQualifier {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "lowp" => Some(Self::Lowp),
            "mediump" => Some(Self::Mediump),
            "highp" => Some(Self::Highp),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lowp => "lowp",
            Self::Mediump => "mediump",
            Self::Highp => "highp",
        }
    }
}

/// GLSL ES 1.00 storage qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StorageQualifier {
    #[default]
    None,
    Const,
    Attribute,
    Uniform,
    Varying,
}

/// GLSL ES 1.00 value type (scalars, vectors, matrices, samplers, structs, arrays, void).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ValType {
    Void,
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
    Struct(String),
    Array(Box<ValType>, usize),
}

impl ValType {
    /// Parses a built-in GLSL ES 1.00 type name.
    pub fn parse_builtin(s: &str) -> Option<Self> {
        match s {
            "void" => Some(Self::Void),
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

    pub fn display_name(&self) -> String {
        match self {
            Self::Void => "void".into(),
            Self::Float => "float".into(),
            Self::Vec2 => "vec2".into(),
            Self::Vec3 => "vec3".into(),
            Self::Vec4 => "vec4".into(),
            Self::Int => "int".into(),
            Self::Ivec2 => "ivec2".into(),
            Self::Ivec3 => "ivec3".into(),
            Self::Ivec4 => "ivec4".into(),
            Self::Bool => "bool".into(),
            Self::Bvec2 => "bvec2".into(),
            Self::Bvec3 => "bvec3".into(),
            Self::Bvec4 => "bvec4".into(),
            Self::Mat2 => "mat2".into(),
            Self::Mat3 => "mat3".into(),
            Self::Mat4 => "mat4".into(),
            Self::Sampler2D => "sampler2D".into(),
            Self::SamplerCube => "samplerCube".into(),
            Self::Struct(n) => n.clone(),
            Self::Array(inner, len) => format!("{}[{len}]", inner.display_name()),
        }
    }

    pub const fn is_scalar(&self) -> bool {
        matches!(self, Self::Float | Self::Int | Self::Bool)
    }

    pub const fn is_numeric_scalar(&self) -> bool {
        matches!(self, Self::Float | Self::Int)
    }

    pub const fn is_vector(&self) -> bool {
        matches!(
            self,
            Self::Vec2
                | Self::Vec3
                | Self::Vec4
                | Self::Ivec2
                | Self::Ivec3
                | Self::Ivec4
                | Self::Bvec2
                | Self::Bvec3
                | Self::Bvec4
        )
    }

    pub const fn is_matrix(&self) -> bool {
        matches!(self, Self::Mat2 | Self::Mat3 | Self::Mat4)
    }

    pub const fn is_sampler(&self) -> bool {
        matches!(self, Self::Sampler2D | Self::SamplerCube)
    }

    pub const fn is_float_based(&self) -> bool {
        matches!(
            self,
            Self::Float | Self::Vec2 | Self::Vec3 | Self::Vec4 | Self::Mat2 | Self::Mat3 | Self::Mat4
        )
    }

    pub const fn is_int_based(&self) -> bool {
        matches!(self, Self::Int | Self::Ivec2 | Self::Ivec3 | Self::Ivec4)
    }

    pub const fn is_bool_based(&self) -> bool {
        matches!(self, Self::Bool | Self::Bvec2 | Self::Bvec3 | Self::Bvec4)
    }

    /// Vector length (`2`, `3`, `4`), or `None` if not a vector.
    pub const fn vector_len(&self) -> Option<usize> {
        match self {
            Self::Vec2 | Self::Ivec2 | Self::Bvec2 => Some(2),
            Self::Vec3 | Self::Ivec3 | Self::Bvec3 => Some(3),
            Self::Vec4 | Self::Ivec4 | Self::Bvec4 => Some(4),
            _ => None,
        }
    }

    /// Matrix dimension `N` for `matN`, or `None`.
    pub const fn matrix_dim(&self) -> Option<usize> {
        match self {
            Self::Mat2 => Some(2),
            Self::Mat3 => Some(3),
            Self::Mat4 => Some(4),
            _ => None,
        }
    }

    /// Underlying scalar element type for scalars, vectors, and matrices.
    pub const fn scalar_type(&self) -> Option<ValType> {
        match self {
            Self::Float
            | Self::Vec2
            | Self::Vec3
            | Self::Vec4
            | Self::Mat2
            | Self::Mat3
            | Self::Mat4 => Some(Self::Float),
            Self::Int | Self::Ivec2 | Self::Ivec3 | Self::Ivec4 => Some(Self::Int),
            Self::Bool | Self::Bvec2 | Self::Bvec3 | Self::Bvec4 => Some(Self::Bool),
            _ => None,
        }
    }

    /// Constructs a vector type of `len` (1..=4) from a scalar type (`Float`, `Int`, `Bool`).
    pub fn make_vector(scalar: &ValType, len: usize) -> Option<Self> {
        match (scalar, len) {
            (Self::Float, 1) => Some(Self::Float),
            (Self::Float, 2) => Some(Self::Vec2),
            (Self::Float, 3) => Some(Self::Vec3),
            (Self::Float, 4) => Some(Self::Vec4),
            (Self::Int, 1) => Some(Self::Int),
            (Self::Int, 2) => Some(Self::Ivec2),
            (Self::Int, 3) => Some(Self::Ivec3),
            (Self::Int, 4) => Some(Self::Ivec4),
            (Self::Bool, 1) => Some(Self::Bool),
            (Self::Bool, 2) => Some(Self::Bvec2),
            (Self::Bool, 3) => Some(Self::Bvec3),
            (Self::Bool, 4) => Some(Self::Bvec4),
            _ => None,
        }
    }

    /// Returns whether this type requires a float precision qualifier in GLSL ES 1.00.
    pub fn requires_float_precision(&self) -> bool {
        match self {
            Self::Float
            | Self::Vec2
            | Self::Vec3
            | Self::Vec4
            | Self::Mat2
            | Self::Mat3
            | Self::Mat4 => true,
            Self::Array(inner, _) => inner.requires_float_precision(),
            _ => false,
        }
    }

    /// Returns whether this type is allowed as a vertex `attribute` (GLSL ES 1.00 §4.3.3).
    pub const fn can_be_attribute(&self) -> bool {
        matches!(
            self,
            Self::Float | Self::Vec2 | Self::Vec3 | Self::Vec4 | Self::Mat2 | Self::Mat3 | Self::Mat4
        )
    }

    /// Returns whether this type is allowed as a `varying` (GLSL ES 1.00 §4.3.5).
    pub fn can_be_varying(&self) -> bool {
        match self {
            Self::Float
            | Self::Vec2
            | Self::Vec3
            | Self::Vec4
            | Self::Mat2
            | Self::Mat3
            | Self::Mat4 => true,
            Self::Array(inner, _) => matches!(
                inner.as_ref(),
                Self::Float
                    | Self::Vec2
                    | Self::Vec3
                    | Self::Vec4
                    | Self::Mat2
                    | Self::Mat3
                    | Self::Mat4
            ),
            _ => false,
        }
    }

    /// Number of 4-component vector slots consumed for resource-limit accounting.
    pub fn vec4_slots(&self) -> usize {
        match self {
            Self::Void => 0,
            Self::Float
            | Self::Vec2
            | Self::Vec3
            | Self::Vec4
            | Self::Int
            | Self::Ivec2
            | Self::Ivec3
            | Self::Ivec4
            | Self::Bool
            | Self::Bvec2
            | Self::Bvec3
            | Self::Bvec4
            | Self::Sampler2D
            | Self::SamplerCube => 1,
            Self::Mat2 => 2,
            Self::Mat3 => 3,
            Self::Mat4 => 4,
            Self::Struct(_) => 1,
            Self::Array(inner, len) => inner.vec4_slots().saturating_mul(*len),
        }
    }

    /// Total scalar components in a type (for constructor argument counting).
    pub fn component_count(&self) -> Option<usize> {
        match self {
            Self::Float | Self::Int | Self::Bool => Some(1),
            Self::Vec2 | Self::Ivec2 | Self::Bvec2 => Some(2),
            Self::Vec3 | Self::Ivec3 | Self::Bvec3 => Some(3),
            Self::Vec4 | Self::Ivec4 | Self::Bvec4 | Self::Mat2 => Some(4),
            Self::Mat3 => Some(9),
            Self::Mat4 => Some(16),
            _ => None,
        }
    }
}

/// Specific semantic error code emitted by the GLSL ES 1.00 validator & link verifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagnosticCode {
    SyntaxError,
    PreprocessorError,
    ReservedKeyword,
    ReservedIdentifierPrefix,
    MissingFragmentFloatPrecision,
    InvalidPrecisionTarget,
    AttributeInFragmentShader,
    AttributeInvalidType,
    AttributeInitializerForbidden,
    VaryingInvalidType,
    VaryingInitializerForbidden,
    UniformInitializerForbidden,
    BuiltInWrongStage,
    ReadOnlyWrite,
    DuplicateDeclaration,
    UndeclaredIdentifier,
    MissingMainFunction,
    InvalidMainSignature,
    SwizzleOutOfBounds,
    SwizzleMixedSets,
    SwizzleTooLong,
    SwizzleOnNonVector,
    SwizzleDuplicateLValue,
    InvalidFieldAccess,
    TypeMismatch,
    InvalidBinaryOp,
    InvalidUnaryOp,
    InvalidConditionType,
    InvalidReturnType,
    InvalidCallArgs,
    UnknownFunction,
    InvalidArrayIndex,
    InvalidArraySize,
    DerivativesExtensionRequired,
    LinkVaryingTypeMismatch,
    LinkVaryingPrecisionMismatch,
    LinkVaryingNotDeclaredInVertex,
    LinkUniformTypeMismatch,
    LinkUniformPrecisionMismatch,
    LinkResourceLimitExceeded,
    LinkFragColorAndFragDataConflict,
}

/// Single diagnostic message with 1-based source line and column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationDiagnostic {
    pub code: DiagnosticCode,
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl std::fmt::Display for ValidationDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ERROR: {}:{}: [{:?}] {}",
            self.line, self.col, self.code, self.message
        )
    }
}

/// Validated interface variable declaration (`attribute`, `uniform`, or `varying`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedVar {
    pub name: String,
    pub qualifier: StorageQualifier,
    pub ty: ValType,
    pub precision: Option<PrecisionQualifier>,
    pub line: usize,
}

/// Complete report produced by [`validate_glsl_es`].
#[derive(Debug, Clone)]
pub struct ValidationReport {
    pub stage: ShaderStage,
    pub diagnostics: Vec<ValidationDiagnostic>,
    pub attributes: Vec<ValidatedVar>,
    pub uniforms: Vec<ValidatedVar>,
    pub varyings: Vec<ValidatedVar>,
    pub default_float_precision: Option<PrecisionQualifier>,
    pub default_int_precision: Option<PrecisionQualifier>,
    pub has_main: bool,
    pub writes_gl_position: bool,
    pub writes_gl_frag_color: bool,
    pub writes_gl_frag_data: bool,
    pub uses_derivatives: bool,
    pub derivatives_extension_enabled: bool,
}

impl ValidationReport {
    /// Returns `true` if validation completed with zero errors.
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }

    /// Returns `true` if any diagnostic matches `code`.
    pub fn has_error(&self, code: DiagnosticCode) -> bool {
        self.diagnostics.iter().any(|d| d.code == code)
    }

    /// Formats all diagnostics into an OpenGL-style shader info log string.
    pub fn info_log(&self) -> String {
        self.diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// WebGL 1.0 / OpenGL ES 2.0 implementation resource limits for link verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlslLimits {
    pub max_vertex_attribs: usize,
    pub max_varying_vectors: usize,
    pub max_vertex_uniform_vectors: usize,
    pub max_fragment_uniform_vectors: usize,
}

impl Default for GlslLimits {
    fn default() -> Self {
        Self {
            max_vertex_attribs: 16,
            max_varying_vectors: 8,
            max_vertex_uniform_vectors: 128,
            max_fragment_uniform_vectors: 64,
        }
    }
}

/// Result of verifying a linked vertex + fragment shader program.
#[derive(Debug, Clone)]
pub struct LinkValidationReport {
    pub vertex: ValidationReport,
    pub fragment: ValidationReport,
    pub link_diagnostics: Vec<ValidationDiagnostic>,
}

impl LinkValidationReport {
    /// Returns `true` if both shaders and all cross-stage link checks passed.
    pub fn is_ok(&self) -> bool {
        self.vertex.is_ok() && self.fragment.is_ok() && self.link_diagnostics.is_empty()
    }

    /// Returns `true` if any shader or link diagnostic has the given [`DiagnosticCode`].
    pub fn has_error(&self, code: DiagnosticCode) -> bool {
        self.vertex.has_error(code)
            || self.fragment.has_error(code)
            || self.link_diagnostics.iter().any(|d| d.code == code)
    }
}

// ---------------------------------------------------------------------------
// GLSL ES 1.00 Reserved Keywords (Specification Section 3.6)
// ---------------------------------------------------------------------------

/// Reserved-for-future-use keywords in GLSL ES 1.00 that MUST be rejected as identifiers.
pub const GLSL_ES_FUTURE_RESERVED_KEYWORDS: &[&str] = &[
    "asm",
    "class",
    "union",
    "enum",
    "typedef",
    "template",
    "this",
    "packed",
    "goto",
    "switch",
    "default",
    "inline",
    "noinline",
    "volatile",
    "public",
    "static",
    "extern",
    "external",
    "interface",
    "flat",
    "long",
    "short",
    "double",
    "half",
    "fixed",
    "unsigned",
    "superp",
    "input",
    "output",
    "hvec2",
    "hvec3",
    "hvec4",
    "dvec2",
    "dvec3",
    "dvec4",
    "fvec2",
    "fvec3",
    "fvec4",
    "sampler1D",
    "sampler3D",
    "sampler1DShadow",
    "sampler2DShadow",
    "sampler2DRect",
    "sampler3DRect",
    "sampler2DRectShadow",
    "sizeof",
    "cast",
    "namespace",
    "using",
    "centroid",
    "patch",
    "sample",
    "subroutine",
    "common",
    "partition",
    "active",
    "filter",
    "resource",
    "noperspective",
    "smooth",
];

/// Active GLSL ES 1.00 language keywords that cannot be used as variable/function names.
pub const GLSL_ES_ACTIVE_KEYWORDS: &[&str] = &[
    "attribute",
    "const",
    "uniform",
    "varying",
    "break",
    "continue",
    "do",
    "for",
    "while",
    "if",
    "else",
    "in",
    "out",
    "inout",
    "float",
    "int",
    "void",
    "bool",
    "true",
    "false",
    "lowp",
    "mediump",
    "highp",
    "precision",
    "invariant",
    "discard",
    "return",
    "mat2",
    "mat3",
    "mat4",
    "vec2",
    "vec3",
    "vec4",
    "ivec2",
    "ivec3",
    "ivec4",
    "bvec2",
    "bvec3",
    "bvec4",
    "sampler2D",
    "samplerCube",
    "struct",
];

/// Returns `true` if `ident` is a GLSL ES 1.00 future-reserved keyword.
pub fn is_future_reserved_keyword(ident: &str) -> bool {
    GLSL_ES_FUTURE_RESERVED_KEYWORDS.contains(&ident)
}

/// Returns `true` if `ident` is any GLSL ES 1.00 keyword (active or reserved for future use).
pub fn is_reserved_keyword(ident: &str) -> bool {
    GLSL_ES_ACTIVE_KEYWORDS.contains(&ident) || is_future_reserved_keyword(ident)
}

/// Returns `true` if a user-defined identifier violates GLSL ES 1.00 §3.7 (`gl_` prefix or `__`).
pub fn has_reserved_identifier_prefix(ident: &str) -> bool {
    ident.starts_with("gl_") || ident.contains("__")
}

// ---------------------------------------------------------------------------
// Swizzle Validator (GLSL ES 1.00 Section 5.5)
// ---------------------------------------------------------------------------

/// Validates a vector swizzle (e.g., `.xyz`, `.rgba`, `.st`) against `base_ty`.
/// When `is_lvalue` is `true`, duplicate components (e.g., `v.xx = ...`) are rejected.
pub fn validate_swizzle(
    base_ty: &ValType,
    swizzle: &str,
    is_lvalue: bool,
) -> Result<ValType, DiagnosticCode> {
    let Some(vec_len) = base_ty.vector_len() else {
        return Err(DiagnosticCode::SwizzleOnNonVector);
    };
    if swizzle.is_empty() || swizzle.len() > 4 {
        return Err(DiagnosticCode::SwizzleTooLong);
    }

    let mut set_id: Option<u8> = None;
    let mut used_mask: u8 = 0;

    for ch in swizzle.chars() {
        let (this_set, comp_idx) = match ch {
            'x' => (0u8, 0usize),
            'y' => (0, 1),
            'z' => (0, 2),
            'w' => (0, 3),
            'r' => (1, 0),
            'g' => (1, 1),
            'b' => (1, 2),
            'a' => (1, 3),
            's' => (2, 0),
            't' => (2, 1),
            'p' => (2, 2),
            'q' => (2, 3),
            _ => return Err(DiagnosticCode::InvalidFieldAccess),
        };

        if let Some(prev) = set_id {
            if prev != this_set {
                return Err(DiagnosticCode::SwizzleMixedSets);
            }
        } else {
            set_id = Some(this_set);
        }

        if comp_idx >= vec_len {
            return Err(DiagnosticCode::SwizzleOutOfBounds);
        }

        let bit = 1u8 << comp_idx;
        if is_lvalue && (used_mask & bit) != 0 {
            return Err(DiagnosticCode::SwizzleDuplicateLValue);
        }
        used_mask |= bit;
    }

    let scalar = base_ty.scalar_type().unwrap_or(ValType::Float);
    ValType::make_vector(&scalar, swizzle.len()).ok_or(DiagnosticCode::SwizzleTooLong)
}

// ---------------------------------------------------------------------------
// Lexer with Line/Column Tracking
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum TokKind {
    Ident(String),
    IntLit(i64),
    FloatLit(f32),
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dot,
    Question,
    Colon,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Tilde,
    Eq,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PlusPlus,
    MinusMinus,
    AndAnd,
    OrOr,
    CaretCaret,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    line: usize,
    col: usize,
}

fn lex_glsl(src: &str) -> Vec<Token> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut col = 1usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            col = 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            col += 1;
            i += 1;
            continue;
        }

        let start_col = col;
        // Identifier or keyword.
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            col += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
                col += 1;
            }
            tokens.push(Token {
                kind: TokKind::Ident(src[start..i].to_string()),
                line,
                col: start_col,
            });
            continue;
        }

        // Number literal (int or float, including `.5` and hex `0x...`).
        if b.is_ascii_digit()
            || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            let mut is_float = b == b'.';
            if b == b'0' && i + 1 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                col += 2;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                    col += 1;
                }
                let val = i64::from_str_radix(&src[start + 2..i], 16).unwrap_or(0);
                tokens.push(Token {
                    kind: TokKind::IntLit(val),
                    line,
                    col: start_col,
                });
                continue;
            }

            i += 1;
            col += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
                col += 1;
            }
            if !is_float && i < bytes.len() && bytes[i] == b'.' {
                is_float = true;
                i += 1;
                col += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                    col += 1;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                is_float = true;
                i += 1;
                col += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                    col += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                    col += 1;
                }
            }
            if is_float && i < bytes.len() && (bytes[i] == b'f' || bytes[i] == b'F') {
                i += 1;
                col += 1;
            }
            let text = src[start..i].trim_end_matches(['f', 'F']);
            if is_float {
                let val = text.parse::<f32>().unwrap_or(0.0);
                tokens.push(Token {
                    kind: TokKind::FloatLit(val),
                    line,
                    col: start_col,
                });
            } else {
                let val = text.parse::<i64>().unwrap_or(0);
                tokens.push(Token {
                    kind: TokKind::IntLit(val),
                    line,
                    col: start_col,
                });
            }
            continue;
        }

        // Two-character operators.
        let next = bytes.get(i + 1).copied();
        let two = match (b, next) {
            (b'=', Some(b'=')) => Some(TokKind::EqEq),
            (b'!', Some(b'=')) => Some(TokKind::BangEq),
            (b'<', Some(b'=')) => Some(TokKind::LtEq),
            (b'>', Some(b'=')) => Some(TokKind::GtEq),
            (b'+', Some(b'=')) => Some(TokKind::PlusEq),
            (b'-', Some(b'=')) => Some(TokKind::MinusEq),
            (b'*', Some(b'=')) => Some(TokKind::StarEq),
            (b'/', Some(b'=')) => Some(TokKind::SlashEq),
            (b'+', Some(b'+')) => Some(TokKind::PlusPlus),
            (b'-', Some(b'-')) => Some(TokKind::MinusMinus),
            (b'&', Some(b'&')) => Some(TokKind::AndAnd),
            (b'|', Some(b'|')) => Some(TokKind::OrOr),
            (b'^', Some(b'^')) => Some(TokKind::CaretCaret),
            _ => None,
        };
        if let Some(kind) = two {
            tokens.push(Token {
                kind,
                line,
                col: start_col,
            });
            i += 2;
            col += 2;
            continue;
        }

        let one = match b {
            b'(' => Some(TokKind::LParen),
            b')' => Some(TokKind::RParen),
            b'{' => Some(TokKind::LBrace),
            b'}' => Some(TokKind::RBrace),
            b'[' => Some(TokKind::LBracket),
            b']' => Some(TokKind::RBracket),
            b';' => Some(TokKind::Semi),
            b',' => Some(TokKind::Comma),
            b'.' => Some(TokKind::Dot),
            b'?' => Some(TokKind::Question),
            b':' => Some(TokKind::Colon),
            b'+' => Some(TokKind::Plus),
            b'-' => Some(TokKind::Minus),
            b'*' => Some(TokKind::Star),
            b'/' => Some(TokKind::Slash),
            b'%' => Some(TokKind::Percent),
            b'!' => Some(TokKind::Bang),
            b'~' => Some(TokKind::Tilde),
            b'=' => Some(TokKind::Eq),
            b'<' => Some(TokKind::Lt),
            b'>' => Some(TokKind::Gt),
            _ => None,
        };
        if let Some(kind) = one {
            tokens.push(Token {
                kind,
                line,
                col: start_col,
            });
        }
        i += 1;
        col += 1;
    }

    tokens.push(Token {
        kind: TokKind::Eof,
        line,
        col,
    });
    tokens
}

// ---------------------------------------------------------------------------
// Semantic Analyzer & Type Checker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct VarSymbol {
    ty: ValType,
    writable: bool,
    #[allow(dead_code)]
    qualifier: StorageQualifier,
}

#[derive(Debug, Clone)]
struct FuncSig {
    return_type: ValType,
    param_types: Vec<ValType>,
}

#[derive(Debug, Clone)]
struct ExprResult {
    ty: Option<ValType>,
    is_lvalue: bool,
    writable: bool,
    /// Name of a tracked built-in if this expression directly refers to `gl_Position`,
    /// `gl_FragColor`, or `gl_FragData[...]`.
    builtin_write_target: Option<String>,
    /// Set if this expression is an lvalue with duplicate swizzle components (e.g. `v.xx`).
    has_dup_swizzle: bool,
}

impl ExprResult {
    fn rvalue(ty: Option<ValType>) -> Self {
        Self {
            ty,
            is_lvalue: false,
            writable: false,
            builtin_write_target: None,
            has_dup_swizzle: false,
        }
    }
}

struct Validator {
    stage: ShaderStage,
    tokens: Vec<Token>,
    pos: usize,
    diagnostics: Vec<ValidationDiagnostic>,
    scopes: Vec<HashMap<String, VarSymbol>>,
    structs: HashMap<String, HashMap<String, ValType>>,
    functions: HashMap<String, Vec<FuncSig>>,
    attributes: Vec<ValidatedVar>,
    uniforms: Vec<ValidatedVar>,
    varyings: Vec<ValidatedVar>,
    default_float_precision: Option<PrecisionQualifier>,
    default_int_precision: Option<PrecisionQualifier>,
    has_main: bool,
    writes_gl_position: bool,
    writes_gl_frag_color: bool,
    writes_gl_frag_data: bool,
    uses_derivatives: bool,
    derivatives_extension_enabled: bool,
    current_return_type: Option<ValType>,
}

impl Validator {
    fn new(stage: ShaderStage, tokens: Vec<Token>, derivatives_ext: bool) -> Self {
        let mut v = Self {
            stage,
            tokens,
            pos: 0,
            diagnostics: Vec::new(),
            scopes: vec![HashMap::new()],
            structs: HashMap::new(),
            functions: HashMap::new(),
            attributes: Vec::new(),
            uniforms: Vec::new(),
            varyings: Vec::new(),
            // GLSL ES 1.00 §4.5.3: vertex shader has default `highp float` & `highp int`;
            // fragment shader has default `mediump int` and NO default `float` precision!
            default_float_precision: match stage {
                ShaderStage::Vertex => Some(PrecisionQualifier::Highp),
                ShaderStage::Fragment => None,
            },
            default_int_precision: match stage {
                ShaderStage::Vertex => Some(PrecisionQualifier::Highp),
                ShaderStage::Fragment => Some(PrecisionQualifier::Mediump),
            },
            has_main: false,
            writes_gl_position: false,
            writes_gl_frag_color: false,
            writes_gl_frag_data: false,
            uses_derivatives: false,
            derivatives_extension_enabled: derivatives_ext,
            current_return_type: None,
        };
        v.register_builtins();
        v
    }

    fn register_builtins(&mut self) {
        let global = &mut self.scopes[0];
        // Depth range struct uniform available in both stages.
        let mut depth_range_fields = HashMap::new();
        depth_range_fields.insert("near".into(), ValType::Float);
        depth_range_fields.insert("far".into(), ValType::Float);
        depth_range_fields.insert("diff".into(), ValType::Float);
        self.structs
            .insert("gl_DepthRangeParameters".into(), depth_range_fields);
        global.insert(
            "gl_DepthRange".into(),
            VarSymbol {
                ty: ValType::Struct("gl_DepthRangeParameters".into()),
                writable: false,
                qualifier: StorageQualifier::Uniform,
            },
        );

        match self.stage {
            ShaderStage::Vertex => {
                global.insert(
                    "gl_Position".into(),
                    VarSymbol {
                        ty: ValType::Vec4,
                        writable: true,
                        qualifier: StorageQualifier::None,
                    },
                );
                global.insert(
                    "gl_PointSize".into(),
                    VarSymbol {
                        ty: ValType::Float,
                        writable: true,
                        qualifier: StorageQualifier::None,
                    },
                );
            }
            ShaderStage::Fragment => {
                global.insert(
                    "gl_FragColor".into(),
                    VarSymbol {
                        ty: ValType::Vec4,
                        writable: true,
                        qualifier: StorageQualifier::None,
                    },
                );
                global.insert(
                    "gl_FragData".into(),
                    VarSymbol {
                        ty: ValType::Array(Box::new(ValType::Vec4), 8),
                        writable: true,
                        qualifier: StorageQualifier::None,
                    },
                );
                global.insert(
                    "gl_FragCoord".into(),
                    VarSymbol {
                        ty: ValType::Vec4,
                        writable: false,
                        qualifier: StorageQualifier::None,
                    },
                );
                global.insert(
                    "gl_FrontFacing".into(),
                    VarSymbol {
                        ty: ValType::Bool,
                        writable: false,
                        qualifier: StorageQualifier::None,
                    },
                );
                global.insert(
                    "gl_PointCoord".into(),
                    VarSymbol {
                        ty: ValType::Vec2,
                        writable: false,
                        qualifier: StorageQualifier::None,
                    },
                );
            }
        }
    }

    #[inline]
    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    #[inline]
    fn peek_at(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    #[inline]
    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn eat(&mut self, kind: &TokKind) -> bool {
        if &self.peek().kind == kind {
            self.bump();
            true
        } else {
            false
        }
    }

    fn emit(&mut self, code: DiagnosticCode, line: usize, col: usize, msg: impl Into<String>) {
        self.diagnostics.push(ValidationDiagnostic {
            code,
            line,
            col,
            message: msg.into(),
        });
    }

    fn lookup_var(&self, name: &str) -> Option<&VarSymbol> {
        for scope in self.scopes.iter().rev() {
            if let Some(sym) = scope.get(name) {
                return Some(sym);
            }
        }
        None
    }

    fn declare_var(
        &mut self,
        name: String,
        sym: VarSymbol,
        line: usize,
        col: usize,
    ) {
        if is_future_reserved_keyword(&name) {
            self.emit(
                DiagnosticCode::ReservedKeyword,
                line,
                col,
                format!("'{name}' is a reserved keyword in GLSL ES 1.00"),
            );
            return;
        }
        if has_reserved_identifier_prefix(&name) {
            self.emit(
                DiagnosticCode::ReservedIdentifierPrefix,
                line,
                col,
                format!("identifier '{name}' uses reserved prefix 'gl_' or '__'"),
            );
            return;
        }
        if let Some(scope) = self.scopes.last_mut() {
            if scope.contains_key(&name) {
                self.emit(
                    DiagnosticCode::DuplicateDeclaration,
                    line,
                    col,
                    format!("redeclaration of '{name}' in the same scope"),
                );
                return;
            }
            scope.insert(name, sym);
        }
    }

    fn parse_translation_unit(&mut self) {
        while self.peek().kind != TokKind::Eof {
            if self.eat(&TokKind::Semi) {
                continue;
            }
            let start_pos = self.pos;
            self.parse_top_level_item();
            if self.pos == start_pos {
                // Recovery to avoid infinite loops on malformed input.
                let tok = self.bump();
                self.emit(
                    DiagnosticCode::SyntaxError,
                    tok.line,
                    tok.col,
                    format!("unexpected token {:?}", tok.kind),
                );
            }
        }

        if !self.has_main {
            self.emit(
                DiagnosticCode::MissingMainFunction,
                1,
                1,
                "shader is missing required 'void main()' entry point",
            );
        }
    }

    fn parse_top_level_item(&mut self) {
        let tok = self.peek().clone();
        if let TokKind::Ident(ref kw) = tok.kind {
            if kw == "precision" {
                self.parse_precision_stmt();
                return;
            }
            if kw == "struct" {
                self.parse_struct_decl();
                return;
            }
            if is_future_reserved_keyword(kw) {
                self.bump();
                self.emit(
                    DiagnosticCode::ReservedKeyword,
                    tok.line,
                    tok.col,
                    format!("'{kw}' is a reserved keyword in GLSL ES 1.00"),
                );
                self.skip_to_semi_or_brace();
                return;
            }
        }

        // Optional `invariant`
        if matches!(&self.peek().kind, TokKind::Ident(s) if s == "invariant") {
            self.bump();
        }

        // Optional storage qualifier.
        let mut storage = StorageQualifier::None;
        let storage_tok = self.peek().clone();
        if let TokKind::Ident(ref s) = storage_tok.kind {
            match s.as_str() {
                "const" => {
                    storage = StorageQualifier::Const;
                    self.bump();
                }
                "attribute" => {
                    storage = StorageQualifier::Attribute;
                    self.bump();
                }
                "uniform" => {
                    storage = StorageQualifier::Uniform;
                    self.bump();
                }
                "varying" => {
                    storage = StorageQualifier::Varying;
                    self.bump();
                }
                _ => {}
            }
        }

        // Optional explicit precision qualifier.
        let explicit_prec = self.try_parse_precision();

        // Type specifier.
        let type_tok = self.peek().clone();
        let Some(base_ty) = self.try_parse_type() else {
            self.bump();
            self.emit(
                DiagnosticCode::SyntaxError,
                type_tok.line,
                type_tok.col,
                format!("expected type specifier, found {:?}", type_tok.kind),
            );
            self.skip_to_semi_or_brace();
            return;
        };

        // Name.
        let name_tok = self.bump();
        let name = match name_tok.kind {
            TokKind::Ident(s) => s,
            _ => {
                self.emit(
                    DiagnosticCode::SyntaxError,
                    name_tok.line,
                    name_tok.col,
                    "expected identifier after type specifier",
                );
                self.skip_to_semi_or_brace();
                return;
            }
        };

        // Function prototype or definition if followed by `(`.
        if self.peek().kind == TokKind::LParen {
            if storage != StorageQualifier::None {
                self.emit(
                    DiagnosticCode::SyntaxError,
                    storage_tok.line,
                    storage_tok.col,
                    "storage qualifier is not allowed on a function declaration",
                );
            }
            self.parse_function(base_ty, explicit_prec, name, name_tok.line, name_tok.col);
            return;
        }

        // Global variable declaration (may have comma-separated declarators).
        self.finish_global_var_decl(
            storage,
            explicit_prec,
            base_ty,
            name,
            name_tok.line,
            name_tok.col,
        );
    }

    fn parse_precision_stmt(&mut self) {
        let ptok = self.bump(); // `precision`
        let Some(prec) = self.try_parse_precision() else {
            self.emit(
                DiagnosticCode::SyntaxError,
                ptok.line,
                ptok.col,
                "expected 'lowp', 'mediump', or 'highp' after 'precision'",
            );
            self.skip_to_semi_or_brace();
            return;
        };
        let ttok = self.bump();
        match &ttok.kind {
            TokKind::Ident(s) if s == "float" => {
                self.default_float_precision = Some(prec);
            }
            TokKind::Ident(s) if s == "int" => {
                self.default_int_precision = Some(prec);
            }
            TokKind::Ident(s) if s == "sampler2D" || s == "samplerCube" => {}
            _ => {
                self.emit(
                    DiagnosticCode::InvalidPrecisionTarget,
                    ttok.line,
                    ttok.col,
                    "precision statement only applies to 'float', 'int', 'sampler2D', or 'samplerCube'",
                );
            }
        }
        let _ = self.eat(&TokKind::Semi);
    }

    fn parse_struct_decl(&mut self) {
        let _kw = self.bump(); // `struct`
        let name_tok = self.bump();
        let struct_name = match name_tok.kind {
            TokKind::Ident(s) => s,
            _ => {
                self.emit(
                    DiagnosticCode::SyntaxError,
                    name_tok.line,
                    name_tok.col,
                    "expected struct name",
                );
                self.skip_to_semi_or_brace();
                return;
            }
        };
        if is_reserved_keyword(&struct_name) {
            self.emit(
                DiagnosticCode::ReservedKeyword,
                name_tok.line,
                name_tok.col,
                format!("struct name '{struct_name}' is a reserved keyword"),
            );
        }
        if !self.eat(&TokKind::LBrace) {
            self.emit(
                DiagnosticCode::SyntaxError,
                self.peek().line,
                self.peek().col,
                "expected '{' in struct definition",
            );
            return;
        }
        let mut fields = HashMap::new();
        while self.peek().kind != TokKind::RBrace && self.peek().kind != TokKind::Eof {
            let prec = self.try_parse_precision();
            let ftok = self.peek().clone();
            if let Some(fty) = self.try_parse_type() {
                self.check_precision_requirement(&fty, prec, ftok.line, ftok.col);
                if let TokKind::Ident(fname) = self.bump().kind {
                    let full_ty = self.maybe_parse_array_suffix(fty);
                    fields.insert(fname, full_ty);
                }
            } else {
                self.bump();
            }
            let _ = self.eat(&TokKind::Semi);
        }
        let _ = self.eat(&TokKind::RBrace);
        self.structs.insert(struct_name.clone(), fields);

        // Optional trailing variable declaration `struct Foo { ... } myFoo;`.
        if let TokKind::Ident(var_name) = self.peek().kind.clone() {
            let vtok = self.bump();
            let full_ty = self.maybe_parse_array_suffix(ValType::Struct(struct_name));
            self.declare_var(
                var_name,
                VarSymbol {
                    ty: full_ty,
                    writable: true,
                    qualifier: StorageQualifier::None,
                },
                vtok.line,
                vtok.col,
            );
        }
        let _ = self.eat(&TokKind::Semi);
    }

    fn finish_global_var_decl(
        &mut self,
        storage: StorageQualifier,
        explicit_prec: Option<PrecisionQualifier>,
        base_ty: ValType,
        first_name: String,
        first_line: usize,
        first_col: usize,
    ) {
        let mut current = Some((first_name, first_line, first_col));
        while let Some((name, line, col)) = current.take() {
            let full_ty = self.maybe_parse_array_suffix(base_ty.clone());
            let effective_prec = self.resolve_precision(&full_ty, explicit_prec);

            // Check precision requirement (especially fragment shader float).
            self.check_precision_requirement(&full_ty, explicit_prec, line, col);

            // Stage & storage qualifier legality checks.
            match storage {
                StorageQualifier::Attribute => {
                    if self.stage == ShaderStage::Fragment {
                        self.emit(
                            DiagnosticCode::AttributeInFragmentShader,
                            line,
                            col,
                            format!("'attribute {name}' is forbidden in a fragment shader"),
                        );
                    }
                    if !full_ty.can_be_attribute() {
                        self.emit(
                            DiagnosticCode::AttributeInvalidType,
                            line,
                            col,
                            format!(
                                "attribute '{name}' has invalid type '{}' (must be float, vec2..4, or mat2..4)",
                                full_ty.display_name()
                            ),
                        );
                    }
                    self.attributes.push(ValidatedVar {
                        name: name.clone(),
                        qualifier: storage,
                        ty: full_ty.clone(),
                        precision: effective_prec,
                        line,
                    });
                }
                StorageQualifier::Varying => {
                    if !full_ty.can_be_varying() {
                        self.emit(
                            DiagnosticCode::VaryingInvalidType,
                            line,
                            col,
                            format!(
                                "varying '{name}' has invalid type '{}' (must be float/vec/mat or array thereof)",
                                full_ty.display_name()
                            ),
                        );
                    }
                    self.varyings.push(ValidatedVar {
                        name: name.clone(),
                        qualifier: storage,
                        ty: full_ty.clone(),
                        precision: effective_prec,
                        line,
                    });
                }
                StorageQualifier::Uniform => {
                    self.uniforms.push(ValidatedVar {
                        name: name.clone(),
                        qualifier: storage,
                        ty: full_ty.clone(),
                        precision: effective_prec,
                        line,
                    });
                }
                StorageQualifier::Const | StorageQualifier::None => {}
            }

            // Optional initializer.
            if self.eat(&TokKind::Eq) {
                match storage {
                    StorageQualifier::Attribute => {
                        self.emit(
                            DiagnosticCode::AttributeInitializerForbidden,
                            line,
                            col,
                            format!("attribute '{name}' cannot have an initializer"),
                        );
                    }
                    StorageQualifier::Varying => {
                        self.emit(
                            DiagnosticCode::VaryingInitializerForbidden,
                            line,
                            col,
                            format!("varying '{name}' cannot have an initializer"),
                        );
                    }
                    StorageQualifier::Uniform => {
                        self.emit(
                            DiagnosticCode::UniformInitializerForbidden,
                            line,
                            col,
                            format!("uniform '{name}' cannot have an initializer"),
                        );
                    }
                    _ => {}
                }
                let rhs = self.parse_assignment_expr();
                if let Some(rhs_ty) = rhs.ty
                    && rhs_ty != full_ty
                {
                    self.emit(
                        DiagnosticCode::TypeMismatch,
                        line,
                        col,
                        format!(
                            "cannot initialize '{}' with value of type '{}'",
                            full_ty.display_name(),
                            rhs_ty.display_name()
                        ),
                    );
                }
            }

            let writable = match storage {
                StorageQualifier::None => true,
                StorageQualifier::Varying => self.stage == ShaderStage::Vertex,
                StorageQualifier::Attribute
                | StorageQualifier::Uniform
                | StorageQualifier::Const => false,
            };

            self.declare_var(
                name,
                VarSymbol {
                    ty: full_ty,
                    writable,
                    qualifier: storage,
                },
                line,
                col,
            );

            if self.eat(&TokKind::Comma) {
                let ntok = self.bump();
                if let TokKind::Ident(next_name) = ntok.kind {
                    current = Some((next_name, ntok.line, ntok.col));
                }
            }
        }
        let _ = self.eat(&TokKind::Semi);
    }

    fn parse_function(
        &mut self,
        ret_ty: ValType,
        ret_prec: Option<PrecisionQualifier>,
        name: String,
        line: usize,
        col: usize,
    ) {
        if is_future_reserved_keyword(&name) {
            self.emit(
                DiagnosticCode::ReservedKeyword,
                line,
                col,
                format!("function name '{name}' is a reserved keyword"),
            );
        } else if has_reserved_identifier_prefix(&name) {
            self.emit(
                DiagnosticCode::ReservedIdentifierPrefix,
                line,
                col,
                format!("function name '{name}' uses reserved prefix 'gl_' or '__'"),
            );
        }
        if ret_ty != ValType::Void {
            self.check_precision_requirement(&ret_ty, ret_prec, line, col);
        }

        let _ = self.eat(&TokKind::LParen);
        let mut params: Vec<(Option<String>, ValType, bool)> = Vec::new();
        while self.peek().kind != TokKind::RParen && self.peek().kind != TokKind::Eof {
            let mut is_const = false;
            let mut is_out = false;
            loop {
                match &self.peek().kind {
                    TokKind::Ident(s) if s == "const" => {
                        is_const = true;
                        self.bump();
                    }
                    TokKind::Ident(s) if s == "in" => {
                        self.bump();
                    }
                    TokKind::Ident(s) if s == "out" || s == "inout" => {
                        is_out = true;
                        self.bump();
                    }
                    _ => break,
                }
            }
            let p_prec = self.try_parse_precision();
            let p_tok = self.peek().clone();
            let Some(pty) = self.try_parse_type() else {
                self.bump();
                break;
            };
            if pty == ValType::Void {
                if self.peek().kind == TokKind::RParen {
                    break;
                }
            } else {
                self.check_precision_requirement(&pty, p_prec, p_tok.line, p_tok.col);
            }
            let pname = if let TokKind::Ident(s) = self.peek().kind.clone() {
                self.bump();
                Some(s)
            } else {
                None
            };
            let full_pty = self.maybe_parse_array_suffix(pty);
            params.push((pname, full_pty, !is_const || is_out));
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        let _ = self.eat(&TokKind::RParen);

        if name == "main" {
            self.has_main = true;
            if ret_ty != ValType::Void || !params.is_empty() {
                self.emit(
                    DiagnosticCode::InvalidMainSignature,
                    line,
                    col,
                    "entry point 'main' must have signature 'void main()'",
                );
            }
        }

        let sig = FuncSig {
            return_type: ret_ty.clone(),
            param_types: params.iter().map(|p| p.1.clone()).collect(),
        };
        self.functions.entry(name).or_default().push(sig);

        // Prototype only (`;`) vs full definition (`{ ... }`).
        if self.eat(&TokKind::Semi) {
            return;
        }

        self.scopes.push(HashMap::new());
        for (pname, pty, writable) in params {
            if let Some(pn) = pname {
                self.declare_var(
                    pn,
                    VarSymbol {
                        ty: pty,
                        writable,
                        qualifier: StorageQualifier::None,
                    },
                    line,
                    col,
                );
            }
        }
        let prev_ret = self.current_return_type.replace(ret_ty);
        self.parse_block();
        self.current_return_type = prev_ret;
        self.scopes.pop();
    }

    fn parse_block(&mut self) {
        if !self.eat(&TokKind::LBrace) {
            return;
        }
        self.scopes.push(HashMap::new());
        while self.peek().kind != TokKind::RBrace && self.peek().kind != TokKind::Eof {
            let start = self.pos;
            self.parse_stmt();
            if self.pos == start {
                self.bump();
            }
        }
        let _ = self.eat(&TokKind::RBrace);
        self.scopes.pop();
    }

    fn parse_stmt(&mut self) {
        if self.eat(&TokKind::Semi) {
            return;
        }
        if self.peek().kind == TokKind::LBrace {
            self.parse_block();
            return;
        }

        let tok = self.peek().clone();
        if let TokKind::Ident(ref kw) = tok.kind {
            match kw.as_str() {
                "if" => {
                    self.bump();
                    let _ = self.eat(&TokKind::LParen);
                    let cond = self.parse_expr();
                    if let Some(cty) = cond.ty
                        && cty != ValType::Bool
                    {
                        self.emit(
                            DiagnosticCode::InvalidConditionType,
                            tok.line,
                            tok.col,
                            format!("'if' condition must be 'bool', got '{}'", cty.display_name()),
                        );
                    }
                    let _ = self.eat(&TokKind::RParen);
                    self.parse_stmt();
                    if matches!(&self.peek().kind, TokKind::Ident(s) if s == "else") {
                        self.bump();
                        self.parse_stmt();
                    }
                    return;
                }
                "while" => {
                    self.bump();
                    let _ = self.eat(&TokKind::LParen);
                    let cond = self.parse_expr();
                    if let Some(cty) = cond.ty
                        && cty != ValType::Bool
                    {
                        self.emit(
                            DiagnosticCode::InvalidConditionType,
                            tok.line,
                            tok.col,
                            format!(
                                "'while' condition must be 'bool', got '{}'",
                                cty.display_name()
                            ),
                        );
                    }
                    let _ = self.eat(&TokKind::RParen);
                    self.parse_stmt();
                    return;
                }
                "do" => {
                    self.bump();
                    self.parse_stmt();
                    if matches!(&self.peek().kind, TokKind::Ident(s) if s == "while") {
                        self.bump();
                        let _ = self.eat(&TokKind::LParen);
                        let cond = self.parse_expr();
                        if let Some(cty) = cond.ty
                            && cty != ValType::Bool
                        {
                            self.emit(
                                DiagnosticCode::InvalidConditionType,
                                tok.line,
                                tok.col,
                                format!(
                                    "'do-while' condition must be 'bool', got '{}'",
                                    cty.display_name()
                                ),
                            );
                        }
                        let _ = self.eat(&TokKind::RParen);
                    }
                    let _ = self.eat(&TokKind::Semi);
                    return;
                }
                "for" => {
                    self.bump();
                    self.scopes.push(HashMap::new());
                    let _ = self.eat(&TokKind::LParen);
                    if !self.eat(&TokKind::Semi) {
                        if self.looks_like_local_decl() {
                            self.parse_local_var_decl();
                        } else {
                            let _ = self.parse_expr();
                            let _ = self.eat(&TokKind::Semi);
                        }
                    }
                    if !self.eat(&TokKind::Semi) {
                        let cond = self.parse_expr();
                        if let Some(cty) = cond.ty
                            && cty != ValType::Bool
                        {
                            self.emit(
                                DiagnosticCode::InvalidConditionType,
                                tok.line,
                                tok.col,
                                format!(
                                    "'for' condition must be 'bool', got '{}'",
                                    cty.display_name()
                                ),
                            );
                        }
                        let _ = self.eat(&TokKind::Semi);
                    }
                    if self.peek().kind != TokKind::RParen {
                        let _ = self.parse_expr();
                    }
                    let _ = self.eat(&TokKind::RParen);
                    self.parse_stmt();
                    self.scopes.pop();
                    return;
                }
                "return" => {
                    self.bump();
                    let expected = self.current_return_type.clone().unwrap_or(ValType::Void);
                    if self.eat(&TokKind::Semi) {
                        if expected != ValType::Void {
                            self.emit(
                                DiagnosticCode::InvalidReturnType,
                                tok.line,
                                tok.col,
                                format!("missing return value of type '{}'", expected.display_name()),
                            );
                        }
                    } else {
                        let expr = self.parse_expr();
                        let _ = self.eat(&TokKind::Semi);
                        if expected == ValType::Void {
                            self.emit(
                                DiagnosticCode::InvalidReturnType,
                                tok.line,
                                tok.col,
                                "void function cannot return a value",
                            );
                        } else if let Some(got) = expr.ty
                            && got != expected
                        {
                            self.emit(
                                DiagnosticCode::InvalidReturnType,
                                tok.line,
                                tok.col,
                                format!(
                                    "return type mismatch: expected '{}', got '{}'",
                                    expected.display_name(),
                                    got.display_name()
                                ),
                            );
                        }
                    }
                    return;
                }
                "break" | "continue" => {
                    self.bump();
                    let _ = self.eat(&TokKind::Semi);
                    return;
                }
                "discard" => {
                    self.bump();
                    if self.stage != ShaderStage::Fragment {
                        self.emit(
                            DiagnosticCode::BuiltInWrongStage,
                            tok.line,
                            tok.col,
                            "'discard' statement is only allowed in fragment shaders",
                        );
                    }
                    let _ = self.eat(&TokKind::Semi);
                    return;
                }
                "precision" => {
                    self.parse_precision_stmt();
                    return;
                }
                _ if is_future_reserved_keyword(kw) => {
                    self.bump();
                    self.emit(
                        DiagnosticCode::ReservedKeyword,
                        tok.line,
                        tok.col,
                        format!("'{kw}' is a reserved keyword in GLSL ES 1.00"),
                    );
                    self.skip_to_semi_or_brace();
                    return;
                }
                _ => {}
            }
        }

        if self.looks_like_local_decl() {
            self.parse_local_var_decl();
        } else {
            let _ = self.parse_expr();
            let _ = self.eat(&TokKind::Semi);
        }
    }

    fn looks_like_local_decl(&self) -> bool {
        let mut idx = 0usize;
        if matches!(&self.peek_at(idx).kind, TokKind::Ident(s) if s == "const") {
            idx += 1;
        }
        if matches!(
            &self.peek_at(idx).kind,
            TokKind::Ident(s) if PrecisionQualifier::parse(s).is_some()
        ) {
            idx += 1;
        }
        let is_ty = match &self.peek_at(idx).kind {
            TokKind::Ident(s) => ValType::parse_builtin(s).is_some() || self.structs.contains_key(s),
            _ => false,
        };
        if !is_ty {
            return false;
        }
        // Distinguish `vec3(1.0)` constructor expression from `vec3 v = ...` declaration.
        matches!(&self.peek_at(idx + 1).kind, TokKind::Ident(_))
    }

    fn parse_local_var_decl(&mut self) {
        let is_const = if matches!(&self.peek().kind, TokKind::Ident(s) if s == "const") {
            self.bump();
            true
        } else {
            false
        };
        let prec = self.try_parse_precision();
        let ttok = self.peek().clone();
        let Some(base_ty) = self.try_parse_type() else {
            self.skip_to_semi_or_brace();
            return;
        };
        self.check_precision_requirement(&base_ty, prec, ttok.line, ttok.col);

        loop {
            let ntok = self.bump();
            let name = match ntok.kind {
                TokKind::Ident(s) => s,
                _ => break,
            };
            let full_ty = self.maybe_parse_array_suffix(base_ty.clone());
            if self.eat(&TokKind::Eq) {
                let rhs = self.parse_assignment_expr();
                if let Some(rty) = rhs.ty
                    && rty != full_ty
                {
                    self.emit(
                        DiagnosticCode::TypeMismatch,
                        ntok.line,
                        ntok.col,
                        format!(
                            "cannot initialize '{}' variable '{name}' with '{}'",
                            full_ty.display_name(),
                            rty.display_name()
                        ),
                    );
                }
            }
            self.declare_var(
                name,
                VarSymbol {
                    ty: full_ty,
                    writable: !is_const,
                    qualifier: if is_const {
                        StorageQualifier::Const
                    } else {
                        StorageQualifier::None
                    },
                },
                ntok.line,
                ntok.col,
            );
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        let _ = self.eat(&TokKind::Semi);
    }

    // -----------------------------------------------------------------------
    // Expressions
    // -----------------------------------------------------------------------

    fn parse_expr(&mut self) -> ExprResult {
        let mut res = self.parse_assignment_expr();
        while self.eat(&TokKind::Comma) {
            res = self.parse_assignment_expr();
        }
        res
    }

    fn parse_assignment_expr(&mut self) -> ExprResult {
        let lhs = self.parse_ternary_expr();
        let op_tok = self.peek().clone();
        let is_assign = matches!(
            op_tok.kind,
            TokKind::Eq
                | TokKind::PlusEq
                | TokKind::MinusEq
                | TokKind::StarEq
                | TokKind::SlashEq
        );
        if !is_assign {
            return lhs;
        }
        self.bump();
        let rhs = self.parse_assignment_expr();

        if lhs.has_dup_swizzle {
            self.emit(
                DiagnosticCode::SwizzleDuplicateLValue,
                op_tok.line,
                op_tok.col,
                "cannot assign to a swizzle with duplicate components",
            );
        } else if !lhs.is_lvalue || !lhs.writable {
            self.emit(
                DiagnosticCode::ReadOnlyWrite,
                op_tok.line,
                op_tok.col,
                "cannot assign to a read-only or non-lvalue expression",
            );
        }

        if let Some(ref b) = lhs.builtin_write_target {
            match b.as_str() {
                "gl_Position" => self.writes_gl_position = true,
                "gl_FragColor" => self.writes_gl_frag_color = true,
                "gl_FragData" => self.writes_gl_frag_data = true,
                _ => {}
            }
        }

        if let (Some(lt), Some(rt)) = (&lhs.ty, &rhs.ty) {
            if op_tok.kind == TokKind::Eq {
                if lt != rt {
                    self.emit(
                        DiagnosticCode::TypeMismatch,
                        op_tok.line,
                        op_tok.col,
                        format!(
                            "cannot assign '{}' to '{}'",
                            rt.display_name(),
                            lt.display_name()
                        ),
                    );
                }
            } else {
                let bin_op = match op_tok.kind {
                    TokKind::PlusEq => TokKind::Plus,
                    TokKind::MinusEq => TokKind::Minus,
                    TokKind::StarEq => TokKind::Star,
                    _ => TokKind::Slash,
                };
                match check_arithmetic_op(&bin_op, lt, rt) {
                    Some(res_ty) if &res_ty == lt => {}
                    _ => {
                        self.emit(
                            DiagnosticCode::TypeMismatch,
                            op_tok.line,
                            op_tok.col,
                            format!(
                                "invalid compound assignment between '{}' and '{}'",
                                lt.display_name(),
                                rt.display_name()
                            ),
                        );
                    }
                }
            }
        }
        ExprResult::rvalue(lhs.ty)
    }

    fn parse_ternary_expr(&mut self) -> ExprResult {
        let cond = self.parse_logical_or();
        if !self.eat(&TokKind::Question) {
            return cond;
        }
        let qtok = self.peek().clone();
        if let Some(ref cty) = cond.ty
            && *cty != ValType::Bool
        {
            self.emit(
                DiagnosticCode::InvalidConditionType,
                qtok.line,
                qtok.col,
                format!(
                    "ternary condition must be 'bool', got '{}'",
                    cty.display_name()
                ),
            );
        }
        let then_e = self.parse_expr();
        let _ = self.eat(&TokKind::Colon);
        let else_e = self.parse_assignment_expr();
        if let (Some(tt), Some(et)) = (&then_e.ty, &else_e.ty)
            && tt != et
        {
            self.emit(
                DiagnosticCode::TypeMismatch,
                qtok.line,
                qtok.col,
                format!(
                    "ternary branch types must match: '{}' vs '{}'",
                    tt.display_name(),
                    et.display_name()
                ),
            );
        }
        ExprResult::rvalue(then_e.ty.or(else_e.ty))
    }

    fn parse_logical_or(&mut self) -> ExprResult {
        let mut lhs = self.parse_logical_xor();
        while self.peek().kind == TokKind::OrOr {
            let op = self.bump();
            let rhs = self.parse_logical_xor();
            lhs = self.check_logical_pair(lhs, rhs, op.line, op.col);
        }
        lhs
    }

    fn parse_logical_xor(&mut self) -> ExprResult {
        let mut lhs = self.parse_logical_and();
        while self.peek().kind == TokKind::CaretCaret {
            let op = self.bump();
            let rhs = self.parse_logical_and();
            lhs = self.check_logical_pair(lhs, rhs, op.line, op.col);
        }
        lhs
    }

    fn parse_logical_and(&mut self) -> ExprResult {
        let mut lhs = self.parse_equality();
        while self.peek().kind == TokKind::AndAnd {
            let op = self.bump();
            let rhs = self.parse_equality();
            lhs = self.check_logical_pair(lhs, rhs, op.line, op.col);
        }
        lhs
    }

    fn check_logical_pair(
        &mut self,
        lhs: ExprResult,
        rhs: ExprResult,
        line: usize,
        col: usize,
    ) -> ExprResult {
        if let (Some(lt), Some(rt)) = (&lhs.ty, &rhs.ty)
            && (*lt != ValType::Bool || *rt != ValType::Bool)
        {
            self.emit(
                DiagnosticCode::InvalidBinaryOp,
                line,
                col,
                format!(
                    "logical operator requires 'bool' operands, got '{}' and '{}'",
                    lt.display_name(),
                    rt.display_name()
                ),
            );
        }
        ExprResult::rvalue(Some(ValType::Bool))
    }

    fn parse_equality(&mut self) -> ExprResult {
        let mut lhs = self.parse_relational();
        while matches!(self.peek().kind, TokKind::EqEq | TokKind::BangEq) {
            let op = self.bump();
            let rhs = self.parse_relational();
            if let (Some(lt), Some(rt)) = (&lhs.ty, &rhs.ty)
                && (lt != rt || lt.is_sampler())
            {
                self.emit(
                    DiagnosticCode::InvalidBinaryOp,
                    op.line,
                    op.col,
                    format!(
                        "equality comparison requires identical non-sampler types, got '{}' and '{}'",
                        lt.display_name(),
                        rt.display_name()
                    ),
                );
            }
            lhs = ExprResult::rvalue(Some(ValType::Bool));
        }
        lhs
    }

    fn parse_relational(&mut self) -> ExprResult {
        let mut lhs = self.parse_additive();
        while matches!(
            self.peek().kind,
            TokKind::Lt | TokKind::LtEq | TokKind::Gt | TokKind::GtEq
        ) {
            let op = self.bump();
            let rhs = self.parse_additive();
            if let (Some(lt), Some(rt)) = (&lhs.ty, &rhs.ty)
                && (lt != rt || !lt.is_numeric_scalar())
            {
                self.emit(
                    DiagnosticCode::InvalidBinaryOp,
                    op.line,
                    op.col,
                    format!(
                        "relational operator requires matching float or int scalars, got '{}' and '{}'",
                        lt.display_name(),
                        rt.display_name()
                    ),
                );
            }
            lhs = ExprResult::rvalue(Some(ValType::Bool));
        }
        lhs
    }

    fn parse_additive(&mut self) -> ExprResult {
        let mut lhs = self.parse_multiplicative();
        while matches!(self.peek().kind, TokKind::Plus | TokKind::Minus) {
            let op = self.bump();
            let rhs = self.parse_multiplicative();
            let out = match (&lhs.ty, &rhs.ty) {
                (Some(lt), Some(rt)) => match check_arithmetic_op(&op.kind, lt, rt) {
                    Some(t) => Some(t),
                    None => {
                        self.emit(
                            DiagnosticCode::InvalidBinaryOp,
                            op.line,
                            op.col,
                            format!(
                                "incompatible operand types '{}' and '{}' for {:?}",
                                lt.display_name(),
                                rt.display_name(),
                                op.kind
                            ),
                        );
                        None
                    }
                },
                _ => None,
            };
            lhs = ExprResult::rvalue(out);
        }
        lhs
    }

    fn parse_multiplicative(&mut self) -> ExprResult {
        let mut lhs = self.parse_unary();
        while matches!(
            self.peek().kind,
            TokKind::Star | TokKind::Slash | TokKind::Percent
        ) {
            let op = self.bump();
            let rhs = self.parse_unary();
            if op.kind == TokKind::Percent {
                self.emit(
                    DiagnosticCode::InvalidBinaryOp,
                    op.line,
                    op.col,
                    "modulo operator '%' is reserved/unsupported in GLSL ES 1.00 (use mod())",
                );
                lhs = ExprResult::rvalue(None);
                continue;
            }
            let out = match (&lhs.ty, &rhs.ty) {
                (Some(lt), Some(rt)) => match check_arithmetic_op(&op.kind, lt, rt) {
                    Some(t) => Some(t),
                    None => {
                        self.emit(
                            DiagnosticCode::InvalidBinaryOp,
                            op.line,
                            op.col,
                            format!(
                                "incompatible operand types '{}' and '{}' for {:?}",
                                lt.display_name(),
                                rt.display_name(),
                                op.kind
                            ),
                        );
                        None
                    }
                },
                _ => None,
            };
            lhs = ExprResult::rvalue(out);
        }
        lhs
    }

    fn parse_unary(&mut self) -> ExprResult {
        let tok = self.peek().clone();
        match tok.kind {
            TokKind::Plus | TokKind::Minus => {
                self.bump();
                let inner = self.parse_unary();
                if let Some(ref ty) = inner.ty
                    && !ty.is_float_based()
                    && !ty.is_int_based()
                {
                    self.emit(
                        DiagnosticCode::InvalidUnaryOp,
                        tok.line,
                        tok.col,
                        format!("unary sign requires numeric type, got '{}'", ty.display_name()),
                    );
                }
                ExprResult::rvalue(inner.ty)
            }
            TokKind::Bang => {
                self.bump();
                let inner = self.parse_unary();
                if let Some(ref ty) = inner.ty
                    && *ty != ValType::Bool
                {
                    self.emit(
                        DiagnosticCode::InvalidUnaryOp,
                        tok.line,
                        tok.col,
                        format!("logical '!' requires 'bool', got '{}'", ty.display_name()),
                    );
                }
                ExprResult::rvalue(Some(ValType::Bool))
            }
            TokKind::PlusPlus | TokKind::MinusMinus => {
                self.bump();
                let inner = self.parse_unary();
                if !inner.is_lvalue || !inner.writable {
                    self.emit(
                        DiagnosticCode::ReadOnlyWrite,
                        tok.line,
                        tok.col,
                        "increment/decrement requires a writable lvalue",
                    );
                }
                ExprResult::rvalue(inner.ty)
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> ExprResult {
        let mut expr = self.parse_primary();
        loop {
            match self.peek().kind {
                TokKind::LBracket => {
                    let btok = self.bump();
                    let idx_e = self.parse_expr();
                    let _ = self.eat(&TokKind::RBracket);
                    if let Some(ref ity) = idx_e.ty
                        && *ity != ValType::Int
                    {
                        self.emit(
                            DiagnosticCode::InvalidArrayIndex,
                            btok.line,
                            btok.col,
                            format!(
                                "subscript index must be 'int', got '{}'",
                                ity.display_name()
                            ),
                        );
                    }
                    let elem_ty = match &expr.ty {
                        Some(ValType::Array(inner, _)) => Some((**inner).clone()),
                        Some(ValType::Mat2) => Some(ValType::Vec2),
                        Some(ValType::Mat3) => Some(ValType::Vec3),
                        Some(ValType::Mat4) => Some(ValType::Vec4),
                        Some(v) if v.is_vector() => v.scalar_type(),
                        Some(other) => {
                            self.emit(
                                DiagnosticCode::InvalidArrayIndex,
                                btok.line,
                                btok.col,
                                format!("cannot subscript type '{}'", other.display_name()),
                            );
                            None
                        }
                        None => None,
                    };
                    expr = ExprResult {
                        ty: elem_ty,
                        is_lvalue: expr.is_lvalue,
                        writable: expr.writable,
                        builtin_write_target: expr.builtin_write_target.clone(),
                        has_dup_swizzle: false,
                    };
                }
                TokKind::Dot => {
                    let dtok = self.bump();
                    let ftok = self.bump();
                    let field = match ftok.kind {
                        TokKind::Ident(s) => s,
                        _ => {
                            self.emit(
                                DiagnosticCode::SyntaxError,
                                dtok.line,
                                dtok.col,
                                "expected field or swizzle after '.'",
                            );
                            return ExprResult::rvalue(None);
                        }
                    };
                    match &expr.ty {
                        Some(ValType::Struct(sname)) => {
                            let fty = self
                                .structs
                                .get(sname)
                                .and_then(|fs| fs.get(&field))
                                .cloned();
                            if fty.is_none() {
                                self.emit(
                                    DiagnosticCode::InvalidFieldAccess,
                                    ftok.line,
                                    ftok.col,
                                    format!("struct '{sname}' has no field '{field}'"),
                                );
                            }
                            expr = ExprResult {
                                ty: fty,
                                is_lvalue: expr.is_lvalue,
                                writable: expr.writable,
                                builtin_write_target: None,
                                has_dup_swizzle: false,
                            };
                        }
                        Some(vty) => {
                            // First validate as rvalue (bounds, sets, length), then check lvalue dup.
                            match validate_swizzle(vty, &field, false) {
                                Ok(swiz_ty) => {
                                    let dup = validate_swizzle(vty, &field, true)
                                        == Err(DiagnosticCode::SwizzleDuplicateLValue);
                                    expr = ExprResult {
                                        ty: Some(swiz_ty),
                                        is_lvalue: expr.is_lvalue,
                                        writable: expr.writable,
                                        builtin_write_target: expr.builtin_write_target.clone(),
                                        has_dup_swizzle: dup,
                                    };
                                }
                                Err(code) => {
                                    self.emit(
                                        code,
                                        ftok.line,
                                        ftok.col,
                                        format!(
                                            "invalid swizzle '.{field}' on type '{}'",
                                            vty.display_name()
                                        ),
                                    );
                                    expr = ExprResult::rvalue(None);
                                }
                            }
                        }
                        None => {
                            expr = ExprResult::rvalue(None);
                        }
                    }
                }
                TokKind::PlusPlus | TokKind::MinusMinus => {
                    let op = self.bump();
                    if !expr.is_lvalue || !expr.writable {
                        self.emit(
                            DiagnosticCode::ReadOnlyWrite,
                            op.line,
                            op.col,
                            "postfix increment/decrement requires a writable lvalue",
                        );
                    }
                    expr = ExprResult::rvalue(expr.ty);
                }
                _ => break,
            }
        }
        expr
    }

    fn parse_primary(&mut self) -> ExprResult {
        let tok = self.peek().clone();
        match tok.kind {
            TokKind::FloatLit(_) => {
                self.bump();
                ExprResult::rvalue(Some(ValType::Float))
            }
            TokKind::IntLit(_) => {
                self.bump();
                ExprResult::rvalue(Some(ValType::Int))
            }
            TokKind::LParen => {
                self.bump();
                let inner = self.parse_expr();
                let _ = self.eat(&TokKind::RParen);
                inner
            }
            TokKind::Ident(ref s) if s == "true" || s == "false" => {
                self.bump();
                ExprResult::rvalue(Some(ValType::Bool))
            }
            TokKind::Ident(ref name) => {
                let name = name.clone();
                self.bump();
                // Function or constructor call?
                if self.peek().kind == TokKind::LParen {
                    return self.parse_call(&name, tok.line, tok.col);
                }
                if is_future_reserved_keyword(&name) {
                    self.emit(
                        DiagnosticCode::ReservedKeyword,
                        tok.line,
                        tok.col,
                        format!("'{name}' is a reserved keyword in GLSL ES 1.00"),
                    );
                    return ExprResult::rvalue(None);
                }
                // Check wrong-stage built-ins explicitly for clear diagnostics.
                if self.is_wrong_stage_builtin(&name) {
                    self.emit(
                        DiagnosticCode::BuiltInWrongStage,
                        tok.line,
                        tok.col,
                        format!(
                            "built-in '{name}' is not available in {:?} shader",
                            self.stage
                        ),
                    );
                    return ExprResult::rvalue(None);
                }
                if let Some(sym) = self.lookup_var(&name).cloned() {
                    let builtin_target = if matches!(
                        name.as_str(),
                        "gl_Position" | "gl_FragColor" | "gl_FragData"
                    ) {
                        Some(name)
                    } else {
                        None
                    };
                    ExprResult {
                        ty: Some(sym.ty),
                        is_lvalue: true,
                        writable: sym.writable,
                        builtin_write_target: builtin_target,
                        has_dup_swizzle: false,
                    }
                } else {
                    self.emit(
                        DiagnosticCode::UndeclaredIdentifier,
                        tok.line,
                        tok.col,
                        format!("undeclared identifier '{name}'"),
                    );
                    ExprResult::rvalue(None)
                }
            }
            _ => {
                self.bump();
                self.emit(
                    DiagnosticCode::SyntaxError,
                    tok.line,
                    tok.col,
                    format!("unexpected token {:?} in expression", tok.kind),
                );
                ExprResult::rvalue(None)
            }
        }
    }

    fn parse_call(&mut self, name: &str, line: usize, col: usize) -> ExprResult {
        let _ = self.eat(&TokKind::LParen);
        let mut arg_types: Vec<Option<ValType>> = Vec::new();
        while self.peek().kind != TokKind::RParen && self.peek().kind != TokKind::Eof {
            let arg = self.parse_assignment_expr();
            arg_types.push(arg.ty);
            if !self.eat(&TokKind::Comma) {
                break;
            }
        }
        let _ = self.eat(&TokKind::RParen);

        // 1. Type constructor (`vec3(...)`, `mat4(...)`, `float(...)`, `MyStruct(...)`).
        if let Some(ctor_ty) = ValType::parse_builtin(name) {
            if ctor_ty == ValType::Void || ctor_ty.is_sampler() {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!("cannot construct type '{name}'"),
                );
                return ExprResult::rvalue(None);
            }
            if arg_types.is_empty() {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!("constructor '{name}' requires at least one argument"),
                );
            } else if arg_types.iter().all(Option::is_some) {
                let concrete: Vec<ValType> = arg_types.iter().flatten().cloned().collect();
                if !validate_constructor_args(&ctor_ty, &concrete) {
                    self.emit(
                        DiagnosticCode::InvalidCallArgs,
                        line,
                        col,
                        format!(
                            "invalid arguments to constructor '{}' ({} args)",
                            ctor_ty.display_name(),
                            concrete.len()
                        ),
                    );
                }
            }
            return ExprResult::rvalue(Some(ctor_ty));
        }
        if let Some(fields) = self.structs.get(name) {
            if arg_types.len() != fields.len() {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!(
                        "struct constructor '{name}' expects {} arguments, got {}",
                        fields.len(),
                        arg_types.len()
                    ),
                );
            }
            return ExprResult::rvalue(Some(ValType::Struct(name.to_string())));
        }

        // 2. User-defined function.
        if let Some(sigs) = self.functions.get(name).cloned() {
            let concrete: Option<Vec<ValType>> = arg_types.iter().cloned().collect();
            if let Some(args) = concrete {
                if let Some(matched) = sigs.iter().find(|s| s.param_types == args) {
                    return ExprResult::rvalue(Some(matched.return_type.clone()));
                }
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!("no matching overload for function '{name}'"),
                );
                return ExprResult::rvalue(sigs.first().map(|s| s.return_type.clone()));
            }
            return ExprResult::rvalue(sigs.first().map(|s| s.return_type.clone()));
        }

        // 3. OES_standard_derivatives built-ins (`dFdx`, `dFdy`, `fwidth`).
        if matches!(name, "dFdx" | "dFdy" | "fwidth") {
            self.uses_derivatives = true;
            if self.stage != ShaderStage::Fragment {
                self.emit(
                    DiagnosticCode::BuiltInWrongStage,
                    line,
                    col,
                    format!("'{name}' is only available in fragment shaders"),
                );
                return ExprResult::rvalue(None);
            }
            if !self.derivatives_extension_enabled {
                self.emit(
                    DiagnosticCode::DerivativesExtensionRequired,
                    line,
                    col,
                    format!(
                        "'{name}' requires '#extension GL_OES_standard_derivatives : enable'"
                    ),
                );
            }
            if arg_types.len() != 1 {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!("'{name}' takes exactly 1 argument"),
                );
                return ExprResult::rvalue(None);
            }
            if let Some(Some(t)) = arg_types.first()
                && !matches!(t, ValType::Float | ValType::Vec2 | ValType::Vec3 | ValType::Vec4)
            {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!(
                        "'{name}' requires float/vec2/vec3/vec4 argument, got '{}'",
                        t.display_name()
                    ),
                );
            }
            return ExprResult::rvalue(arg_types.into_iter().next().flatten());
        }

        // 4. Standard GLSL ES 1.00 built-in functions.
        let concrete: Option<Vec<ValType>> = arg_types.iter().cloned().collect();
        match resolve_builtin_function(name, self.stage, concrete.as_deref()) {
            BuiltinCallResult::Ok(ret) => ExprResult::rvalue(Some(ret)),
            BuiltinCallResult::WrongStage => {
                self.emit(
                    DiagnosticCode::BuiltInWrongStage,
                    line,
                    col,
                    format!(
                        "built-in function '{name}' is not available in {:?} shader",
                        self.stage
                    ),
                );
                ExprResult::rvalue(None)
            }
            BuiltinCallResult::BadArgs => {
                self.emit(
                    DiagnosticCode::InvalidCallArgs,
                    line,
                    col,
                    format!("invalid argument types for built-in function '{name}'"),
                );
                ExprResult::rvalue(None)
            }
            BuiltinCallResult::Unknown => {
                self.emit(
                    DiagnosticCode::UnknownFunction,
                    line,
                    col,
                    format!("unknown function '{name}'"),
                );
                ExprResult::rvalue(None)
            }
        }
    }

    fn is_wrong_stage_builtin(&self, name: &str) -> bool {
        match self.stage {
            ShaderStage::Vertex => matches!(
                name,
                "gl_FragColor"
                    | "gl_FragData"
                    | "gl_FragCoord"
                    | "gl_FrontFacing"
                    | "gl_PointCoord"
            ),
            ShaderStage::Fragment => matches!(name, "gl_Position" | "gl_PointSize"),
        }
    }

    fn try_parse_precision(&mut self) -> Option<PrecisionQualifier> {
        if let TokKind::Ident(ref s) = self.peek().kind
            && let Some(p) = PrecisionQualifier::parse(s)
        {
            self.bump();
            return Some(p);
        }
        None
    }

    fn try_parse_type(&mut self) -> Option<ValType> {
        if let TokKind::Ident(ref s) = self.peek().kind {
            if let Some(ty) = ValType::parse_builtin(s) {
                self.bump();
                return Some(ty);
            }
            if self.structs.contains_key(s) {
                let sname = s.clone();
                self.bump();
                return Some(ValType::Struct(sname));
            }
        }
        None
    }

    fn maybe_parse_array_suffix(&mut self, base: ValType) -> ValType {
        if !self.eat(&TokKind::LBracket) {
            return base;
        }
        let len_tok = self.bump();
        let len = match len_tok.kind {
            TokKind::IntLit(n) if n > 0 => n as usize,
            _ => {
                self.emit(
                    DiagnosticCode::InvalidArraySize,
                    len_tok.line,
                    len_tok.col,
                    "array size must be a positive constant integer expression",
                );
                1
            }
        };
        let _ = self.eat(&TokKind::RBracket);
        ValType::Array(Box::new(base), len)
    }

    fn resolve_precision(
        &self,
        ty: &ValType,
        explicit: Option<PrecisionQualifier>,
    ) -> Option<PrecisionQualifier> {
        if explicit.is_some() {
            return explicit;
        }
        let inner = match ty {
            ValType::Array(t, _) => t.as_ref(),
            other => other,
        };
        if inner.requires_float_precision() {
            self.default_float_precision
        } else if inner.is_int_based() {
            self.default_int_precision
        } else {
            None
        }
    }

    fn check_precision_requirement(
        &mut self,
        ty: &ValType,
        explicit: Option<PrecisionQualifier>,
        line: usize,
        col: usize,
    ) {
        if self.stage == ShaderStage::Fragment
            && ty.requires_float_precision()
            && explicit.is_none()
            && self.default_float_precision.is_none()
        {
            self.emit(
                DiagnosticCode::MissingFragmentFloatPrecision,
                line,
                col,
                format!(
                    "no precision specified for '{}' in fragment shader (add 'precision mediump float;')",
                    ty.display_name()
                ),
            );
        }
    }

    fn skip_to_semi_or_brace(&mut self) {
        while !matches!(self.peek().kind, TokKind::Semi | TokKind::RBrace | TokKind::Eof) {
            self.bump();
        }
        let _ = self.eat(&TokKind::Semi);
    }
}

fn check_arithmetic_op(op: &TokKind, lhs: &ValType, rhs: &ValType) -> Option<ValType> {
    // Matrix multiplication rules (GLSL ES 1.00 §5.9).
    if *op == TokKind::Star {
        match (lhs, rhs) {
            (ValType::Mat2, ValType::Vec2) | (ValType::Vec2, ValType::Mat2) => {
                return Some(ValType::Vec2);
            }
            (ValType::Mat3, ValType::Vec3) | (ValType::Vec3, ValType::Mat3) => {
                return Some(ValType::Vec3);
            }
            (ValType::Mat4, ValType::Vec4) | (ValType::Vec4, ValType::Mat4) => {
                return Some(ValType::Vec4);
            }
            (ValType::Mat2, ValType::Mat2) => return Some(ValType::Mat2),
            (ValType::Mat3, ValType::Mat3) => return Some(ValType::Mat3),
            (ValType::Mat4, ValType::Mat4) => return Some(ValType::Mat4),
            _ => {}
        }
    }

    // Identical numeric types (scalar, vector, or component-wise matrix +, -, /).
    if lhs == rhs && (lhs.is_float_based() || lhs.is_int_based()) {
        return Some(lhs.clone());
    }

    // Scalar broadcast to vector or matrix of matching base scalar type (NO int<->float coercion).
    if lhs.is_float_based() && *rhs == ValType::Float {
        return Some(lhs.clone());
    }
    if *lhs == ValType::Float && rhs.is_float_based() {
        return Some(rhs.clone());
    }
    if lhs.is_int_based() && *rhs == ValType::Int {
        return Some(lhs.clone());
    }
    if *lhs == ValType::Int && rhs.is_int_based() {
        return Some(rhs.clone());
    }

    None
}

fn validate_constructor_args(target: &ValType, args: &[ValType]) -> bool {
    if args.iter().any(|a| a.is_sampler() || *a == ValType::Void || matches!(a, ValType::Struct(_) | ValType::Array(_, _))) {
        return false;
    }
    // Scalar constructor: 1 scalar or vector/matrix argument (extracts first component).
    if target.is_scalar() {
        return args.len() == 1 && args[0].component_count().is_some();
    }
    // Matrix from single scalar (diagonal) or single matrix (resize/copy).
    if target.is_matrix() && args.len() == 1 && (args[0].is_scalar() || args[0].is_matrix()) {
        return true;
    }
    // Vector from single scalar (splat).
    if target.is_vector() && args.len() == 1 && args[0].is_scalar() {
        return true;
    }
    let Some(needed) = target.component_count() else {
        return false;
    };
    let mut total = 0usize;
    for (i, a) in args.iter().enumerate() {
        let Some(c) = a.component_count() else {
            return false;
        };
        if i + 1 == args.len() && total >= needed {
            // Extra unused argument is illegal in GLSL ES 1.00 §5.4.2.
            return false;
        }
        total += c;
    }
    total >= needed
}

enum BuiltinCallResult {
    Ok(ValType),
    WrongStage,
    BadArgs,
    Unknown,
}

fn is_gen_float(t: &ValType) -> bool {
    matches!(t, ValType::Float | ValType::Vec2 | ValType::Vec3 | ValType::Vec4)
}

fn resolve_builtin_function(
    name: &str,
    stage: ShaderStage,
    args: Option<&[ValType]>,
) -> BuiltinCallResult {
    let Some(args) = args else {
        // Argument expression already errored; avoid cascading unknown-function noise if known.
        return if is_known_builtin_name(name) {
            BuiltinCallResult::Ok(ValType::Float)
        } else {
            BuiltinCallResult::Unknown
        };
    };

    match name {
        // 1-arg genType -> genType
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "exp" | "log"
        | "exp2" | "log2" | "sqrt" | "inversesqrt" | "abs" | "sign" | "floor" | "ceil"
        | "fract" | "normalize" => {
            if args.len() == 1 && is_gen_float(&args[0]) {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "atan" => {
            if (args.len() == 1 && is_gen_float(&args[0]))
                || (args.len() == 2 && is_gen_float(&args[0]) && args[0] == args[1])
            {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        // 2-arg genType -> genType (or genType, float)
        "pow" | "reflect" => {
            if args.len() == 2 && is_gen_float(&args[0]) && args[0] == args[1] {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "mod" | "min" | "max" | "step" => {
            if args.len() == 2
                && ((is_gen_float(&args[0]) && args[0] == args[1])
                    || (is_gen_float(&args[0]) && args[1] == ValType::Float)
                    || (name == "step" && args[0] == ValType::Float && is_gen_float(&args[1])))
            {
                let out = if name == "step" {
                    args[1].clone()
                } else {
                    args[0].clone()
                };
                BuiltinCallResult::Ok(out)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        // 3-arg genType
        "clamp" => {
            if args.len() == 3
                && is_gen_float(&args[0])
                && ((args[1] == args[0] && args[2] == args[0])
                    || (args[1] == ValType::Float && args[2] == ValType::Float))
            {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "mix" => {
            if args.len() == 3
                && is_gen_float(&args[0])
                && args[1] == args[0]
                && (args[2] == args[0] || args[2] == ValType::Float)
            {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "smoothstep" => {
            if args.len() == 3
                && is_gen_float(&args[2])
                && ((args[0] == args[2] && args[1] == args[2])
                    || (args[0] == ValType::Float && args[1] == ValType::Float))
            {
                BuiltinCallResult::Ok(args[2].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "refract" => {
            if args.len() == 3
                && is_gen_float(&args[0])
                && args[1] == args[0]
                && args[2] == ValType::Float
            {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "faceforward" => {
            if args.len() == 3
                && is_gen_float(&args[0])
                && args[1] == args[0]
                && args[2] == args[0]
            {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        // Geometric scalar-returning
        "length" => {
            if args.len() == 1 && is_gen_float(&args[0]) {
                BuiltinCallResult::Ok(ValType::Float)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "distance" | "dot" => {
            if args.len() == 2 && is_gen_float(&args[0]) && args[0] == args[1] {
                BuiltinCallResult::Ok(ValType::Float)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "cross" => {
            if args.len() == 2 && args[0] == ValType::Vec3 && args[1] == ValType::Vec3 {
                BuiltinCallResult::Ok(ValType::Vec3)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "matrixCompMult" => {
            if args.len() == 2 && args[0].is_matrix() && args[0] == args[1] {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        // Vector relational
        "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" => {
            if args.len() == 2
                && args[0] == args[1]
                && (args[0].is_vector() && (args[0].is_float_based() || args[0].is_int_based()))
            {
                let len = args[0].vector_len().unwrap_or(2);
                BuiltinCallResult::Ok(ValType::make_vector(&ValType::Bool, len).unwrap())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "equal" | "notEqual" => {
            if args.len() == 2 && args[0] == args[1] && args[0].is_vector() {
                let len = args[0].vector_len().unwrap_or(2);
                BuiltinCallResult::Ok(ValType::make_vector(&ValType::Bool, len).unwrap())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "any" | "all" => {
            if args.len() == 1 && args[0].is_vector() && args[0].is_bool_based() {
                BuiltinCallResult::Ok(ValType::Bool)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "not" => {
            if args.len() == 1 && args[0].is_vector() && args[0].is_bool_based() {
                BuiltinCallResult::Ok(args[0].clone())
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        // Texture lookup functions (GLSL ES 1.00 §8.7)
        "texture2D" => {
            let valid_arity = (args.len() == 2)
                || (args.len() == 3 && stage == ShaderStage::Fragment && args[2] == ValType::Float);
            if valid_arity && args[0] == ValType::Sampler2D && args[1] == ValType::Vec2 {
                BuiltinCallResult::Ok(ValType::Vec4)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "texture2DProj" => {
            let valid_arity = (args.len() == 2)
                || (args.len() == 3 && stage == ShaderStage::Fragment && args[2] == ValType::Float);
            if valid_arity
                && args[0] == ValType::Sampler2D
                && matches!(args[1], ValType::Vec3 | ValType::Vec4)
            {
                BuiltinCallResult::Ok(ValType::Vec4)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "textureCube" => {
            let valid_arity = (args.len() == 2)
                || (args.len() == 3 && stage == ShaderStage::Fragment && args[2] == ValType::Float);
            if valid_arity && args[0] == ValType::SamplerCube && args[1] == ValType::Vec3 {
                BuiltinCallResult::Ok(ValType::Vec4)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "texture2DLod" => {
            if stage != ShaderStage::Vertex {
                return BuiltinCallResult::WrongStage;
            }
            if args.len() == 3
                && args[0] == ValType::Sampler2D
                && args[1] == ValType::Vec2
                && args[2] == ValType::Float
            {
                BuiltinCallResult::Ok(ValType::Vec4)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        "textureCubeLod" => {
            if stage != ShaderStage::Vertex {
                return BuiltinCallResult::WrongStage;
            }
            if args.len() == 3
                && args[0] == ValType::SamplerCube
                && args[1] == ValType::Vec3
                && args[2] == ValType::Float
            {
                BuiltinCallResult::Ok(ValType::Vec4)
            } else {
                BuiltinCallResult::BadArgs
            }
        }
        _ => BuiltinCallResult::Unknown,
    }
}

fn is_known_builtin_name(name: &str) -> bool {
    matches!(
        name,
        "radians"
            | "degrees"
            | "sin"
            | "cos"
            | "tan"
            | "asin"
            | "acos"
            | "atan"
            | "pow"
            | "exp"
            | "log"
            | "exp2"
            | "log2"
            | "sqrt"
            | "inversesqrt"
            | "abs"
            | "sign"
            | "floor"
            | "ceil"
            | "fract"
            | "mod"
            | "min"
            | "max"
            | "clamp"
            | "mix"
            | "step"
            | "smoothstep"
            | "length"
            | "distance"
            | "dot"
            | "cross"
            | "normalize"
            | "faceforward"
            | "reflect"
            | "refract"
            | "matrixCompMult"
            | "lessThan"
            | "lessThanEqual"
            | "greaterThan"
            | "greaterThanEqual"
            | "equal"
            | "notEqual"
            | "any"
            | "all"
            | "not"
            | "texture2D"
            | "texture2DProj"
            | "textureCube"
            | "texture2DLod"
            | "textureCubeLod"
    )
}

/// Scans `#extension GL_OES_standard_derivatives : enable|require` directives before preprocessing.
fn detect_derivatives_extension(source: &str) -> bool {
    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix('#') {
            let dir = rest.trim();
            if let Some(ext) = dir.strip_prefix("extension") {
                let parts: Vec<&str> = ext.split(':').collect();
                if parts.len() == 2 {
                    let ext_name = parts[0].trim();
                    let behavior = parts[1].trim();
                    if (ext_name == "GL_OES_standard_derivatives" || ext_name == "all")
                        && matches!(behavior, "enable" | "require" | "warn")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Validates a single GLSL ES 1.00 shader source for the specified [`ShaderStage`].
pub fn validate_glsl_es(source: &str, stage: ShaderStage) -> ValidationReport {
    let derivatives_ext = detect_derivatives_extension(source);
    let preprocessed = match preprocess_glsl_es(source) {
        Ok(p) => p,
        Err(e) => {
            return ValidationReport {
                stage,
                diagnostics: vec![ValidationDiagnostic {
                    code: DiagnosticCode::PreprocessorError,
                    line: 1,
                    col: 1,
                    message: e,
                }],
                attributes: Vec::new(),
                uniforms: Vec::new(),
                varyings: Vec::new(),
                default_float_precision: None,
                default_int_precision: None,
                has_main: false,
                writes_gl_position: false,
                writes_gl_frag_color: false,
                writes_gl_frag_data: false,
                uses_derivatives: false,
                derivatives_extension_enabled: derivatives_ext,
            };
        }
    };

    let tokens = lex_glsl(&preprocessed);
    let mut validator = Validator::new(stage, tokens, derivatives_ext);
    validator.parse_translation_unit();

    ValidationReport {
        stage,
        diagnostics: validator.diagnostics,
        attributes: validator.attributes,
        uniforms: validator.uniforms,
        varyings: validator.varyings,
        default_float_precision: validator.default_float_precision,
        default_int_precision: validator.default_int_precision,
        has_main: validator.has_main,
        writes_gl_position: validator.writes_gl_position,
        writes_gl_frag_color: validator.writes_gl_frag_color,
        writes_gl_frag_data: validator.writes_gl_frag_data,
        uses_derivatives: validator.uses_derivatives,
        derivatives_extension_enabled: validator.derivatives_extension_enabled,
    }
}

/// Validates a vertex + fragment shader pair and verifies all GLSL ES 1.00 / WebGL 1.0
/// cross-stage link rules (varying type/precision/array matching, shared uniform matching,
/// `gl_FragColor`/`gl_FragData` exclusivity, and resource limits).
pub fn validate_program_link(
    vertex_source: &str,
    fragment_source: &str,
    limits: GlslLimits,
) -> LinkValidationReport {
    let vertex = validate_glsl_es(vertex_source, ShaderStage::Vertex);
    let fragment = validate_glsl_es(fragment_source, ShaderStage::Fragment);
    let mut link_diagnostics = Vec::new();

    // 1. Fragment shader cannot write both gl_FragColor and gl_FragData (GLSL ES 1.00 §7.2).
    if fragment.writes_gl_frag_color && fragment.writes_gl_frag_data {
        link_diagnostics.push(ValidationDiagnostic {
            code: DiagnosticCode::LinkFragColorAndFragDataConflict,
            line: 1,
            col: 1,
            message: "fragment shader cannot statically write both gl_FragColor and gl_FragData"
                .into(),
        });
    }

    // 2. Varying matching: every varying declared in fragment shader must exist in vertex shader
    // with identical type (including array size) and matching precision.
    let vs_varyings: HashMap<&str, &ValidatedVar> = vertex
        .varyings
        .iter()
        .map(|v| (v.name.as_str(), v))
        .collect();

    for fv in &fragment.varyings {
        match vs_varyings.get(fv.name.as_str()) {
            None => {
                link_diagnostics.push(ValidationDiagnostic {
                    code: DiagnosticCode::LinkVaryingNotDeclaredInVertex,
                    line: fv.line,
                    col: 1,
                    message: format!(
                        "fragment varying '{}' is not declared in the vertex shader",
                        fv.name
                    ),
                });
            }
            Some(vv) => {
                if vv.ty != fv.ty {
                    link_diagnostics.push(ValidationDiagnostic {
                        code: DiagnosticCode::LinkVaryingTypeMismatch,
                        line: fv.line,
                        col: 1,
                        message: format!(
                            "varying '{}' type mismatch: vertex has '{}', fragment has '{}'",
                            fv.name,
                            vv.ty.display_name(),
                            fv.ty.display_name()
                        ),
                    });
                } else if vv.precision != fv.precision {
                    link_diagnostics.push(ValidationDiagnostic {
                        code: DiagnosticCode::LinkVaryingPrecisionMismatch,
                        line: fv.line,
                        col: 1,
                        message: format!(
                            "varying '{}' precision mismatch: vertex has {:?}, fragment has {:?}",
                            fv.name, vv.precision, fv.precision
                        ),
                    });
                }
            }
        }
    }

    // 3. Shared uniform matching across vertex and fragment shaders (GLSL ES 1.00 §4.3.4 / WebGL §6.26).
    let vs_uniforms: HashMap<&str, &ValidatedVar> = vertex
        .uniforms
        .iter()
        .map(|u| (u.name.as_str(), u))
        .collect();

    for fu in &fragment.uniforms {
        if let Some(vu) = vs_uniforms.get(fu.name.as_str()) {
            if vu.ty != fu.ty {
                link_diagnostics.push(ValidationDiagnostic {
                    code: DiagnosticCode::LinkUniformTypeMismatch,
                    line: fu.line,
                    col: 1,
                    message: format!(
                        "uniform '{}' type mismatch between stages: vertex '{}', fragment '{}'",
                        fu.name,
                        vu.ty.display_name(),
                        fu.ty.display_name()
                    ),
                });
            } else if vu.precision != fu.precision {
                link_diagnostics.push(ValidationDiagnostic {
                    code: DiagnosticCode::LinkUniformPrecisionMismatch,
                    line: fu.line,
                    col: 1,
                    message: format!(
                        "uniform '{}' precision mismatch between stages: vertex {:?}, fragment {:?}",
                        fu.name, vu.precision, fu.precision
                    ),
                });
            }
        }
    }

    // 4. Resource limit checks.
    let attr_slots: usize = vertex.attributes.iter().map(|a| a.ty.vec4_slots()).sum();
    if attr_slots > limits.max_vertex_attribs {
        link_diagnostics.push(ValidationDiagnostic {
            code: DiagnosticCode::LinkResourceLimitExceeded,
            line: 1,
            col: 1,
            message: format!(
                "vertex attributes consume {attr_slots} slots, exceeding MAX_VERTEX_ATTRIBS ({})",
                limits.max_vertex_attribs
            ),
        });
    }

    let mut counted_varyings = HashSet::new();
    let mut varying_slots = 0usize;
    for v in vertex.varyings.iter().chain(fragment.varyings.iter()) {
        if counted_varyings.insert(v.name.as_str()) {
            varying_slots += v.ty.vec4_slots();
        }
    }
    if varying_slots > limits.max_varying_vectors {
        link_diagnostics.push(ValidationDiagnostic {
            code: DiagnosticCode::LinkResourceLimitExceeded,
            line: 1,
            col: 1,
            message: format!(
                "varyings consume {varying_slots} vectors, exceeding MAX_VARYING_VECTORS ({})",
                limits.max_varying_vectors
            ),
        });
    }

    let vs_uni_slots: usize = vertex
        .uniforms
        .iter()
        .filter(|u| !u.ty.is_sampler())
        .map(|u| u.ty.vec4_slots())
        .sum();
    if vs_uni_slots > limits.max_vertex_uniform_vectors {
        link_diagnostics.push(ValidationDiagnostic {
            code: DiagnosticCode::LinkResourceLimitExceeded,
            line: 1,
            col: 1,
            message: format!(
                "vertex uniforms consume {vs_uni_slots} vectors, exceeding limit ({})",
                limits.max_vertex_uniform_vectors
            ),
        });
    }

    let fs_uni_slots: usize = fragment
        .uniforms
        .iter()
        .filter(|u| !u.ty.is_sampler())
        .map(|u| u.ty.vec4_slots())
        .sum();
    if fs_uni_slots > limits.max_fragment_uniform_vectors {
        link_diagnostics.push(ValidationDiagnostic {
            code: DiagnosticCode::LinkResourceLimitExceeded,
            line: 1,
            col: 1,
            message: format!(
                "fragment uniforms consume {fs_uni_slots} vectors, exceeding limit ({})",
                limits.max_fragment_uniform_vectors
            ),
        });
    }

    LinkValidationReport {
        vertex,
        fragment,
        link_diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_shader_pair_links_cleanly() {
        let vs = r#"
            attribute vec3 aPos;
            uniform mat4 uMvp;
            varying mediump vec2 vUv;
            void main() {
                vUv = aPos.xy;
                gl_Position = uMvp * vec4(aPos, 1.0);
            }
        "#;
        let fs = r#"
            precision mediump float;
            varying vec2 vUv;
            uniform sampler2D uTex;
            void main() {
                gl_FragColor = texture2D(uTex, vUv);
            }
        "#;
        let report = validate_program_link(vs, fs, GlslLimits::default());
        assert!(report.is_ok(), "unexpected errors: {:?}", report.link_diagnostics);
    }

    #[test]
    fn swizzle_bounds_and_mixed_sets_rejected() {
        assert_eq!(
            validate_swizzle(&ValType::Vec2, "z", false),
            Err(DiagnosticCode::SwizzleOutOfBounds)
        );
        assert_eq!(
            validate_swizzle(&ValType::Vec4, "xg", false),
            Err(DiagnosticCode::SwizzleMixedSets)
        );
        assert_eq!(
            validate_swizzle(&ValType::Vec3, "xx", true),
            Err(DiagnosticCode::SwizzleDuplicateLValue)
        );
        assert_eq!(
            validate_swizzle(&ValType::Vec4, "bgr", false),
            Ok(ValType::Vec3)
        );
    }
}
