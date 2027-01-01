//! The abstract syntax tree, modelled on ESTree.

use crate::span::Span;
pub use crate::name::Name;

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub module: bool,
    pub strict: bool,
    pub span: Span,
}

// ---------------------------------------------------------------------------
// Statements

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Expr(Box<Expr>, Span),
    /// A directive prologue entry such as `"use strict"` (kept for its raw text).
    /// A directive-prologue string: raw source text and its string value (the statement's
    /// completion value in scripts and eval code).
    Directive(String, String, Span),
    Block(Vec<Stmt>, Span),
    Empty(Span),
    Debugger(Span),
    Var(VarDecl),
    Function(Box<Function>),
    Class(Box<Class>),
    Return(Option<Box<Expr>>, Span),
    If {
        test: Box<Expr>,
        cons: Box<Stmt>,
        alt: Option<Box<Stmt>>,
        span: Span,
    },
    Labeled {
        label: String,
        body: Box<Stmt>,
        span: Span,
    },
    Break(Option<String>, Span),
    Continue(Option<String>, Span),
    With {
        object: Box<Expr>,
        body: Box<Stmt>,
        span: Span,
    },
    Switch {
        discriminant: Box<Expr>,
        cases: Vec<SwitchCase>,
        span: Span,
    },
    Throw(Box<Expr>, Span),
    Try {
        block: Vec<Stmt>,
        handler: Option<Box<CatchClause>>,
        finalizer: Option<Vec<Stmt>>,
        span: Span,
    },
    While {
        test: Box<Expr>,
        body: Box<Stmt>,
        span: Span,
    },
    DoWhile {
        body: Box<Stmt>,
        test: Box<Expr>,
        span: Span,
    },
    For {
        init: Option<ForInit>,
        test: Option<Box<Expr>>,
        update: Option<Box<Expr>>,
        body: Box<Stmt>,
        span: Span,
    },
    ForIn {
        left: ForHead,
        right: Box<Expr>,
        body: Box<Stmt>,
        span: Span,
    },
    ForOf {
        left: ForHead,
        right: Box<Expr>,
        body: Box<Stmt>,
        is_await: bool,
        span: Span,
    },
    Import(Box<ImportDecl>),
    Export(Box<ExportDecl>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
    Using,
    AwaitUsing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDecl {
    pub kind: VarKind,
    pub decls: Vec<VarDeclarator>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VarDeclarator {
    pub target: Pattern,
    pub init: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ForInit {
    Var(Box<VarDecl>),
    Expr(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ForHead {
    Var(VarKind, Box<Pattern>),
    Pattern(Box<Pattern>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchCase {
    pub test: Option<Box<Expr>>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CatchClause {
    pub param: Option<Pattern>,
    pub body: Vec<Stmt>,
    pub span: Span,
}

// ---------------------------------------------------------------------------
// Functions and classes

#[derive(Debug, Clone, PartialEq)]
pub struct Function {
    pub name: Option<Name>,
    pub params: Vec<Param>,
    pub body: FunctionBody,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_arrow: bool,
    /// Body is strict, either inherited or from its own `"use strict"`.
    pub strict: bool,
    /// Parameters are a plain list of identifiers (no defaults, rest or patterns).
    pub simple_params: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FunctionBody {
    Block(Vec<Stmt>),
    /// An arrow function's expression body.
    Expr(Box<Expr>),
    /// Not parsed (built-in code read with [`crate::parser::parse_script_skipping`]): the
    /// function is compiled lazily from its source, which parses the body then. Holds every
    /// identifier the body mentions, a superset of the outer bindings it can reach.
    Skipped(Box<[Name]>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub pattern: Pattern,
    pub default: Option<Box<Expr>>,
    pub rest: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub name: Option<Name>,
    pub super_class: Option<Box<Expr>>,
    pub members: Vec<ClassMember>,
    pub decorators: Vec<Expr>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Get,
    Set,
    Constructor,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClassMember {
    Method {
        key: PropKey,
        func: Box<Function>,
        kind: MethodKind,
        is_static: bool,
        decorators: Vec<Expr>,
        span: Span,
    },
    Field {
        key: PropKey,
        value: Option<Box<Expr>>,
        is_static: bool,
        /// `accessor x = 1` (decorators proposal auto-accessor).
        is_accessor: bool,
        decorators: Vec<Expr>,
        span: Span,
    },
    StaticBlock(Vec<Stmt>, Span),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PropKey {
    Ident(Name),
    Str(String),
    Number(f64),
    BigInt(String),
    Computed(Box<Expr>),
    Private(String),
}

// ---------------------------------------------------------------------------
// Modules

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub specifiers: Vec<ImportSpecifier>,
    /// `import defer * as ns from "x"`: the defer phase (the import-defer proposal).
    pub defer: bool,
    pub source: String,
    pub attributes: Vec<(String, String)>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImportSpecifier {
    Default(String),
    Namespace(String),
    Named { imported: String, local: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExportDecl {
    /// `export var/let/const/function/class ...`
    Decl(Stmt, Span),
    /// `export default <expr | function | class>`
    Default(Stmt, Span),
    /// `export { a as b, c }` optionally `from "x"`.
    Named {
        specifiers: Vec<(String, String)>,
        source: Option<String>,
        span: Span,
    },
    /// `export * from "x"` / `export * as ns from "x"`.
    All {
        alias: Option<String>,
        source: String,
        span: Span,
    },
}

// ---------------------------------------------------------------------------
// Patterns (binding and assignment targets)

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Ident(Name, Span),
    Object {
        props: Vec<ObjectPatternProp>,
        rest: Option<Box<Pattern>>,
        span: Span,
    },
    Array {
        elems: Vec<Option<PatternElem>>,
        rest: Option<Box<Pattern>>,
        span: Span,
    },
    /// An assignment target that is a member expression (`a.b = ...` in destructuring).
    Expr(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PatternElem {
    pub target: Pattern,
    pub default: Option<Box<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObjectPatternProp {
    pub key: PropKey,
    pub value: Pattern,
    pub default: Option<Box<Expr>>,
    pub shorthand: bool,
}

// ---------------------------------------------------------------------------
// Expressions

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Minus,
    Plus,
    Not,
    BitNot,
    TypeOf,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Inc,
    Dec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    NotEq,
    StrictEq,
    StrictNotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    InstanceOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicalOp {
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Binary(BinaryOp),
    Logical(LogicalOp),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Ident(Name, Span),
    This(Span),
    Super(Span),
    Null(Span),
    Bool(bool, Span),
    Number(f64, Span),
    BigInt(String, Span),
    Str(String, Span),
    // Boxed slices and strings (not `Vec`/`String`) keep these rare variants from making
    // every `Expr` bigger.
    RegExp {
        pattern: Box<str>,
        flags: Box<str>,
        span: Span,
    },
    Template {
        quasis: Box<[TemplatePart]>,
        exprs: Vec<Expr>,
        span: Span,
    },
    TaggedTemplate {
        tag: Box<Expr>,
        quasis: Box<[TemplatePart]>,
        exprs: Box<[Expr]>,
        span: Span,
    },
    Array(Vec<Option<ArrayElem>>, Span),
    Object(Vec<ObjectProp>, Span),
    Function(Box<Function>),
    Arrow(Box<Function>),
    Class(Box<Class>),
    Unary {
        op: UnaryOp,
        arg: Box<Expr>,
        span: Span,
    },
    Update {
        op: UpdateOp,
        prefix: bool,
        arg: Box<Expr>,
        span: Span,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: Span,
    },
    /// `#x in obj`
    PrivateIn {
        name: String,
        right: Box<Expr>,
        span: Span,
    },
    Logical {
        op: LogicalOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: Span,
    },
    Assign {
        op: AssignOp,
        target: Box<Pattern>,
        value: Box<Expr>,
        span: Span,
    },
    Conditional {
        test: Box<Expr>,
        cons: Box<Expr>,
        alt: Box<Expr>,
        span: Span,
    },
    Member {
        object: Box<Expr>,
        prop: MemberProp,
        optional: bool,
        span: Span,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<ArrayElem>,
        optional: bool,
        span: Span,
    },
    /// Wraps an optional chain (`a?.b.c`) so short-circuiting stops at its end.
    OptionalChain(Box<Expr>, Span),
    New {
        callee: Box<Expr>,
        args: Vec<ArrayElem>,
        span: Span,
    },
    Sequence(Vec<Expr>, Span),
    Yield {
        arg: Option<Box<Expr>>,
        delegate: bool,
        span: Span,
    },
    Await(Box<Expr>, Span),
    /// `new.target`
    NewTarget(Span),
    /// `import.meta`
    ImportMeta(Span),
    /// `import(specifier, options?)`
    ImportCall {
        /// Written `import.source(..)`.
        source_phase: bool,
        /// Written `import.defer(..)`.
        defer_phase: bool,
        source: Box<Expr>,
        options: Option<Box<Expr>>,
        span: Span,
    },
    /// Parenthesised expression, kept so `(a) = 1` and `(a, b) => x` can be checked.
    Paren(Box<Expr>, Span),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemplatePart {
    pub cooked: Option<String>,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ArrayElem {
    Expr(Expr),
    Spread(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub enum MemberProp {
    Ident(Name),
    Private(String),
    Computed(Box<Expr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ObjectProp {
    KeyValue(PropKey, Expr),
    /// `{ a }` and, while the object may still become a pattern, `{ a = 1 }`.
    Shorthand(Name, Option<Box<Expr>>, Span),
    Method {
        key: PropKey,
        func: Box<Function>,
        kind: MethodKind,
    },
    Spread(Expr),
}

impl Expr {
    pub fn span(&self) -> Span {
        use Expr::*;
        match self {
            Ident(_, s) | This(s) | Super(s) | Null(s) | Bool(_, s) | Number(_, s)
            | BigInt(_, s) | Str(_, s) | Array(_, s) | Object(_, s) | Sequence(_, s)
            | Await(_, s) | NewTarget(s) | ImportMeta(s) | Paren(_, s) | OptionalChain(_, s) => *s,
            RegExp { span, .. }
            | Template { span, .. }
            | TaggedTemplate { span, .. }
            | Unary { span, .. }
            | Update { span, .. }
            | Binary { span, .. }
            | PrivateIn { span, .. }
            | Logical { span, .. }
            | Assign { span, .. }
            | Conditional { span, .. }
            | Member { span, .. }
            | Call { span, .. }
            | New { span, .. }
            | Yield { span, .. }
            | ImportCall { span, .. } => *span,
            Function(f) | Arrow(f) => f.span,
            Class(c) => c.span,
        }
    }
}

impl Expr {
    /// Moves this expression out, leaving a cheap `null` literal in its place.
    pub fn take(&mut self) -> Expr {
        let span = self.span();
        std::mem::replace(self, Expr::Null(span))
    }

    /// Moves every directly nested expression into `out`, leaving cheap leaves
    /// behind, so dropping a deep tree never recurses on the native stack.
    fn detach_children(&mut self, out: &mut Vec<Expr>) {
        fn bx(b: &mut Box<Expr>, out: &mut Vec<Expr>) {
            if b.has_children() {
                out.push(b.take());
            }
        }
        fn elems(v: &mut Vec<ArrayElem>, out: &mut Vec<Expr>) {
            for el in v.drain(..) {
                match el {
                    ArrayElem::Expr(e) | ArrayElem::Spread(e) => out.push(e),
                }
            }
        }
        match self {
            Expr::Template { exprs, .. } => out.append(exprs),
            Expr::TaggedTemplate { tag, exprs, .. } => {
                bx(tag, out);
                out.extend(std::mem::take(exprs).into_vec());
            }
            Expr::Array(items, _) => {
                for el in items.drain(..).flatten() {
                    match el {
                        ArrayElem::Expr(e) | ArrayElem::Spread(e) => out.push(e),
                    }
                }
            }
            Expr::Object(props, _) => {
                for p in props.drain(..) {
                    match p {
                        ObjectProp::KeyValue(PropKey::Computed(k), v) => {
                            out.push(*k);
                            out.push(v);
                        }
                        ObjectProp::KeyValue(_, v) | ObjectProp::Spread(v) => out.push(v),
                        ObjectProp::Shorthand(_, Some(init), _) => out.push(*init),
                        _ => {}
                    }
                }
            }
            Expr::Unary { arg, .. } | Expr::Update { arg, .. } => bx(arg, out),
            Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
                bx(left, out);
                bx(right, out);
            }
            Expr::PrivateIn { right, .. } => bx(right, out),
            Expr::Assign { value, .. } => bx(value, out),
            Expr::Conditional { test, cons, alt, .. } => {
                bx(test, out);
                bx(cons, out);
                bx(alt, out);
            }
            Expr::Member { object, prop, .. } => {
                bx(object, out);
                if let MemberProp::Computed(p) = prop {
                    bx(p, out);
                }
            }
            Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
                bx(callee, out);
                elems(args, out);
            }
            Expr::Sequence(items, _) => out.append(items),
            Expr::Yield { arg: Some(a), .. } => bx(a, out),
            Expr::OptionalChain(a, _) | Expr::Await(a, _) | Expr::Paren(a, _) => bx(a, out),
            Expr::ImportCall { source, options, .. } => {
                bx(source, out);
                if let Some(o) = options {
                    bx(o, out);
                }
            }
            _ => {}
        }
    }

    fn has_children(&self) -> bool {
        !matches!(
            self,
            Expr::Ident(..)
                | Expr::This(_)
                | Expr::Super(_)
                | Expr::Null(_)
                | Expr::Bool(..)
                | Expr::Number(..)
                | Expr::BigInt(..)
                | Expr::Str(..)
                | Expr::RegExp { .. }
                | Expr::NewTarget(_)
                | Expr::ImportMeta(_)
        )
    }
}

/// Deeply nested expressions (`1+1+...+1` with 10^5 terms, `((((x))))`) would
/// otherwise be freed by native recursion and overflow the thread's stack.
impl Drop for Expr {
    fn drop(&mut self) {
        if !self.has_children() {
            return;
        }
        let mut pending = Vec::new();
        self.detach_children(&mut pending);
        while let Some(mut e) = pending.pop() {
            e.detach_children(&mut pending);
            // `e` now holds only leaves; its own `drop` returns after one shallow pass.
        }
    }
}
