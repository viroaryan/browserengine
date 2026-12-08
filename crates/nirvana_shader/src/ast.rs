//! Syntax tree of the shader language.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scalar {
    Bool,
    Int,
    UInt,
    Float,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeName {
    Void,
    Scalar(Scalar),
    Vector(Scalar, u32),
    Sampler2D,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interp {
    Smooth,
    Flat,
    NoPerspective,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    None,
    In,
    Out,
    Uniform,
    Buffer,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub location: Option<u32>,
    pub set: Option<u32>,
    pub binding: Option<u32>,
    pub push_constant: bool,
    pub std140: bool,
    pub std430: bool,
}

#[derive(Clone, Debug)]
pub struct GlobalVar {
    pub pos: Pos,
    pub layout: Layout,
    pub storage: Storage,
    pub interp: Interp,
    pub ty: TypeName,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct BlockMember {
    pub pos: Pos,
    pub ty: TypeName,
    pub name: String,
    /// `None`: not an array. `Some(None)`: runtime-sized. `Some(Some(n))`: fixed size.
    pub array: Option<Option<u32>>,
}

#[derive(Clone, Debug)]
pub struct BlockDecl {
    pub pos: Pos,
    pub layout: Layout,
    pub storage: Storage,
    pub readonly: bool,
    pub name: String,
    pub members: Vec<BlockMember>,
    pub instance: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub pos: Pos,
    pub ty: TypeName,
    pub name: String,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub pos: Pos,
    pub ty: TypeName,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct FuncDef {
    pub pos: Pos,
    pub ret: TypeName,
    pub name: String,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
}

#[derive(Clone, Debug)]
pub enum Item {
    Var(GlobalVar),
    Block(BlockDecl),
    Const(ConstDecl),
    Func(FuncDef),
}

#[derive(Clone, Debug)]
pub struct Unit {
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Empty,
    Block(Vec<Stmt>),
    Decl { pos: Pos, ty: TypeName, is_const: bool, vars: Vec<(String, Option<Expr>)> },
    Expr(Expr),
    If { cond: Expr, then: Box<Stmt>, els: Option<Box<Stmt>> },
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, step: Option<Expr>, body: Box<Stmt> },
    While { cond: Expr, body: Box<Stmt> },
    Return(Pos, Option<Expr>),
    Break(Pos),
    Continue(Pos),
    Discard(Pos),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    And,
    Or,
    Xor,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Plus,
    Not,
    BitNot,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub pos: Pos,
    pub kind: ExprKind,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(u64),
    UInt(u64),
    Float(f64),
    Bool(bool),
    Ident(String),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    /// `a = b` (op `None`) or `a op= b`.
    Assign(Option<BinOp>, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Construct(TypeName, Vec<Expr>),
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `++x` / `--x` (`pre`) or `x++` / `x--`; `delta` is +1 or -1.
    IncDec { pre: bool, delta: i8, target: Box<Expr> },
}
