//! Type checking and SPIR-V generation from the syntax tree.
//!
//! Locals live in `Function` variables (load/store, no SSA construction); drivers promote
//! them to registers. Control flow is emitted as SPIR-V structured constructs.

use crate::ast::*;
use crate::spirv::{Module, emit, op, str_words};
use crate::{CompileError, Stage};
use std::collections::HashMap;
use std::fmt;

type R<T> = Result<T, CompileError>;

fn err<T>(pos: Pos, msg: impl Into<String>) -> R<T> {
    Err(CompileError { line: pos.line, col: pos.col, message: msg.into() })
}

mod sc {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const UNIFORM: u32 = 2;
    pub const OUTPUT: u32 = 3;
    pub const FUNCTION: u32 = 7;
    pub const PUSH_CONSTANT: u32 = 9;
}

mod deco {
    pub const BLOCK: u32 = 2;
    pub const BUFFER_BLOCK: u32 = 3;
    pub const BUILTIN: u32 = 11;
    pub const NO_PERSPECTIVE: u32 = 13;
    pub const FLAT: u32 = 14;
    pub const NON_WRITABLE: u32 = 24;
    pub const LOCATION: u32 = 30;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
}

/// GLSL.std.450 extended instruction numbers.
mod glsl {
    pub const ROUND: u32 = 1;
    pub const ROUND_EVEN: u32 = 2;
    pub const TRUNC: u32 = 3;
    pub const F_ABS: u32 = 4;
    pub const S_ABS: u32 = 5;
    pub const F_SIGN: u32 = 6;
    pub const S_SIGN: u32 = 7;
    pub const FLOOR: u32 = 8;
    pub const CEIL: u32 = 9;
    pub const FRACT: u32 = 10;
    pub const RADIANS: u32 = 11;
    pub const DEGREES: u32 = 12;
    pub const SIN: u32 = 13;
    pub const COS: u32 = 14;
    pub const TAN: u32 = 15;
    pub const ASIN: u32 = 16;
    pub const ACOS: u32 = 17;
    pub const ATAN: u32 = 18;
    pub const SINH: u32 = 19;
    pub const COSH: u32 = 20;
    pub const TANH: u32 = 21;
    pub const ATAN2: u32 = 25;
    pub const POW: u32 = 26;
    pub const EXP: u32 = 27;
    pub const LOG: u32 = 28;
    pub const EXP2: u32 = 29;
    pub const LOG2: u32 = 30;
    pub const SQRT: u32 = 31;
    pub const INVERSE_SQRT: u32 = 32;
    pub const F_MIN: u32 = 37;
    pub const U_MIN: u32 = 38;
    pub const S_MIN: u32 = 39;
    pub const F_MAX: u32 = 40;
    pub const U_MAX: u32 = 41;
    pub const S_MAX: u32 = 42;
    pub const F_CLAMP: u32 = 43;
    pub const U_CLAMP: u32 = 44;
    pub const S_CLAMP: u32 = 45;
    pub const F_MIX: u32 = 46;
    pub const STEP: u32 = 48;
    pub const SMOOTH_STEP: u32 = 49;
    pub const FMA: u32 = 50;
    pub const LENGTH: u32 = 66;
    pub const DISTANCE: u32 = 67;
    pub const CROSS: u32 = 68;
    pub const NORMALIZE: u32 = 69;
    pub const REFLECT: u32 = 71;
}

use Scalar::{Bool, Float, Int, UInt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    Void,
    Scalar(Scalar),
    Vector(Scalar, u32),
    Sampler2D,
    Array(Box<Ty>, Option<u32>),
}

impl Ty {
    fn of(t: TypeName) -> Ty {
        match t {
            TypeName::Void => Ty::Void,
            TypeName::Scalar(s) => Ty::Scalar(s),
            TypeName::Vector(s, n) => Ty::Vector(s, n),
            TypeName::Sampler2D => Ty::Sampler2D,
        }
    }
    fn make(s: Scalar, n: u32) -> Ty {
        if n == 1 { Ty::Scalar(s) } else { Ty::Vector(s, n) }
    }
    /// Component count of a scalar or vector, 0 otherwise.
    fn comps(&self) -> u32 {
        match self {
            Ty::Scalar(_) => 1,
            Ty::Vector(_, n) => *n,
            _ => 0,
        }
    }
    fn scalar(&self) -> Option<Scalar> {
        match self {
            Ty::Scalar(s) | Ty::Vector(s, _) => Some(*s),
            _ => None,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sname = |s: Scalar| match s {
            Bool => "bool",
            Int => "int",
            UInt => "uint",
            Float => "float",
        };
        match self {
            Ty::Void => write!(f, "void"),
            Ty::Scalar(s) => write!(f, "{}", sname(*s)),
            Ty::Vector(s, n) => {
                let p = match s {
                    Bool => "b",
                    Int => "i",
                    UInt => "u",
                    Float => "",
                };
                write!(f, "{p}vec{n}")
            }
            Ty::Sampler2D => write!(f, "sampler2D"),
            Ty::Array(e, Some(n)) => write!(f, "{e}[{n}]"),
            Ty::Array(e, None) => write!(f, "{e}[]"),
        }
    }
}

/// A compile-time known scalar value, kept so literals fold into constants.
#[derive(Clone, Copy, Debug)]
enum Lit {
    I(i64),
    F(f64),
    B(bool),
}

impl Lit {
    fn as_f64(self) -> f64 {
        match self {
            Lit::I(i) => i as f64,
            Lit::F(f) => f,
            Lit::B(b) => b as u8 as f64,
        }
    }
    fn as_i64(self) -> i64 {
        match self {
            Lit::I(i) => i,
            Lit::F(f) => f as i64,
            Lit::B(b) => b as i64,
        }
    }
    fn as_bool(self) -> bool {
        match self {
            Lit::I(i) => i != 0,
            Lit::F(f) => f != 0.0,
            Lit::B(b) => b,
        }
    }
}

/// An rvalue: a SPIR-V id with its type.
#[derive(Clone, Debug)]
struct V {
    id: u32,
    ty: Ty,
    lit: Option<Lit>,
}

#[derive(Clone)]
struct MemberInfo {
    name: String,
    ty: Ty,
    ty_id: u32,
}

struct BlockInfo {
    members: Vec<MemberInfo>,
    sc: u32,
    writable: bool,
}

#[derive(Clone)]
enum Sym {
    Var { ptr: u32, ty: Ty, ty_id: u32, sc: u32, writable: bool },
    Block { ptr: u32, block: usize },
    Member { ptr: u32, block: usize, index: u32 },
    Const(usize),
}

/// An lvalue.
#[derive(Clone)]
enum Place {
    Ptr { ptr: u32, ty: Ty, ty_id: u32, sc: u32, writable: bool },
    Swizzle { ptr: u32, vec_ty: Ty, comps: Vec<u32>, writable: bool },
    Block { block: usize, ptr: u32 },
}

struct FnSig {
    id: u32,
    ret: Ty,
    params: Vec<Ty>,
}

struct Gen<'a> {
    m: Module,
    stage: Stage,
    glsl: u32,
    globals: HashMap<String, Sym>,
    scopes: Vec<HashMap<String, Sym>>,
    consts: Vec<&'a ConstDecl>,
    const_busy: Vec<bool>,
    funcs: HashMap<String, FnSig>,
    builtins: HashMap<String, Sym>,
    interface: Vec<u32>,
    blocks: Vec<BlockInfo>,
    has_push_constant: bool,
    // Current function.
    vars: Vec<u32>,
    body: Vec<u32>,
    terminated: bool,
    loops: Vec<(u32, u32)>,
    ret_ty: Ty,
}

pub fn generate(unit: &Unit, stage: Stage) -> R<Vec<u32>> {
    let mut m = Module::new();
    m.capability(1); // Shader
    let glsl = m.id();
    let mut ops = vec![glsl];
    ops.extend(str_words("GLSL.std.450"));
    emit(&mut m.ext_imports, op::EXT_INST_IMPORT, &ops);
    let mut g = Gen {
        m,
        stage,
        glsl,
        globals: HashMap::new(),
        scopes: Vec::new(),
        consts: Vec::new(),
        const_busy: Vec::new(),
        funcs: HashMap::new(),
        builtins: HashMap::new(),
        interface: Vec::new(),
        blocks: Vec::new(),
        has_push_constant: false,
        vars: Vec::new(),
        body: Vec::new(),
        terminated: false,
        loops: Vec::new(),
        ret_ty: Ty::Void,
    };
    for item in &unit.items {
        match item {
            Item::Var(v) => g.global_var(v)?,
            Item::Block(b) => g.block(b)?,
            Item::Const(c) => {
                g.check_global_name(c.pos, &c.name)?;
                if matches!(c.ty, TypeName::Void | TypeName::Sampler2D) {
                    return err(c.pos, "constants must be scalars or vectors");
                }
                g.globals.insert(c.name.clone(), Sym::Const(g.consts.len()));
                g.consts.push(c);
                g.const_busy.push(false);
            }
            Item::Func(_) => {}
        }
    }
    let mut main = None;
    for item in &unit.items {
        if let Item::Func(f) = item {
            let id = g.function(f)?;
            if f.name == "main" {
                if f.ret != TypeName::Void || !f.params.is_empty() {
                    return err(f.pos, "main must be 'void main()'");
                }
                main = Some(id);
            }
        }
    }
    let Some(main) = main else {
        return err(Pos { line: 1, col: 1 }, "no 'void main()' function");
    };
    let model = match stage {
        Stage::Vertex => 0,
        Stage::Fragment => 4,
    };
    let mut ops = vec![model, main];
    ops.extend(str_words("main"));
    ops.extend(g.interface.iter().copied());
    emit(&mut g.m.entry_points, op::ENTRY_POINT, &ops);
    if stage == Stage::Fragment {
        emit(&mut g.m.execution_modes, op::EXECUTION_MODE, &[main, 7]); // OriginUpperLeft
    }
    Ok(g.m.finish())
}

