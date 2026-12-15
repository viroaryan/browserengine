//! Nirvana's own shader compiler.
//!
//! Compiles a subset of GLSL 4.50 (the part a 2D renderer needs) straight to a SPIR-V 1.0
//! module that any Vulkan 1.0 driver accepts. No glslang, no shaderc, no build-time tool:
//! the renderer compiles its shaders at start-up in microseconds.
//!
//! Supported: `float`/`int`/`uint`/`bool` scalars and 2–4 component vectors, `sampler2D`,
//! `in`/`out` with `layout(location)`, `flat`/`noperspective`, push-constant, uniform and
//! storage blocks (std140/std430 offsets computed here, runtime arrays in storage blocks),
//! `const` globals, user functions (defined before use), `if`/`else`, `for`, `while`,
//! `break`, `continue`, `return`, `discard`, swizzles (read and write), compound
//! assignment, `++`/`--`, the ternary operator, constructors and around 60 built-in
//! functions (GLSL.std.450 plus derivatives and texture sampling).
//!
//! Not supported: matrices, structs, local arrays, `out`/`inout` parameters, overloading.
//! `&&`, `||` and `?:` evaluate both sides, so operands must not have side effects.

mod ast;
mod codegen;
mod lexer;
mod parser;
mod spirv;
pub mod wgsl_compiler;

pub use wgsl_compiler::{
    AccessMode, AddressSpace, BinaryOp, BuiltinValue, CompiledWgsl, CompoundOp, ConstEvaluator,
    ConstValue, DiagnosticPhase, DiagnosticSeverity, EntryPointInfo, FloatSuffix, FunctionInfo,
    GlobalVarInfo, IntSuffix, InterpolationSampling, InterpolationType, MemberLayout, ShaderStage,
    Span, SpirvBinary, SpirvEntryPointInfo, SpirvValidator, SpirvVerificationReport, StructInfo,
    StructLayout, TexelFormat, TextureDim, TextureKind, UnaryOp, Uniformity, UniformityAnalyzer,
    ValidatedModule, WgslAttrKind, WgslAttribute, WgslCompileOptions, WgslDecl, WgslError,
    WgslExpr, WgslExprKind, WgslLexer, WgslModule, WgslParser, WgslSpirvEmitter, WgslStmt,
    WgslTemplateArg, WgslToken, WgslTokenKind, WgslType, WgslTypeExpr, WgslValidator,
    compile_wgsl_to_spirv, compile_wgsl_with_options, reflect_wgsl_module,
};

use std::fmt;

/// Which pipeline stage the source is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// A compile error with the 1-based source position it refers to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError {
    pub line: u32,
    pub col: u32,
    pub message: String,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for CompileError {}

/// Compiles GLSL source for `stage` into SPIR-V words.
pub fn compile(source: &str, stage: Stage) -> Result<Vec<u32>, CompileError> {
    let tokens = lexer::lex(source)?;
    let unit = parser::parse(&tokens)?;
    codegen::generate(&unit, stage)
}

/// SPIR-V words as little-endian bytes (the `.spv` file layout).
pub fn to_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}