fn round_up(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

/// (alignment, size) of a block member under std140 or std430 rules.
fn layout_of(ty: &Ty, std140: bool) -> (u32, u32) {
    match ty {
        Ty::Scalar(_) => (4, 4),
        Ty::Vector(_, 2) => (8, 8),
        Ty::Vector(_, 3) => (16, 12),
        Ty::Vector(_, _) => (16, 16),
        Ty::Array(elem, n) => {
            let (a, s) = layout_of(elem, std140);
            let a = if std140 { round_up(a, 16) } else { a };
            let stride = round_up(s, a);
            (a, stride * n.unwrap_or(0))
        }
        _ => (4, 0),
    }
}

fn swizzle_index(c: char) -> Option<u32> {
    Some(match c {
        'x' | 'r' | 's' => 0,
        'y' | 'g' | 't' => 1,
        'z' | 'b' | 'p' => 2,
        'w' | 'a' | 'q' => 3,
        _ => return None,
    })
}

fn swizzle(pos: Pos, name: &str, n: u32) -> R<Vec<u32>> {
    let sets = ["xyzw", "rgba", "stpq"];
    let set = sets.iter().find(|s| name.chars().all(|c| s.contains(c)));
    if set.is_none() || name.is_empty() || name.len() > 4 {
        return err(pos, format!("invalid swizzle '.{name}'"));
    }
    let idx: Vec<u32> = name.chars().filter_map(swizzle_index).collect();
    if idx.iter().any(|&i| i >= n) {
        return err(pos, format!("swizzle '.{name}' is out of range for a {n}-component value"));
    }
    Ok(idx)
}

impl<'a> Gen<'a> {
    // ---------------------------------------------------------------- types & constants

    fn ty_id(&mut self, ty: &Ty) -> u32 {
        match ty {
            Ty::Void => self.m.t_void(),
            Ty::Scalar(s) => self.scalar_id(*s),
            Ty::Vector(s, n) => {
                let c = self.scalar_id(*s);
                self.m.t_vector(c, *n)
            }
            Ty::Sampler2D => {
                let img = self.m.t_image_2d();
                self.m.t_sampled_image(img)
            }
            Ty::Array(..) => unreachable!("array types are created with their block's layout"),
        }
    }

    fn scalar_id(&mut self, s: Scalar) -> u32 {
        match s {
            Bool => self.m.t_bool(),
            Int => self.m.t_int(true),
            UInt => self.m.t_int(false),
            Float => self.m.t_float(),
        }
    }

    /// A scalar constant of kind `s` holding `lit`.
    fn lit_value(&mut self, s: Scalar, lit: Lit) -> V {
        let (id, lit) = match s {
            Float => {
                let f = lit.as_f64() as f32;
                let t = self.m.t_float();
                (self.m.c_scalar(t, f.to_bits()), Lit::F(f as f64))
            }
            Int => {
                let i = lit.as_i64() as i32;
                let t = self.m.t_int(true);
                (self.m.c_scalar(t, i as u32), Lit::I(i as i64))
            }
            UInt => {
                let u = lit.as_i64() as u32;
                let t = self.m.t_int(false);
                (self.m.c_scalar(t, u), Lit::I(u as i64))
            }
            Bool => {
                let b = lit.as_bool();
                (self.m.c_bool(b), Lit::B(b))
            }
        };
        V { id, ty: Ty::Scalar(s), lit: Some(lit) }
    }

    /// A constant scalar or splatted vector.
    fn splat_const(&mut self, s: Scalar, n: u32, lit: Lit) -> V {
        let v = self.lit_value(s, lit);
        self.broadcast(v, n)
    }

    // ---------------------------------------------------------------- emission helpers

    fn op_result(&mut self, opcode: u32, ty: Ty, operands: &[u32]) -> V {
        let tid = self.ty_id(&ty);
        let id = self.m.id();
        let mut ops = vec![tid, id];
        ops.extend_from_slice(operands);
        emit(&mut self.body, opcode, &ops);
        V { id, ty, lit: None }
    }

    fn ext(&mut self, inst: u32, ty: Ty, args: &[u32]) -> V {
        let mut ops = vec![self.glsl, inst];
        ops.extend_from_slice(args);
        self.op_result(op::EXT_INST, ty, &ops)
    }

    fn label(&mut self, id: u32) {
        emit(&mut self.body, op::LABEL, &[id]);
        self.terminated = false;
    }

    fn branch(&mut self, target: u32) {
        emit(&mut self.body, op::BRANCH, &[target]);
        self.terminated = true;
    }

    fn local_var(&mut self, ty: &Ty) -> (u32, u32) {
        let tid = self.ty_id(ty);
        let pt = self.m.t_pointer(sc::FUNCTION, tid);
        let id = self.m.id();
        emit(&mut self.vars, op::VARIABLE, &[pt, id, sc::FUNCTION]);
        (id, tid)
    }

    fn access(&mut self, base: u32, storage: u32, result_ty: u32, indices: &[u32]) -> u32 {
        let pt = self.m.t_pointer(storage, result_ty);
        let id = self.m.id();
        let mut ops = vec![pt, id, base];
        ops.extend_from_slice(indices);
        emit(&mut self.body, op::ACCESS_CHAIN, &ops);
        id
    }

    fn const_index(&mut self, i: u32) -> u32 {
        let t = self.m.t_int(true);
        self.m.c_scalar(t, i)
    }

    // ---------------------------------------------------------------- conversions

    fn broadcast(&mut self, v: V, n: u32) -> V {
        if n <= 1 || v.ty.comps() == n {
            return v;
        }
        let s = v.ty.scalar().expect("broadcast of a non-numeric value");
        let ty = Ty::Vector(s, n);
        let tid = self.ty_id(&ty);
        if v.lit.is_some() {
            let id = self.m.c_composite(tid, &vec![v.id; n as usize]);
            return V { id, ty, lit: None };
        }
        self.op_result(op::COMPOSITE_CONSTRUCT, ty, &vec![v.id; n as usize])
    }

    /// Any scalar-kind conversion (explicit, as in a constructor).
    fn convert(&mut self, v: V, to: Scalar) -> V {
        let from = v.ty.scalar().expect("conversion of a non-numeric value");
        if from == to {
            return v;
        }
        let n = v.ty.comps();
        if let (Some(l), 1) = (v.lit, n) {
            return self.lit_value(to, l);
        }
        let ty = Ty::make(to, n);
        match (from, to) {
            (Int, Float) => self.op_result(op::CONVERT_S_TO_F, ty, &[v.id]),
            (UInt, Float) => self.op_result(op::CONVERT_U_TO_F, ty, &[v.id]),
            (Float, Int) => self.op_result(op::CONVERT_F_TO_S, ty, &[v.id]),
            (Float, UInt) => self.op_result(op::CONVERT_F_TO_U, ty, &[v.id]),
            (Int, UInt) | (UInt, Int) => self.op_result(op::BITCAST, ty, &[v.id]),
            (Bool, _) => {
                let one = self.splat_const(to, n, Lit::I(1));
                let zero = self.splat_const(to, n, Lit::I(0));
                self.op_result(op::SELECT, ty, &[v.id, one.id, zero.id])
            }
            (_, Bool) => {
                let zero = self.splat_const(from, n, Lit::I(0));
                let o = if from == Float { op::F_UNORD_NOT_EQUAL } else { op::I_NOT_EQUAL };
                self.op_result(o, ty, &[v.id, zero.id])
            }
            _ => unreachable!(),
        }
    }

    /// Implicit conversion (assignment, arguments, returns): int→uint, int/uint→float.
    fn coerce(&mut self, pos: Pos, v: V, to: &Ty) -> R<V> {
        if &v.ty == to {
            return Ok(v);
        }
        if let (Some(f), Some(t)) = (v.ty.scalar(), to.scalar())
            && v.ty.comps() == to.comps() && matches!((f, t), (Int, UInt) | (Int, Float) | (UInt, Float)) {
                return Ok(self.convert(v, t));
            }
        err(pos, format!("cannot convert {} to {}", v.ty, to))
    }

    fn expect_bool(&mut self, pos: Pos, v: V) -> R<V> {
        if v.ty != Ty::Scalar(Bool) {
            return err(pos, format!("expected a bool condition, found {}", v.ty));
        }
        Ok(v)
    }

    /// Brings two operands to one scalar kind and component count.
    fn unify(&mut self, pos: Pos, a: V, b: V, allow_bool: bool) -> R<(V, V, Ty)> {
        let (Some(sa), Some(sb)) = (a.ty.scalar(), b.ty.scalar()) else {
            return err(pos, format!("invalid operands {} and {}", a.ty, b.ty));
        };
        let s = if sa == sb {
            sa
        } else {
            match (sa, sb) {
                (Float, Int | UInt) | (Int | UInt, Float) => Float,
                (Int, UInt) | (UInt, Int) => UInt,
                _ => return err(pos, format!("cannot combine {} and {}", a.ty, b.ty)),
            }
        };
        if s == Bool && !allow_bool {
            return err(pos, "arithmetic on bool values");
        }
        let (na, nb) = (a.ty.comps(), b.ty.comps());
        let n = if na == nb || nb == 1 {
            na
        } else if na == 1 {
            nb
        } else {
            return err(pos, format!("component count mismatch: {} and {}", a.ty, b.ty));
        };
        let a = self.convert(a, s);
        let b = self.convert(b, s);
        let a = self.broadcast(a, n);
        let b = self.broadcast(b, n);
        Ok((a, b, Ty::make(s, n)))
    }

    /// Unifies several builtin arguments to one type, splatting scalars when `splat`.
    fn unify_args(&mut self, pos: Pos, args: Vec<V>, force_float: bool, splat: bool) -> R<(Vec<V>, Ty)> {
        let mut kind = None;
        let mut n = 1;
        for a in &args {
            let Some(s) = a.ty.scalar() else { return err(pos, format!("invalid argument of type {}", a.ty)) };
            if s == Bool {
                return err(pos, "bool argument where a number is expected");
            }
            kind = Some(match (kind, s) {
                (None, s) => s,
                (Some(Float), _) | (_, Float) => Float,
                (Some(UInt), _) | (_, UInt) => UInt,
                _ => Int,
            });
            n = n.max(a.ty.comps());
        }
        let mut s = kind.unwrap_or(Float);
        if force_float {
            s = Float;
        }
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            let c = a.ty.comps();
            if c != n && !(splat && c == 1) {
                return err(pos, format!("argument {} does not match {}", a.ty, Ty::make(s, n)));
            }
            let a = self.convert(a, s);
            out.push(self.broadcast(a, n));
        }
        Ok((out, Ty::make(s, n)))
    }

    // ---------------------------------------------------------------- declarations

    fn check_global_name(&self, pos: Pos, name: &str) -> R<()> {
        if self.globals.contains_key(name) {
            return err(pos, format!("'{name}' is already declared"));
        }
        if name.starts_with("gl_") {
            return err(pos, "names starting with 'gl_' are reserved");
        }
        Ok(())
    }

    fn global_var(&mut self, v: &GlobalVar) -> R<()> {
        self.check_global_name(v.pos, &v.name)?;
        let ty = Ty::of(v.ty);
        let (storage, writable) = match v.storage {
            Storage::In => (sc::INPUT, false),
            Storage::Out => (sc::OUTPUT, true),
            Storage::Uniform => {
                if ty != Ty::Sampler2D {
                    return err(v.pos, "plain uniforms must be sampler2D; put other values in a uniform block");
                }
                (sc::UNIFORM_CONSTANT, false)
            }
            _ => return err(v.pos, "unsupported global storage"),
        };
        if ty == Ty::Void || (ty == Ty::Sampler2D && storage != sc::UNIFORM_CONSTANT) {
            return err(v.pos, format!("'{}' cannot have type {ty}", v.name));
        }
        let tid = self.ty_id(&ty);
        let pt = self.m.t_pointer(storage, tid);
        let id = self.m.id();
        emit(&mut self.m.globals, op::VARIABLE, &[pt, id, storage]);
        self.m.name(id, &v.name);
        if storage == sc::UNIFORM_CONSTANT {
            let Some(binding) = v.layout.binding else { return err(v.pos, "samplers need layout(binding = N)") };
            self.m.decorate(id, deco::DESCRIPTOR_SET, &[v.layout.set.unwrap_or(0)]);
            self.m.decorate(id, deco::BINDING, &[binding]);
        } else {
            if ty.scalar() == Some(Bool) {
                return err(v.pos, "shader inputs and outputs cannot be bool");
            }
            let Some(loc) = v.layout.location else { return err(v.pos, "inputs and outputs need layout(location = N)") };
            self.m.decorate(id, deco::LOCATION, &[loc]);
            let interpolated = (self.stage == Stage::Vertex && storage == sc::OUTPUT) || (self.stage == Stage::Fragment && storage == sc::INPUT);
            if interpolated {
                match v.interp {
                    Interp::Flat => self.m.decorate(id, deco::FLAT, &[]),
                    Interp::NoPerspective => self.m.decorate(id, deco::NO_PERSPECTIVE, &[]),
                    Interp::Smooth => {
                        if self.stage == Stage::Fragment && ty.scalar() != Some(Float) {
                            return err(v.pos, "integer fragment inputs must be 'flat'");
                        }
                    }
                }
            }
            self.interface.push(id);
        }
        self.globals.insert(v.name.clone(), Sym::Var { ptr: id, ty, ty_id: tid, sc: storage, writable });
        Ok(())
    }

    fn block(&mut self, b: &BlockDecl) -> R<()> {
        let (storage, std140, block_deco, writable) = if b.layout.push_constant {
            if b.storage != Storage::Uniform {
                return err(b.pos, "push constants must be a 'uniform' block");
            }
            if self.has_push_constant {
                return err(b.pos, "only one push-constant block is allowed");
            }
            self.has_push_constant = true;
            (sc::PUSH_CONSTANT, false, deco::BLOCK, false)
        } else if b.storage == Storage::Uniform {
            (sc::UNIFORM, !b.layout.std430, deco::BLOCK, false)
        } else {
            (sc::UNIFORM, b.layout.std140, deco::BUFFER_BLOCK, !b.readonly)
        };
        let mut members = Vec::new();
        let mut offsets = Vec::new();
        let mut cur = 0;
        for (i, mb) in b.members.iter().enumerate() {
            let base = Ty::of(mb.ty);
            if !matches!(base.scalar(), Some(Int | UInt | Float)) {
                return err(mb.pos, format!("block members must be numeric scalars or vectors, not {base}"));
            }
            let ty = match mb.array {
                None => base,
                Some(None) => {
                    if b.storage != Storage::Buffer || b.layout.push_constant || i + 1 != b.members.len() {
                        return err(mb.pos, "runtime-sized arrays must be the last member of a buffer block");
                    }
                    Ty::Array(Box::new(base), None)
                }
                Some(Some(0)) => return err(mb.pos, "array size must be positive"),
                Some(Some(n)) => Ty::Array(Box::new(base), Some(n)),
            };
            let (align, size) = layout_of(&ty, std140);
            let offset = round_up(cur, align);
            cur = offset + size;
            let ty_id = match &ty {
                Ty::Array(elem, n) => {
                    let eid = self.ty_id(elem);
                    let (ea, es) = layout_of(elem, std140);
                    let ea = if std140 { round_up(ea, 16) } else { ea };
                    let stride = round_up(es, ea);
                    match n {
                        Some(n) => self.m.t_array(eid, *n, stride),
                        None => self.m.t_runtime_array(eid, stride),
                    }
                }
                _ => self.ty_id(&ty),
            };
            if members.iter().any(|m: &MemberInfo| m.name == mb.name) {
                return err(mb.pos, format!("duplicate member '{}'", mb.name));
            }
            offsets.push(offset);
            members.push(MemberInfo { name: mb.name.clone(), ty, ty_id });
        }
        if members.is_empty() {
            return err(b.pos, "blocks need at least one member");
        }
        let ids: Vec<u32> = members.iter().map(|m| m.ty_id).collect();
        let st = self.m.t_struct(&ids);
        self.m.name(st, &b.name);
        self.m.decorate(st, block_deco, &[]);
        for (i, (mi, off)) in members.iter().zip(&offsets).enumerate() {
            self.m.member_name(st, i as u32, &mi.name);
            self.m.member_decorate(st, i as u32, deco::OFFSET, &[*off]);
            if b.storage == Storage::Buffer && !writable {
                self.m.member_decorate(st, i as u32, deco::NON_WRITABLE, &[]);
            }
        }
        let pt = self.m.t_pointer(storage, st);
        let var = self.m.id();
        emit(&mut self.m.globals, op::VARIABLE, &[pt, var, storage]);
        if storage != sc::PUSH_CONSTANT {
            let Some(binding) = b.layout.binding else { return err(b.pos, "uniform and buffer blocks need layout(binding = N)") };
            self.m.decorate(var, deco::DESCRIPTOR_SET, &[b.layout.set.unwrap_or(0)]);
            self.m.decorate(var, deco::BINDING, &[binding]);
        }
        let block = self.blocks.len();
        let names: Vec<String> = members.iter().map(|m| m.name.clone()).collect();
        self.blocks.push(BlockInfo { members, sc: storage, writable });
        match &b.instance {
            Some(inst) => {
                self.check_global_name(b.pos, inst)?;
                self.m.name(var, inst);
                self.globals.insert(inst.clone(), Sym::Block { ptr: var, block });
            }
            None => {
                for (i, n) in names.into_iter().enumerate() {
                    self.check_global_name(b.pos, &n)?;
                    self.globals.insert(n, Sym::Member { ptr: var, block, index: i as u32 });
                }
            }
        }
        Ok(())
    }

    fn builtin_var(&mut self, name: &str) -> Option<Sym> {
        if let Some(s) = self.builtins.get(name) {
            return Some(s.clone());
        }
        let (stage, storage, ty, builtin) = match name {
            "gl_Position" => (Stage::Vertex, sc::OUTPUT, Ty::Vector(Float, 4), 0),
            "gl_PointSize" => (Stage::Vertex, sc::OUTPUT, Ty::Scalar(Float), 1),
            "gl_VertexIndex" => (Stage::Vertex, sc::INPUT, Ty::Scalar(Int), 42),
            "gl_InstanceIndex" => (Stage::Vertex, sc::INPUT, Ty::Scalar(Int), 43),
            "gl_FragCoord" => (Stage::Fragment, sc::INPUT, Ty::Vector(Float, 4), 15),
            "gl_FrontFacing" => (Stage::Fragment, sc::INPUT, Ty::Scalar(Bool), 17),
            _ => return None,
        };
        if stage != self.stage {
            return None;
        }
        let tid = self.ty_id(&ty);
        let pt = self.m.t_pointer(storage, tid);
        let id = self.m.id();
        emit(&mut self.m.globals, op::VARIABLE, &[pt, id, storage]);
        self.m.name(id, name);
        self.m.decorate(id, deco::BUILTIN, &[builtin]);
        self.interface.push(id);
        let sym = Sym::Var { ptr: id, ty, ty_id: tid, sc: storage, writable: storage == sc::OUTPUT };
        self.builtins.insert(name.to_string(), sym.clone());
        Some(sym)
    }

    fn lookup(&mut self, pos: Pos, name: &str) -> R<Sym> {
        for s in self.scopes.iter().rev() {
            if let Some(sym) = s.get(name) {
                return Ok(sym.clone());
            }
        }
        if let Some(sym) = self.globals.get(name) {
            return Ok(sym.clone());
        }
        if let Some(sym) = self.builtin_var(name) {
            return Ok(sym);
        }
        err(pos, format!("'{name}' is not declared"))
    }

    // ---------------------------------------------------------------- functions

    fn function(&mut self, f: &FuncDef) -> R<u32> {
        if self.funcs.contains_key(&f.name) {
            return err(f.pos, format!("function '{}' is already defined (overloading is not supported)", f.name));
        }
        let ret = Ty::of(f.ret);
        if ret == Ty::Sampler2D {
            return err(f.pos, "functions cannot return sampler2D");
        }
        let mut params = Vec::new();
        for p in &f.params {
            let t = Ty::of(p.ty);
            if matches!(t, Ty::Void | Ty::Sampler2D) {
                return err(p.pos, format!("parameters cannot have type {t}"));
            }
            params.push(t);
        }
        let ret_id = self.ty_id(&ret);
        let param_ids: Vec<u32> = params.iter().map(|t| self.ty_id(t)).collect();
        let fn_ty = self.m.t_function(ret_id, &param_ids);
        let fid = self.m.id();
        self.m.name(fid, &f.name);
        let mut head = Vec::new();
        emit(&mut head, op::FUNCTION, &[ret_id, fid, 0, fn_ty]);
        self.vars.clear();
        self.body.clear();
        self.loops.clear();
        self.terminated = false;
        self.ret_ty = ret.clone();
        self.scopes = vec![HashMap::new()];
        for (p, (t, tid)) in f.params.iter().zip(params.iter().zip(&param_ids)) {
            let pid = self.m.id();
            emit(&mut head, op::FUNCTION_PARAMETER, &[*tid, pid]);
            let (ptr, _) = self.local_var(t);
            emit(&mut self.body, op::STORE, &[ptr, pid]);
            if self.scopes[0].contains_key(&p.name) {
                return err(p.pos, format!("duplicate parameter '{}'", p.name));
            }
            self.scopes[0].insert(p.name.clone(), Sym::Var { ptr, ty: t.clone(), ty_id: *tid, sc: sc::FUNCTION, writable: true });
        }
        let entry = self.m.id();
        for s in &f.body {
            self.stmt(s)?;
        }
        if !self.terminated {
            emit(&mut self.body, if ret == Ty::Void { op::RETURN } else { op::UNREACHABLE }, &[]);
        }
        let funcs = &mut self.m.functions;
        funcs.extend(head);
        emit(funcs, op::LABEL, &[entry]);
        funcs.append(&mut self.vars);
        funcs.append(&mut self.body);
        emit(funcs, op::FUNCTION_END, &[]);
        self.funcs.insert(f.name.clone(), FnSig { id: fid, ret, params });
        Ok(fid)
    }

    // ---------------------------------------------------------------- statements

    fn scoped(&mut self, s: &Stmt) -> R<()> {
        self.scopes.push(HashMap::new());
        let r = self.stmt(s);
        self.scopes.pop();
        r
    }

    fn stmt(&mut self, s: &Stmt) -> R<()> {
        if self.terminated {
            return Ok(()); // unreachable code after return/break/continue/discard
        }
        match s {
            Stmt::Empty => {}
            Stmt::Block(list) => {
                self.scopes.push(HashMap::new());
                for s in list {
                    if let Err(e) = self.stmt(s) {
                        self.scopes.pop();
                        return Err(e);
                    }
                }
                self.scopes.pop();
            }
            Stmt::Decl { pos, ty, is_const, vars } => {
                let t = Ty::of(*ty);
                if matches!(t, Ty::Void | Ty::Sampler2D) {
                    return err(*pos, format!("local variables cannot have type {t}"));
                }
                for (name, init) in vars {
                    if name.starts_with("gl_") {
                        return err(*pos, "names starting with 'gl_' are reserved");
                    }
                    let value = match init {
                        Some(e) => {
                            let v = self.expr(e)?;
                            Some(self.coerce(e.pos, v, &t)?)
                        }
                        None if *is_const => return err(*pos, format!("const '{name}' needs a value")),
                        None => None,
                    };
                    let (ptr, tid) = self.local_var(&t);
                    if let Some(v) = value {
                        emit(&mut self.body, op::STORE, &[ptr, v.id]);
                    }
                    let scope = self.scopes.last_mut().expect("scope");
                    if scope.contains_key(name) {
                        return err(*pos, format!("'{name}' is already declared in this scope"));
                    }
                    scope.insert(name.clone(), Sym::Var { ptr, ty: t.clone(), ty_id: tid, sc: sc::FUNCTION, writable: !is_const });
                }
            }
            Stmt::Expr(e) => {
                self.expr(e)?;
            }
            Stmt::If { cond, then, els } => {
                let c = self.expr(cond)?;
                let c = self.expect_bool(cond.pos, c)?;
                let then_l = self.m.id();
                let merge = self.m.id();
                let else_l = if els.is_some() { self.m.id() } else { merge };
                emit(&mut self.body, op::SELECTION_MERGE, &[merge, 0]);
                emit(&mut self.body, op::BRANCH_CONDITIONAL, &[c.id, then_l, else_l]);
                self.label(then_l);
                self.scoped(then)?;
                if !self.terminated {
                    self.branch(merge);
                }
                if let Some(e) = els {
                    self.label(else_l);
                    self.scoped(e)?;
                    if !self.terminated {
                        self.branch(merge);
                    }
                }
                self.label(merge);
            }
            Stmt::For { init, cond, step, body } => {
                self.scopes.push(HashMap::new());
                let r = (|| {
                    if let Some(i) = init {
                        self.stmt(i)?;
                    }
                    self.emit_loop(cond.as_ref(), step.as_ref(), body)
                })();
                self.scopes.pop();
                r?;
            }
            Stmt::While { cond, body } => self.emit_loop(Some(cond), None, body)?,
            Stmt::Return(pos, e) => {
                match (e, &self.ret_ty) {
                    (None, Ty::Void) => emit(&mut self.body, op::RETURN, &[]),
                    (Some(e), t) if *t != Ty::Void => {
                        let t = t.clone();
                        let v = self.expr(e)?;
                        let v = self.coerce(e.pos, v, &t)?;
                        emit(&mut self.body, op::RETURN_VALUE, &[v.id]);
                    }
                    (None, _) => return err(*pos, "missing return value"),
                    (Some(_), _) => return err(*pos, "void function cannot return a value"),
                }
                self.terminated = true;
            }
            Stmt::Break(pos) => {
                let Some(&(merge, _)) = self.loops.last() else { return err(*pos, "'break' outside a loop") };
                self.branch(merge);
            }
            Stmt::Continue(pos) => {
                let Some(&(_, cont)) = self.loops.last() else { return err(*pos, "'continue' outside a loop") };
                self.branch(cont);
            }
            Stmt::Discard(pos) => {
                if self.stage != Stage::Fragment {
                    return err(*pos, "'discard' is only allowed in fragment shaders");
                }
                emit(&mut self.body, op::KILL, &[]);
                self.terminated = true;
            }
        }
        Ok(())
    }

    fn emit_loop(&mut self, cond: Option<&Expr>, step: Option<&Expr>, body: &Stmt) -> R<()> {
        let header = self.m.id();
        let cond_l = self.m.id();
        let body_l = self.m.id();
        let cont = self.m.id();
        let merge = self.m.id();
        self.branch(header);
        self.label(header);
        emit(&mut self.body, op::LOOP_MERGE, &[merge, cont, 0]);
        self.branch(cond_l);
        self.label(cond_l);
        match cond {
            Some(c) => {
                let v = self.expr(c)?;
                let v = self.expect_bool(c.pos, v)?;
                emit(&mut self.body, op::BRANCH_CONDITIONAL, &[v.id, body_l, merge]);
                self.terminated = true;
            }
            None => self.branch(body_l),
        }
        self.label(body_l);
        self.loops.push((merge, cont));
        let r = self.scoped(body);
        self.loops.pop();
        r?;
        if !self.terminated {
            self.branch(cont);
        }
        self.label(cont);
        if let Some(s) = step {
            self.expr(s)?;
        }
        self.branch(header);
        self.label(merge);
        Ok(())
    }

    // ---------------------------------------------------------------- places

    fn try_place(&mut self, e: &Expr) -> R<Option<Place>> {
        match &e.kind {
            ExprKind::Ident(name) => Ok(match self.lookup(e.pos, name)? {
                Sym::Var { ptr, ty, ty_id, sc, writable } => Some(Place::Ptr { ptr, ty, ty_id, sc, writable }),
                Sym::Block { ptr, block } => Some(Place::Block { block, ptr }),
                Sym::Member { ptr, block, index } => Some(self.member_place(ptr, block, index)),
                Sym::Const(_) => None,
            }),
            ExprKind::Field(base, name) => {
                let Some(bp) = self.try_place(base)? else { return Ok(None) };
                match bp {
                    Place::Block { block, ptr } => {
                        let Some(index) = self.blocks[block].members.iter().position(|m| &m.name == name) else {
                            return err(e.pos, format!("block has no member '{name}'"));
                        };
                        Ok(Some(self.member_place(ptr, block, index as u32)))
                    }
                    Place::Ptr { ptr, ty, sc, writable, .. } if ty.comps() > 1 => {
                        let s = ty.scalar().expect("vector");
                        let comps = swizzle(e.pos, name, ty.comps())?;
                        if comps.len() == 1 {
                            let ety = Ty::Scalar(s);
                            let etid = self.ty_id(&ety);
                            let ci = self.const_index(comps[0]);
                            let p = self.access(ptr, sc, etid, &[ci]);
                            Ok(Some(Place::Ptr { ptr: p, ty: ety, ty_id: etid, sc, writable }))
                        } else {
                            Ok(Some(Place::Swizzle { ptr, vec_ty: ty, comps, writable }))
                        }
                    }
                    Place::Swizzle { ptr, vec_ty, comps, writable } => {
                        let inner = swizzle(e.pos, name, comps.len() as u32)?;
                        let comps: Vec<u32> = inner.iter().map(|&i| comps[i as usize]).collect();
                        if comps.len() == 1 {
                            // A single component of a swizzle: treat as a read-only value path.
                            return Ok(None);
                        }
                        Ok(Some(Place::Swizzle { ptr, vec_ty, comps, writable }))
                    }
                    Place::Ptr { ty, .. } => err(e.pos, format!("cannot select '.{name}' from {ty}")),
                }
            }
            ExprKind::Index(base, idx) => {
                let Some(bp) = self.try_place(base)? else { return Ok(None) };
                let Place::Ptr { ptr, ty, sc, writable, .. } = bp else {
                    return err(e.pos, "this value cannot be indexed");
                };
                let elem = match &ty {
                    Ty::Array(elem, _) => (**elem).clone(),
                    Ty::Vector(s, _) => Ty::Scalar(*s),
                    _ => return err(e.pos, format!("cannot index a value of type {ty}")),
                };
                let i = self.expr(idx)?;
                if !matches!(i.ty, Ty::Scalar(Int | UInt)) {
                    return err(idx.pos, "index must be an int or uint");
                }
                let etid = self.ty_id(&elem);
                let p = self.access(ptr, sc, etid, &[i.id]);
                Ok(Some(Place::Ptr { ptr: p, ty: elem, ty_id: etid, sc, writable }))
            }
            _ => Ok(None),
        }
    }

    fn member_place(&mut self, ptr: u32, block: usize, index: u32) -> Place {
        let mi = self.blocks[block].members[index as usize].clone();
        let (bsc, writable) = (self.blocks[block].sc, self.blocks[block].writable);
        let ci = self.const_index(index);
        let p = self.access(ptr, bsc, mi.ty_id, &[ci]);
        Place::Ptr { ptr: p, ty: mi.ty, ty_id: mi.ty_id, sc: bsc, writable }
    }

    fn load(&mut self, pos: Pos, p: Place) -> R<V> {
        match p {
            Place::Ptr { ptr, ty, ty_id, .. } => {
                if matches!(ty, Ty::Array(..)) {
                    return err(pos, "whole arrays cannot be used as values; index them");
                }
                let id = self.m.id();
                emit(&mut self.body, op::LOAD, &[ty_id, id, ptr]);
                Ok(V { id, ty, lit: None })
            }
            Place::Swizzle { ptr, vec_ty, comps, .. } => {
                let v = self.op_result(op::LOAD, vec_ty.clone(), &[ptr]);
                let ty = Ty::make(vec_ty.scalar().expect("vector"), comps.len() as u32);
                let mut ops = vec![v.id, v.id];
                ops.extend(&comps);
                Ok(self.op_result(op::VECTOR_SHUFFLE, ty, &ops))
            }
            Place::Block { .. } => err(pos, "a block cannot be used as a value; select a member"),
        }
    }

    fn store(&mut self, pos: Pos, p: Place, v: V) -> R<V> {
        match p {
            Place::Ptr { ptr, ty, writable, .. } => {
                if !writable {
                    return err(pos, "this value is read-only");
                }
                let v = self.coerce(pos, v, &ty)?;
                emit(&mut self.body, op::STORE, &[ptr, v.id]);
                Ok(v)
            }
            Place::Swizzle { ptr, vec_ty, comps, writable } => {
                if !writable {
                    return err(pos, "this value is read-only");
                }
                for (i, c) in comps.iter().enumerate() {
                    if comps[i + 1..].contains(c) {
                        return err(pos, "a swizzle with repeated components cannot be assigned");
                    }
                }
                let s = vec_ty.scalar().expect("vector");
                let v = self.coerce(pos, v, &Ty::make(s, comps.len() as u32))?;
                let old = self.op_result(op::LOAD, vec_ty.clone(), &[ptr]);
                let n = vec_ty.comps();
                let mut ops = vec![old.id, v.id];
                for i in 0..n {
                    ops.push(match comps.iter().position(|&c| c == i) {
                        Some(j) => n + j as u32,
                        None => i,
                    });
                }
                let merged = self.op_result(op::VECTOR_SHUFFLE, vec_ty, &ops);
                emit(&mut self.body, op::STORE, &[ptr, merged.id]);
                Ok(v)
            }
            Place::Block { .. } => err(pos, "a block cannot be assigned"),
        }
    }

    // ---------------------------------------------------------------- expressions

    fn expr(&mut self, e: &Expr) -> R<V> {
        let pos = e.pos;
        match &e.kind {
            ExprKind::Int(v) => {
                if *v > i32::MAX as u64 + 1 {
                    return err(pos, "integer literal does not fit in 32 bits (use a 'u' suffix)");
                }
                Ok(self.lit_value(Int, Lit::I(*v as i64)))
            }
            ExprKind::UInt(v) => {
                if *v > u32::MAX as u64 {
                    return err(pos, "unsigned literal does not fit in 32 bits");
                }
                Ok(self.lit_value(UInt, Lit::I(*v as i64)))
            }
            ExprKind::Float(f) => Ok(self.lit_value(Float, Lit::F(*f))),
            ExprKind::Bool(b) => Ok(self.lit_value(Bool, Lit::B(*b))),
            ExprKind::Ident(name) => {
                if let Sym::Const(idx) = self.lookup(pos, name)? {
                    let c: &'a ConstDecl = self.consts[idx];
                    if self.const_busy[idx] {
                        return err(pos, format!("constant '{name}' refers to itself"));
                    }
                    self.const_busy[idx] = true;
                    let v = self.expr(&c.value);
                    self.const_busy[idx] = false;
                    let v = v?;
                    return self.coerce(c.value.pos, v, &Ty::of(c.ty));
                }
                let p = self.try_place(e)?.expect("identifier place");
                self.load(pos, p)
            }
            ExprKind::Field(base, name) => {
                if let Some(p) = self.try_place(e)? {
                    return self.load(pos, p);
                }
                let v = self.expr(base)?;
                let n = v.ty.comps();
                let Some(s) = v.ty.scalar() else { return err(pos, format!("cannot select '.{name}' from {}", v.ty)) };
                let comps = swizzle(pos, name, n)?;
                if comps.len() == 1 {
                    if n == 1 {
                        return Ok(v);
                    }
                    return Ok(self.op_result(op::COMPOSITE_EXTRACT, Ty::Scalar(s), &[v.id, comps[0]]));
                }
                if n == 1 {
                    return Ok(self.broadcast(v, comps.len() as u32));
                }
                let mut ops = vec![v.id, v.id];
                ops.extend(&comps);
                Ok(self.op_result(op::VECTOR_SHUFFLE, Ty::make(s, comps.len() as u32), &ops))
            }
            ExprKind::Index(base, idx) => {
                if let Some(p) = self.try_place(e)? {
                    return self.load(pos, p);
                }
                let v = self.expr(base)?;
                let Ty::Vector(s, n) = v.ty else { return err(pos, format!("cannot index a value of type {}", v.ty)) };
                let i = self.expr(idx)?;
                if !matches!(i.ty, Ty::Scalar(Int | UInt)) {
                    return err(idx.pos, "index must be an int or uint");
                }
                if let Some(l) = i.lit {
                    let k = l.as_i64();
                    if k < 0 || k >= n as i64 {
                        return err(idx.pos, "index out of range");
                    }
                    return Ok(self.op_result(op::COMPOSITE_EXTRACT, Ty::Scalar(s), &[v.id, k as u32]));
                }
                Ok(self.op_result(op::VECTOR_EXTRACT_DYNAMIC, Ty::Scalar(s), &[v.id, i.id]))
            }
            ExprKind::Binary(o, a, b) => {
                let a = self.expr(a)?;
                let b = self.expr(b)?;
                self.binary(pos, *o, a, b)
            }
            ExprKind::Unary(o, a) => {
                let v = self.expr(a)?;
                self.unary(pos, *o, v)
            }
            ExprKind::Assign(o, lhs, rhs) => {
                let Some(place) = self.try_place(lhs)? else { return err(lhs.pos, "left side cannot be assigned") };
                let value = match o {
                    Some(o) => {
                        let cur = self.load(lhs.pos, place.clone())?;
                        let r = self.expr(rhs)?;
                        self.binary(pos, *o, cur, r)?
                    }
                    None => self.expr(rhs)?,
                };
                self.store(pos, place, value)
            }
            ExprKind::IncDec { pre, delta, target } => {
                let Some(place) = self.try_place(target)? else { return err(target.pos, "operand of ++/-- cannot be assigned") };
                let cur = self.load(target.pos, place.clone())?;
                let Some(s @ (Int | UInt | Float)) = cur.ty.scalar() else {
                    return err(pos, format!("++/-- needs a number, found {}", cur.ty));
                };
                let one = self.lit_value(s, Lit::I(1));
                let o = if *delta > 0 { BinOp::Add } else { BinOp::Sub };
                let new = self.binary(pos, o, cur.clone(), one)?;
                self.store(pos, place, new.clone())?;
                Ok(if *pre { new } else { cur })
            }
            ExprKind::Ternary(c, a, b) => {
                let cv = self.expr(c)?;
                let cv = self.expect_bool(c.pos, cv)?;
                let av = self.expr(a)?;
                let bv = self.expr(b)?;
                let (av, bv, ty) = self.unify(pos, av, bv, true)?;
                if let Some(l) = cv.lit {
                    return Ok(if l.as_bool() { av } else { bv });
                }
                let cv = self.broadcast(cv, ty.comps());
                Ok(self.op_result(op::SELECT, ty, &[cv.id, av.id, bv.id]))
            }
            ExprKind::Construct(t, args) => {
                let mut vs = Vec::with_capacity(args.len());
                for a in args {
                    vs.push(self.expr(a)?);
                }
                self.construct(pos, *t, vs)
            }
            ExprKind::Call(name, args) => {
                let mut vs = Vec::with_capacity(args.len());
                for a in args {
                    vs.push(self.expr(a)?);
                }
                if let Some(sig) = self.funcs.get(name) {
                    let (fid, ret, params) = (sig.id, sig.ret.clone(), sig.params.clone());
                    if params.len() != vs.len() {
                        return err(pos, format!("'{name}' takes {} arguments, {} given", params.len(), vs.len()));
                    }
                    let mut ids = vec![fid];
                    for ((v, t), a) in vs.into_iter().zip(&params).zip(args) {
                        ids.push(self.coerce(a.pos, v, t)?.id);
                    }
                    return Ok(self.op_result(op::FUNCTION_CALL, ret, &ids));
                }
                self.builtin(pos, name, vs)
            }
        }
    }

    fn unary(&mut self, pos: Pos, o: UnOp, v: V) -> R<V> {
        let s = v.ty.scalar();
        match (o, s) {
            (UnOp::Plus, Some(Int | UInt | Float)) => Ok(v),
            (UnOp::Neg, Some(Float)) => {
                if let Some(l) = v.lit {
                    return Ok(self.lit_value(Float, Lit::F(-l.as_f64())));
                }
                Ok(self.op_result(op::F_NEGATE, v.ty.clone(), &[v.id]))
            }
            (UnOp::Neg, Some(s @ (Int | UInt))) => {
                if let Some(l) = v.lit {
                    return Ok(self.lit_value(s, Lit::I(l.as_i64().wrapping_neg())));
                }
                Ok(self.op_result(op::S_NEGATE, v.ty.clone(), &[v.id]))
            }
            (UnOp::Not, Some(Bool)) => {
                if let Some(l) = v.lit {
                    return Ok(self.lit_value(Bool, Lit::B(!l.as_bool())));
                }
                Ok(self.op_result(op::LOGICAL_NOT, v.ty.clone(), &[v.id]))
            }
            (UnOp::BitNot, Some(s @ (Int | UInt))) => {
                if let Some(l) = v.lit {
                    return Ok(self.lit_value(s, Lit::I(!l.as_i64())));
                }
                Ok(self.op_result(op::NOT, v.ty.clone(), &[v.id]))
            }
            _ => err(pos, format!("invalid operand {} for unary operator", v.ty)),
        }
    }

    fn binary(&mut self, pos: Pos, o: BinOp, a: V, b: V) -> R<V> {
        use BinOp::*;
        match o {
            And | Or | Xor => {
                if a.ty != Ty::Scalar(Bool) || b.ty != Ty::Scalar(Bool) {
                    return err(pos, "logical operators need bool operands");
                }
                if let (Some(x), Some(y)) = (a.lit, b.lit) {
                    let (x, y) = (x.as_bool(), y.as_bool());
                    let r = match o {
                        And => x && y,
                        Or => x || y,
                        _ => x != y,
                    };
                    return Ok(self.lit_value(Bool, Lit::B(r)));
                }
                let opc = match o {
                    And => op::LOGICAL_AND,
                    Or => op::LOGICAL_OR,
                    _ => op::LOGICAL_NOT_EQUAL,
                };
                Ok(self.op_result(opc, Ty::Scalar(Bool), &[a.id, b.id]))
            }
            Eq | Ne => {
                let (a, b, ty) = self.unify(pos, a, b, true)?;
                let s = ty.scalar().expect("numeric");
                let n = ty.comps();
                if let (Some(x), Some(y), 1) = (a.lit, b.lit, n) {
                    let eq = match s {
                        Float => x.as_f64() == y.as_f64(),
                        Bool => x.as_bool() == y.as_bool(),
                        _ => x.as_i64() == y.as_i64(),
                    };
                    return Ok(self.lit_value(Bool, Lit::B(eq == (o == Eq))));
                }
                let opc = match (s, o) {
                    (Bool, Eq) => op::LOGICAL_EQUAL,
                    (Bool, _) => op::LOGICAL_NOT_EQUAL,
                    (Float, Eq) => op::F_ORD_EQUAL,
                    (Float, _) => op::F_UNORD_NOT_EQUAL,
                    (_, Eq) => op::I_EQUAL,
                    _ => op::I_NOT_EQUAL,
                };
                let r = self.op_result(opc, Ty::make(Bool, n), &[a.id, b.id]);
                if n > 1 {
                    return Ok(self.op_result(if o == Eq { op::ALL } else { op::ANY }, Ty::Scalar(Bool), &[r.id]));
                }
                Ok(r)
            }
            Lt | Gt | Le | Ge => {
                let (a, b, ty) = self.unify(pos, a, b, false)?;
                if ty.comps() != 1 {
                    return err(pos, "relational operators need scalars; use lessThan() and friends for vectors");
                }
                let s = ty.scalar().expect("numeric");
                if let (Some(x), Some(y)) = (a.lit, b.lit) {
                    let ord = if s == Float {
                        x.as_f64().partial_cmp(&y.as_f64())
                    } else if s == UInt {
                        Some((x.as_i64() as u32).cmp(&(y.as_i64() as u32)))
                    } else {
                        Some(x.as_i64().cmp(&y.as_i64()))
                    };
                    let r = match ord {
                        None => false,
                        Some(ord) => match o {
                            Lt => ord.is_lt(),
                            Gt => ord.is_gt(),
                            Le => ord.is_le(),
                            _ => ord.is_ge(),
                        },
                    };
                    return Ok(self.lit_value(Bool, Lit::B(r)));
                }
                let opc = compare_op(s, o);
                Ok(self.op_result(opc, Ty::Scalar(Bool), &[a.id, b.id]))
            }
            Add | Sub | Mul | Div | Mod => {
                if o == Mul && a.ty.scalar() == Some(Float) && b.ty.scalar() == Some(Float) {
                    let (an, bn) = (a.ty.comps(), b.ty.comps());
                    if an > 1 && bn == 1 && b.lit.is_none() {
                        return Ok(self.op_result(op::VECTOR_TIMES_SCALAR, a.ty.clone(), &[a.id, b.id]));
                    }
                    if bn > 1 && an == 1 && a.lit.is_none() {
                        return Ok(self.op_result(op::VECTOR_TIMES_SCALAR, b.ty.clone(), &[b.id, a.id]));
                    }
                }
                let (a, b, ty) = self.unify(pos, a, b, false)?;
                let s = ty.scalar().expect("numeric");
                if s == Float && o == Mod {
                    return err(pos, "'%' needs integers; use mod() for floats");
                }
                if let (Some(x), Some(y), 1) = (a.lit, b.lit, ty.comps())
                    && let Some(l) = fold_arith(s, o, x, y) {
                        return Ok(self.lit_value(s, l));
                    }
                let opc = match (s, o) {
                    (Float, Add) => op::F_ADD,
                    (Float, Sub) => op::F_SUB,
                    (Float, Mul) => op::F_MUL,
                    (Float, _) => op::F_DIV,
                    (_, Add) => op::I_ADD,
                    (_, Sub) => op::I_SUB,
                    (_, Mul) => op::I_MUL,
                    (Int, Div) => op::S_DIV,
                    (Int, _) => op::S_MOD,
                    (_, Div) => op::U_DIV,
                    _ => op::U_MOD,
                };
                Ok(self.op_result(opc, ty, &[a.id, b.id]))
            }
            BitAnd | BitOr | BitXor => {
                let (a, b, ty) = self.unify(pos, a, b, false)?;
                if ty.scalar() == Some(Float) {
                    return err(pos, "bitwise operators need integers");
                }
                if let (Some(x), Some(y), 1) = (a.lit, b.lit, ty.comps()) {
                    let (x, y) = (x.as_i64(), y.as_i64());
                    let r = match o {
                        BitAnd => x & y,
                        BitOr => x | y,
                        _ => x ^ y,
                    };
                    return Ok(self.lit_value(ty.scalar().expect("int"), Lit::I(r)));
                }
                let opc = match o {
                    BitAnd => op::BITWISE_AND,
                    BitOr => op::BITWISE_OR,
                    _ => op::BITWISE_XOR,
                };
                Ok(self.op_result(opc, ty, &[a.id, b.id]))
            }
            Shl | Shr => {
                let (Some(sa @ (Int | UInt)), Some(Int | UInt)) = (a.ty.scalar(), b.ty.scalar()) else {
                    return err(pos, "shift operators need integers");
                };
                let n = a.ty.comps();
                if b.ty.comps() != 1 && b.ty.comps() != n {
                    return err(pos, "shift amount must be a scalar or match the shifted vector");
                }
                if let (Some(x), Some(y), 1) = (a.lit, b.lit, n) {
                    let sh = (y.as_i64() & 31) as u32;
                    let r = match (o, sa) {
                        (Shl, _) => ((x.as_i64() as u32) << sh) as i64,
                        (_, Int) => ((x.as_i64() as i32) >> sh) as i64,
                        _ => ((x.as_i64() as u32) >> sh) as i64,
                    };
                    return Ok(self.lit_value(sa, Lit::I(r)));
                }
                let b = self.broadcast(b, n);
                let opc = match (o, sa) {
                    (Shl, _) => op::SHIFT_LEFT_LOGICAL,
                    (_, Int) => op::SHIFT_RIGHT_ARITHMETIC,
                    _ => op::SHIFT_RIGHT_LOGICAL,
                };
                Ok(self.op_result(opc, a.ty.clone(), &[a.id, b.id]))
            }
        }
    }

    fn construct(&mut self, pos: Pos, t: TypeName, args: Vec<V>) -> R<V> {
        let ty = Ty::of(t);
        match ty {
            Ty::Scalar(s) => {
                let [a] = <[V; 1]>::try_from(args).map_err(|_| CompileError { line: pos.line, col: pos.col, message: format!("{ty}() takes one argument") })?;
                let Some(as_) = a.ty.scalar() else { return err(pos, format!("cannot convert {} to {ty}", a.ty)) };
                let a = if a.ty.comps() > 1 { self.op_result(op::COMPOSITE_EXTRACT, Ty::Scalar(as_), &[a.id, 0]) } else { a };
                Ok(self.convert(a, s))
            }
            Ty::Vector(s, n) => {
                if args.is_empty() {
                    return err(pos, format!("{ty}() needs arguments"));
                }
                if args.len() == 1 && args[0].ty.comps() == 1 {
                    let a = args.into_iter().next().expect("one");
                    if a.ty.scalar().is_none() {
                        return err(pos, format!("cannot convert {} to {ty}", a.ty));
                    }
                    let a = self.convert(a, s);
                    return Ok(self.broadcast(a, n));
                }
                let count = args.len();
                let mut parts = Vec::new();
                let mut have = 0;
                for (i, a) in args.into_iter().enumerate() {
                    if have >= n {
                        return err(pos, format!("too many arguments to {ty}()"));
                    }
                    let Some(_) = a.ty.scalar() else { return err(pos, format!("cannot use {} in {ty}()", a.ty)) };
                    let a = self.convert(a, s);
                    let c = a.ty.comps();
                    let need = n - have;
                    let a = if c > need {
                        if i + 1 != count {
                            return err(pos, format!("too many components for {ty}()"));
                        }
                        if need == 1 {
                            self.op_result(op::COMPOSITE_EXTRACT, Ty::Scalar(s), &[a.id, 0])
                        } else {
                            let mut ops = vec![a.id, a.id];
                            ops.extend(0..need);
                            self.op_result(op::VECTOR_SHUFFLE, Ty::Vector(s, need), &ops)
                        }
                    } else {
                        a
                    };
                    have += a.ty.comps();
                    parts.push(a);
                }
                if have != n {
                    return err(pos, format!("not enough components for {ty}()"));
                }
                if parts.len() == 1 {
                    return Ok(parts.pop().expect("one"));
                }
                let ids: Vec<u32> = parts.iter().map(|p| p.id).collect();
                if parts.iter().all(|p| p.lit.is_some()) {
                    let tid = self.ty_id(&ty);
                    let id = self.m.c_composite(tid, &ids);
                    return Ok(V { id, ty, lit: None });
                }
                Ok(self.op_result(op::COMPOSITE_CONSTRUCT, ty, &ids))
            }
            _ => err(pos, format!("{ty} has no constructor")),
        }
    }

    fn builtin(&mut self, pos: Pos, name: &str, args: Vec<V>) -> R<V> {
        let argc = |n: usize| -> R<()> {
            if args.len() == n { Ok(()) } else { err(pos, format!("{name}() takes {n} argument(s), {} given", args.len())) }
        };
        let float1 = |g: &mut Self, args: Vec<V>, inst: u32| -> R<V> {
            let (a, ty) = g.unify_args(pos, args, true, false)?;
            let ids: Vec<u32> = a.iter().map(|v| v.id).collect();
            Ok(g.ext(inst, ty, &ids))
        };
        match name {
            "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh" | "tanh" | "exp" | "log" | "exp2" | "log2"
            | "sqrt" | "inversesqrt" | "floor" | "ceil" | "fract" | "trunc" | "round" | "roundEven" | "normalize" => {
                argc(1)?;
                let inst = match name {
                    "radians" => glsl::RADIANS,
                    "degrees" => glsl::DEGREES,
                    "sin" => glsl::SIN,
                    "cos" => glsl::COS,
                    "tan" => glsl::TAN,
                    "asin" => glsl::ASIN,
                    "acos" => glsl::ACOS,
                    "sinh" => glsl::SINH,
                    "cosh" => glsl::COSH,
                    "tanh" => glsl::TANH,
                    "exp" => glsl::EXP,
                    "log" => glsl::LOG,
                    "exp2" => glsl::EXP2,
                    "log2" => glsl::LOG2,
                    "sqrt" => glsl::SQRT,
                    "inversesqrt" => glsl::INVERSE_SQRT,
                    "floor" => glsl::FLOOR,
                    "ceil" => glsl::CEIL,
                    "fract" => glsl::FRACT,
                    "trunc" => glsl::TRUNC,
                    "round" => glsl::ROUND,
                    "roundEven" => glsl::ROUND_EVEN,
                    _ => glsl::NORMALIZE,
                };
                float1(self, args, inst)
            }
            "atan" => match args.len() {
                1 => float1(self, args, glsl::ATAN),
                2 => {
                    let (a, ty) = self.unify_args(pos, args, true, false)?;
                    Ok(self.ext(glsl::ATAN2, ty, &[a[0].id, a[1].id]))
                }
                _ => err(pos, "atan() takes 1 or 2 arguments"),
            },
            "pow" | "reflect" | "cross" => {
                argc(2)?;
                let (a, ty) = self.unify_args(pos, args, true, false)?;
                if name == "cross" && ty != Ty::Vector(Float, 3) {
                    return err(pos, "cross() needs vec3 arguments");
                }
                let inst = match name {
                    "pow" => glsl::POW,
                    "reflect" => glsl::REFLECT,
                    _ => glsl::CROSS,
                };
                Ok(self.ext(inst, ty, &[a[0].id, a[1].id]))
            }
            "length" => {
                argc(1)?;
                let (a, _) = self.unify_args(pos, args, true, false)?;
                Ok(self.ext(glsl::LENGTH, Ty::Scalar(Float), &[a[0].id]))
            }
            "distance" => {
                argc(2)?;
                let (a, _) = self.unify_args(pos, args, true, false)?;
                Ok(self.ext(glsl::DISTANCE, Ty::Scalar(Float), &[a[0].id, a[1].id]))
            }
            "dot" => {
                argc(2)?;
                let (a, ty) = self.unify_args(pos, args, true, false)?;
                if ty.comps() == 1 {
                    return Ok(self.op_result(op::F_MUL, ty, &[a[0].id, a[1].id]));
                }
                Ok(self.op_result(op::DOT, Ty::Scalar(Float), &[a[0].id, a[1].id]))
            }
            "abs" | "sign" => {
                argc(1)?;
                let (a, ty) = self.unify_args(pos, args, false, false)?;
                let inst = match (name, ty.scalar()) {
                    ("abs", Some(Float)) => glsl::F_ABS,
                    ("abs", Some(Int)) => glsl::S_ABS,
                    ("sign", Some(Float)) => glsl::F_SIGN,
                    ("sign", Some(Int)) => glsl::S_SIGN,
                    _ => return err(pos, format!("{name}() is not defined for {ty}")),
                };
                Ok(self.ext(inst, ty, &[a[0].id]))
            }
            "min" | "max" => {
                argc(2)?;
                let (a, ty) = self.unify_args(pos, args, false, true)?;
                let inst = match (name, ty.scalar()) {
                    ("min", Some(Float)) => glsl::F_MIN,
                    ("min", Some(Int)) => glsl::S_MIN,
                    ("min", _) => glsl::U_MIN,
                    (_, Some(Float)) => glsl::F_MAX,
                    (_, Some(Int)) => glsl::S_MAX,
                    _ => glsl::U_MAX,
                };
                Ok(self.ext(inst, ty, &[a[0].id, a[1].id]))
            }
            "clamp" => {
                argc(3)?;
                let (a, ty) = self.unify_args(pos, args, false, true)?;
                let inst = match ty.scalar() {
                    Some(Float) => glsl::F_CLAMP,
                    Some(Int) => glsl::S_CLAMP,
                    _ => glsl::U_CLAMP,
                };
                Ok(self.ext(inst, ty, &[a[0].id, a[1].id, a[2].id]))
            }
            "mix" => {
                argc(3)?;
                if args[2].ty.scalar() == Some(Bool) {
                    let mut it = args.into_iter();
                    let (x, y, c) = (it.next().expect("x"), it.next().expect("y"), it.next().expect("c"));
                    let (x, y, ty) = self.unify(pos, x, y, true)?;
                    if c.ty.comps() != ty.comps() {
                        return err(pos, "mix() selector must match the value size");
                    }
                    return Ok(self.op_result(op::SELECT, ty, &[c.id, y.id, x.id]));
                }
                let (a, ty) = self.unify_args(pos, args, true, true)?;
                Ok(self.ext(glsl::F_MIX, ty, &[a[0].id, a[1].id, a[2].id]))
            }
            "step" => {
                argc(2)?;
                let (a, ty) = self.unify_args(pos, args, true, true)?;
                Ok(self.ext(glsl::STEP, ty, &[a[0].id, a[1].id]))
            }
            "smoothstep" | "fma" => {
                argc(3)?;
                let (a, ty) = self.unify_args(pos, args, true, name == "smoothstep")?;
                let inst = if name == "fma" { glsl::FMA } else { glsl::SMOOTH_STEP };
                Ok(self.ext(inst, ty, &[a[0].id, a[1].id, a[2].id]))
            }
            "mod" => {
                argc(2)?;
                let (a, ty) = self.unify_args(pos, args, true, true)?;
                Ok(self.op_result(op::F_MOD, ty, &[a[0].id, a[1].id]))
            }
            "dFdx" | "dFdy" | "fwidth" => {
                argc(1)?;
                if self.stage != Stage::Fragment {
                    return err(pos, format!("{name}() is only available in fragment shaders"));
                }
                let (a, ty) = self.unify_args(pos, args, true, false)?;
                let opc = match name {
                    "dFdx" => op::DPDX,
                    "dFdy" => op::DPDY,
                    _ => op::FWIDTH,
                };
                Ok(self.op_result(opc, ty, &[a[0].id]))
            }
            "texture" | "textureLod" => {
                let lod = name == "textureLod";
                if args.len() != if lod { 3 } else { 2 } {
                    return err(pos, format!("{name}() takes {} arguments", if lod { 3 } else { 2 }));
                }
                let mut it = args.into_iter();
                let smp = it.next().expect("sampler");
                if smp.ty != Ty::Sampler2D {
                    return err(pos, format!("{name}() needs a sampler2D"));
                }
                let uv = it.next().expect("uv");
                let uv = self.coerce(pos, uv, &Ty::Vector(Float, 2))?;
                let ty = Ty::Vector(Float, 4);
                if lod {
                    let l = it.next().expect("lod");
                    let l = self.coerce(pos, l, &Ty::Scalar(Float))?;
                    return Ok(self.op_result(op::IMAGE_SAMPLE_EXPLICIT_LOD, ty, &[smp.id, uv.id, 2, l.id]));
                }
                if self.stage == Stage::Fragment {
                    Ok(self.op_result(op::IMAGE_SAMPLE_IMPLICIT_LOD, ty, &[smp.id, uv.id]))
                } else {
                    let zero = self.lit_value(Float, Lit::F(0.0));
                    Ok(self.op_result(op::IMAGE_SAMPLE_EXPLICIT_LOD, ty, &[smp.id, uv.id, 2, zero.id]))
                }
            }
            "texelFetch" | "textureSize" => {
                let fetch = name == "texelFetch";
                argc(if fetch { 3 } else { 2 })?;
                let mut it = args.into_iter();
                let smp = it.next().expect("sampler");
                if smp.ty != Ty::Sampler2D {
                    return err(pos, format!("{name}() needs a sampler2D"));
                }
                let img_ty = self.m.t_image_2d();
                let img = self.m.id();
                emit(&mut self.body, op::IMAGE, &[img_ty, img, smp.id]);
                if fetch {
                    let p = it.next().expect("coord");
                    let p = self.coerce(pos, p, &Ty::Vector(Int, 2))?;
                    let l = it.next().expect("lod");
                    let l = self.coerce(pos, l, &Ty::Scalar(Int))?;
                    Ok(self.op_result(op::IMAGE_FETCH, Ty::Vector(Float, 4), &[img, p.id, 2, l.id]))
                } else {
                    self.m.capability(50); // ImageQuery
                    let l = it.next().expect("lod");
                    let l = self.coerce(pos, l, &Ty::Scalar(Int))?;
                    Ok(self.op_result(op::IMAGE_QUERY_SIZE_LOD, Ty::Vector(Int, 2), &[img, l.id]))
                }
            }
            "any" | "all" | "not" => {
                argc(1)?;
                let a = &args[0];
                if !matches!(a.ty, Ty::Vector(Bool, _)) {
                    return err(pos, format!("{name}() needs a bvec"));
                }
                match name {
                    "not" => Ok(self.op_result(op::LOGICAL_NOT, a.ty.clone(), &[a.id])),
                    "any" => Ok(self.op_result(op::ANY, Ty::Scalar(Bool), &[a.id])),
                    _ => Ok(self.op_result(op::ALL, Ty::Scalar(Bool), &[a.id])),
                }
            }
            "isnan" | "isinf" => {
                argc(1)?;
                let (a, ty) = self.unify_args(pos, args, true, false)?;
                let opc = if name == "isnan" { op::IS_NAN } else { op::IS_INF };
                Ok(self.op_result(opc, Ty::make(Bool, ty.comps()), &[a[0].id]))
            }
            "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal" | "notEqual" => {
                argc(2)?;
                let mut it = args.into_iter();
                let (a, b) = (it.next().expect("a"), it.next().expect("b"));
                let (a, b, ty) = self.unify(pos, a, b, matches!(name, "equal" | "notEqual"))?;
                let s = ty.scalar().expect("numeric");
                let o = match name {
                    "lessThan" => BinOp::Lt,
                    "lessThanEqual" => BinOp::Le,
                    "greaterThan" => BinOp::Gt,
                    "greaterThanEqual" => BinOp::Ge,
                    "equal" => BinOp::Eq,
                    _ => BinOp::Ne,
                };
                let opc = match (o, s) {
                    (BinOp::Eq, Bool) => op::LOGICAL_EQUAL,
                    (BinOp::Ne, Bool) => op::LOGICAL_NOT_EQUAL,
                    (BinOp::Eq, Float) => op::F_ORD_EQUAL,
                    (BinOp::Ne, Float) => op::F_UNORD_NOT_EQUAL,
                    (BinOp::Eq, _) => op::I_EQUAL,
                    (BinOp::Ne, _) => op::I_NOT_EQUAL,
                    _ => compare_op(s, o),
                };
                Ok(self.op_result(opc, Ty::make(Bool, ty.comps()), &[a.id, b.id]))
            }
            "floatBitsToInt" | "floatBitsToUint" | "intBitsToFloat" | "uintBitsToFloat" => {
                argc(1)?;
                let a = &args[0];
                let (from, to) = match name {
                    "floatBitsToInt" => (Float, Int),
                    "floatBitsToUint" => (Float, UInt),
                    "intBitsToFloat" => (Int, Float),
                    _ => (UInt, Float),
                };
                if a.ty.scalar() != Some(from) {
                    return err(pos, format!("{name}() needs a {} argument", Ty::Scalar(from)));
                }
                Ok(self.op_result(op::BITCAST, Ty::make(to, a.ty.comps()), &[a.id]))
            }
            _ => err(pos, format!("unknown function '{name}' (user functions must be defined before use)")),
        }
    }
}

fn compare_op(s: Scalar, o: BinOp) -> u32 {
    match (s, o) {
        (Float, BinOp::Lt) => op::F_ORD_LESS_THAN,
        (Float, BinOp::Gt) => op::F_ORD_GREATER_THAN,
        (Float, BinOp::Le) => op::F_ORD_LESS_THAN_EQUAL,
        (Float, _) => op::F_ORD_GREATER_THAN_EQUAL,
        (Int, BinOp::Lt) => op::S_LESS_THAN,
        (Int, BinOp::Gt) => op::S_GREATER_THAN,
        (Int, BinOp::Le) => op::S_LESS_THAN_EQUAL,
        (Int, _) => op::S_GREATER_THAN_EQUAL,
        (_, BinOp::Lt) => op::U_LESS_THAN,
        (_, BinOp::Gt) => op::U_GREATER_THAN,
        (_, BinOp::Le) => op::U_LESS_THAN_EQUAL,
        _ => op::U_GREATER_THAN_EQUAL,
    }
}

/// Folds scalar arithmetic on two literals with 32-bit semantics; `None` leaves it to
/// the GPU (division by zero, and float `%` which is rejected earlier).
fn fold_arith(s: Scalar, o: BinOp, x: Lit, y: Lit) -> Option<Lit> {
    match s {
        Float => {
            let (x, y) = (x.as_f64() as f32, y.as_f64() as f32);
            let r = match o {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => x / y,
                _ => return None,
            };
            Some(Lit::F(r as f64))
        }
        Int => {
            let (x, y) = (x.as_i64() as i32, y.as_i64() as i32);
            let r = match o {
                BinOp::Add => x.wrapping_add(y),
                BinOp::Sub => x.wrapping_sub(y),
                BinOp::Mul => x.wrapping_mul(y),
                BinOp::Div if y != 0 => x.wrapping_div(y),
                BinOp::Mod if y > 0 && x >= 0 => x % y,
                _ => return None,
            };
            Some(Lit::I(r as i64))
        }
        UInt => {
            let (x, y) = (x.as_i64() as u32, y.as_i64() as u32);
            let r = match o {
                BinOp::Add => x.wrapping_add(y),
                BinOp::Sub => x.wrapping_sub(y),
                BinOp::Mul => x.wrapping_mul(y),
                BinOp::Div if y != 0 => x / y,
                BinOp::Mod if y != 0 => x % y,
                _ => return None,
            };
            Some(Lit::I(r as i64))
        }
        Bool => None,
    }
}
