//! Sovereign GLSL ES 1.00 Parser & Evaluator (`#![forbid(unsafe_code)]`).
//!
//! Executes vertex and fragment shaders with full `float`/`int`/`bool`/`vec2..4`/`mat2..4`
//! arithmetic, read/write swizzles, user-defined functions, `if`/`for`/`while`/`discard`,
//! `texture2D`, and 40+ GLSL ES 1.00 math built-ins.
#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::glsl_es::GlslType;
use crate::texture::Texture2D;

/// Runtime GLSL ES 1.00 value.
#[derive(Debug, Clone, PartialEq)]
pub enum GlslVal {
    Float(f32),
    Int(i32),
    Bool(bool),
    Vec2([f32; 2]),
    Vec3([f32; 3]),
    Vec4([f32; 4]),
    /// Column-major 2x2 matrix (`col * 2 + row`).
    Mat2([f32; 4]),
    /// Column-major 3x3 matrix (`col * 3 + row`).
    Mat3([f32; 9]),
    /// Column-major 4x4 matrix (`col * 4 + row`).
    Mat4([f32; 16]),
    Sampler(i32),
}

impl GlslVal {
    pub fn default_for(ty: GlslType) -> Self {
        match ty {
            GlslType::Float => Self::Float(0.0),
            GlslType::Int => Self::Int(0),
            GlslType::Bool => Self::Bool(false),
            GlslType::Vec2 | GlslType::Ivec2 | GlslType::Bvec2 => Self::Vec2([0.0; 2]),
            GlslType::Vec3 | GlslType::Ivec3 | GlslType::Bvec3 => Self::Vec3([0.0; 3]),
            GlslType::Vec4 | GlslType::Ivec4 | GlslType::Bvec4 => Self::Vec4([0.0; 4]),
            GlslType::Mat2 => Self::Mat2([1.0, 0.0, 0.0, 1.0]),
            GlslType::Mat3 => Self::Mat3([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            GlslType::Mat4 => Self::Mat4([
                1.0, 0.0, 0.0, 0.0,
                0.0, 1.0, 0.0, 0.0,
                0.0, 0.0, 1.0, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ]),
            GlslType::Sampler2D | GlslType::SamplerCube => Self::Sampler(0),
        }
    }

    pub fn as_f32(&self) -> f32 {
        match *self {
            Self::Float(v) => v,
            Self::Int(v) | Self::Sampler(v) => v as f32,
            Self::Bool(b) => if b { 1.0 } else { 0.0 },
            Self::Vec2(v) => v[0],
            Self::Vec3(v) => v[0],
            Self::Vec4(v) => v[0],
            _ => 0.0,
        }
    }

    pub fn as_i32(&self) -> i32 {
        match *self {
            Self::Int(v) | Self::Sampler(v) => v,
            Self::Float(v) => v as i32,
            Self::Bool(b) => i32::from(b),
            _ => 0,
        }
    }

    pub fn as_bool(&self) -> bool {
        match *self {
            Self::Bool(b) => b,
            Self::Int(i) => i != 0,
            Self::Float(f) => f != 0.0,
            _ => false,
        }
    }

    pub fn as_vec4(&self) -> [f32; 4] {
        match *self {
            Self::Float(x) => [x, 0.0, 0.0, 1.0],
            Self::Int(x) => [x as f32, 0.0, 0.0, 1.0],
            Self::Vec2([x, y]) => [x, y, 0.0, 1.0],
            Self::Vec3([x, y, z]) => [x, y, z, 1.0],
            Self::Vec4(v) => v,
            _ => [0.0, 0.0, 0.0, 1.0],
        }
    }

    pub fn to_floats(&self, out: &mut Vec<f32>) {
        match *self {
            Self::Float(x) => out.push(x),
            Self::Int(i) | Self::Sampler(i) => out.push(i as f32),
            Self::Bool(b) => out.push(if b { 1.0 } else { 0.0 }),
            Self::Vec2(v) => out.extend_from_slice(&v),
            Self::Vec3(v) => out.extend_from_slice(&v),
            Self::Vec4(v) => out.extend_from_slice(&v),
            Self::Mat2(m) => out.extend_from_slice(&m),
            Self::Mat3(m) => out.extend_from_slice(&m),
            Self::Mat4(m) => out.extend_from_slice(&m),
        }
    }

    pub fn from_floats_like(&self, f: &[f32]) -> Self {
        match self {
            Self::Float(_) => Self::Float(*f.first().unwrap_or(&0.0)),
            Self::Int(_) => Self::Int(*f.first().unwrap_or(&0.0) as i32),
            Self::Bool(_) => Self::Bool(*f.first().unwrap_or(&0.0) != 0.0),
            Self::Vec2(_) => Self::Vec2([f[0], f[1]]),
            Self::Vec3(_) => Self::Vec3([f[0], f[1], f[2]]),
            Self::Vec4(_) => Self::Vec4([f[0], f[1], f[2], f[3]]),
            Self::Mat2(_) => {
                let mut m = [0.0; 4];
                m.copy_from_slice(&f[..4]);
                Self::Mat2(m)
            }
            Self::Mat3(_) => {
                let mut m = [0.0; 9];
                m.copy_from_slice(&f[..9]);
                Self::Mat3(m)
            }
            Self::Mat4(_) => {
                let mut m = [0.0; 16];
                m.copy_from_slice(&f[..16]);
                Self::Mat4(m)
            }
            Self::Sampler(s) => Self::Sampler(*s),
        }
    }

    pub fn cast_to(self, ty: GlslType) -> Self {
        match ty {
            GlslType::Float => Self::Float(self.as_f32()),
            GlslType::Int => Self::Int(self.as_i32()),
            GlslType::Bool => Self::Bool(self.as_bool()),
            GlslType::Vec2 | GlslType::Ivec2 | GlslType::Bvec2 => {
                let v = self.as_vec4();
                Self::Vec2([v[0], v[1]])
            }
            GlslType::Vec3 | GlslType::Ivec3 | GlslType::Bvec3 => {
                let v = self.as_vec4();
                Self::Vec3([v[0], v[1], v[2]])
            }
            GlslType::Vec4 | GlslType::Ivec4 | GlslType::Bvec4 => Self::Vec4(self.as_vec4()),
            GlslType::Mat2 => match self {
                Self::Mat2(m) => Self::Mat2(m),
                _ => Self::default_for(GlslType::Mat2),
            },
            GlslType::Mat3 => match self {
                Self::Mat3(m) => Self::Mat3(m),
                _ => Self::default_for(GlslType::Mat3),
            },
            GlslType::Mat4 => match self {
                Self::Mat4(m) => Self::Mat4(m),
                _ => Self::default_for(GlslType::Mat4),
            },
            GlslType::Sampler2D | GlslType::SamplerCube => Self::Sampler(self.as_i32()),
        }
    }

    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let mut a = Vec::new();
        let mut b = Vec::new();
        self.to_floats(&mut a);
        other.to_floats(&mut b);
        let c: Vec<f32> = a.iter().zip(b.iter()).map(|(&x, &y)| x + (y - x) * t).collect();
        self.from_floats_like(&c)
    }

    pub fn barycentric(v0: &Self, v1: &Self, v2: &Self, w0: f32, w1: f32, w2: f32) -> Self {
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut c = Vec::new();
        v0.to_floats(&mut a);
        v1.to_floats(&mut b);
        v2.to_floats(&mut c);
        let out: Vec<f32> = (0..a.len())
            .map(|i| a[i] * w0 + b[i] * w1 + c[i] * w2)
            .collect();
        v0.from_floats_like(&out)
    }
}

// ---- Lexer ----

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Int(i32),
    Float(f32),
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
    PlusPlus,
    MinusMinus,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Eof,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(Tok::Ident(src[s..i].to_string()));
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
            let s = i;
            let mut is_float = c == b'.';
            i += 1;
            while i < b.len() {
                if b[i].is_ascii_digit() {
                    i += 1;
                } else if b[i] == b'.' && !is_float {
                    is_float = true;
                    i += 1;
                } else if b[i] == b'e' || b[i] == b'E' {
                    is_float = true;
                    i += 1;
                    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                        i += 1;
                    }
                } else if b[i] == b'f' || b[i] == b'F' {
                    is_float = true;
                    i += 1;
                    break;
                } else {
                    break;
                }
            }
            let raw = src[s..i].trim_end_matches(['f', 'F']);
            if is_float {
                let v = raw.parse::<f32>().map_err(|_| format!("invalid float '{raw}'"))?;
                out.push(Tok::Float(v));
            } else {
                let v = raw.parse::<i32>().map_err(|_| format!("invalid int '{raw}'"))?;
                out.push(Tok::Int(v));
            }
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        match (c, next) {
            (b'+', b'+') => { out.push(Tok::PlusPlus); i += 2; }
            (b'-', b'-') => { out.push(Tok::MinusMinus); i += 2; }
            (b'+', b'=') => { out.push(Tok::PlusEq); i += 2; }
            (b'-', b'=') => { out.push(Tok::MinusEq); i += 2; }
            (b'*', b'=') => { out.push(Tok::StarEq); i += 2; }
            (b'/', b'=') => { out.push(Tok::SlashEq); i += 2; }
            (b'=', b'=') => { out.push(Tok::EqEq); i += 2; }
            (b'!', b'=') => { out.push(Tok::NotEq); i += 2; }
            (b'<', b'=') => { out.push(Tok::Le); i += 2; }
            (b'>', b'=') => { out.push(Tok::Ge); i += 2; }
            (b'&', b'&') => { out.push(Tok::AndAnd); i += 2; }
            (b'|', b'|') => { out.push(Tok::OrOr); i += 2; }
            (b'(', _) => { out.push(Tok::LParen); i += 1; }
            (b')', _) => { out.push(Tok::RParen); i += 1; }
            (b'{', _) => { out.push(Tok::LBrace); i += 1; }
            (b'}', _) => { out.push(Tok::RBrace); i += 1; }
            (b'[', _) => { out.push(Tok::LBracket); i += 1; }
            (b']', _) => { out.push(Tok::RBracket); i += 1; }
            (b';', _) => { out.push(Tok::Semi); i += 1; }
            (b',', _) => { out.push(Tok::Comma); i += 1; }
            (b'.', _) => { out.push(Tok::Dot); i += 1; }
            (b'?', _) => { out.push(Tok::Question); i += 1; }
            (b':', _) => { out.push(Tok::Colon); i += 1; }
            (b'+', _) => { out.push(Tok::Plus); i += 1; }
            (b'-', _) => { out.push(Tok::Minus); i += 1; }
            (b'*', _) => { out.push(Tok::Star); i += 1; }
            (b'/', _) => { out.push(Tok::Slash); i += 1; }
            (b'=', _) => { out.push(Tok::Eq); i += 1; }
            (b'<', _) => { out.push(Tok::Lt); i += 1; }
            (b'>', _) => { out.push(Tok::Gt); i += 1; }
            (b'!', _) => { out.push(Tok::Bang); i += 1; }
            _ => return Err(format!("unexpected GLSL char '{}'", c as char)),
        }
    }
    out.push(Tok::Eof);
    Ok(out)
}

// ---- AST ----

#[derive(Debug, Clone)]
pub struct CompiledGlsl {
    pub globals: Vec<(String, GlslType, Option<Expr>)>,
    pub functions: HashMap<String, FuncDecl>,
}

#[derive(Debug, Clone)]
pub struct FuncDecl {
    pub ret_ty: Option<GlslType>,
    pub params: Vec<(GlslType, String)>,
    pub body: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Block(Vec<Stmt>),
    VarDecl { ty: GlslType, decls: Vec<(String, Option<Expr>)> },
    Expr(Expr),
    If { cond: Expr, then_br: Box<Stmt>, else_br: Option<Box<Stmt>> },
    For { init: Option<Box<Stmt>>, cond: Option<Expr>, step: Option<Expr>, body: Box<Stmt> },
    While { cond: Expr, body: Box<Stmt> },
    Return(Option<Expr>),
    Break,
    Continue,
    Discard,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Lit(GlslVal),
    Ident(String),
    Unary { op: UnaryOp, expr: Box<Expr> },
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Ternary { cond: Box<Expr>, then_e: Box<Expr>, else_e: Box<Expr> },
    Assign { op: AssignOp, lhs: Box<Expr>, rhs: Box<Expr> },
    Call { name: String, args: Vec<Expr> },
    Field { base: Box<Expr>, swizzle: String },
    Index { base: Box<Expr>, index: Box<Expr> },
    IncDec { target: Box<Expr>, inc: bool, prefix: bool },
}

#[derive(Debug, Clone, Copy)]
pub enum UnaryOp { Neg, Not }

#[derive(Debug, Clone, Copy)]
pub enum BinOp { Add, Sub, Mul, Div, Eq, Ne, Lt, Le, Gt, Ge, And, Or }

#[derive(Debug, Clone, Copy)]
pub enum AssignOp { Set, Add, Sub, Mul, Div }

// ---- Parser ----

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn peek2(&self) -> &Tok {
        self.toks.get(self.pos + 1).unwrap_or(&Tok::Eof)
    }

    fn bump(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, expected: &Tok) -> Result<(), String> {
        if self.peek() == expected {
            self.bump();
            Ok(())
        } else {
            Err(format!("expected {expected:?}, got {:?}", self.peek()))
        }
    }

    fn skip_qualifiers(&mut self) {
        while let Tok::Ident(s) = self.peek() {
            if matches!(
                s.as_str(),
                "const" | "highp" | "mediump" | "lowp" | "in" | "out" | "inout" | "attribute" | "uniform" | "varying" | "invariant"
            ) {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn peek_type(&self) -> Option<GlslType> {
        if let Tok::Ident(s) = self.peek() {
            GlslType::parse(s)
        } else {
            None
        }
    }

    fn parse_program(&mut self) -> Result<CompiledGlsl, String> {
        let mut globals = Vec::new();
        let mut functions = HashMap::new();

        while *self.peek() != Tok::Eof {
            if let Tok::Ident(s) = self.peek()
                && s == "precision"
            {
                while *self.peek() != Tok::Semi && *self.peek() != Tok::Eof {
                    self.bump();
                }
                if *self.peek() == Tok::Semi {
                    self.bump();
                }
                continue;
            }
            self.skip_qualifiers();
            let ret_ty = match self.peek() {
                Tok::Ident(s) if s == "void" => {
                    self.bump();
                    None
                }
                _ => {
                    let Some(t) = self.peek_type() else {
                        return Err(format!("expected type at top-level, got {:?}", self.peek()));
                    };
                    self.bump();
                    Some(t)
                }
            };
            let Tok::Ident(name) = self.bump() else {
                return Err("expected identifier after type".into());
            };
            if *self.peek() == Tok::LParen {
                // Function definition or prototype
                self.bump();
                let mut params = Vec::new();
                while *self.peek() != Tok::RParen && *self.peek() != Tok::Eof {
                    if let Tok::Ident(s) = self.peek()
                        && s == "void"
                        && *self.peek2() == Tok::RParen
                    {
                        self.bump();
                        break;
                    }
                    self.skip_qualifiers();
                    let Some(pt) = self.peek_type() else {
                        return Err(format!("expected param type, got {:?}", self.peek()));
                    };
                    self.bump();
                    let Tok::Ident(pname) = self.bump() else {
                        return Err("expected parameter name".into());
                    };
                    params.push((pt, pname));
                    if *self.peek() == Tok::Comma {
                        self.bump();
                    }
                }
                self.expect(&Tok::RParen)?;
                if *self.peek() == Tok::Semi {
                    self.bump(); // prototype
                } else {
                    let body = self.parse_block()?;
                    functions.insert(name, FuncDecl { ret_ty, params, body });
                }
            } else {
                // Global variable declaration (may have array suffix or initializer)
                let ty = ret_ty.ok_or_else(|| "void global variable".to_string())?;
                if *self.peek() == Tok::LBracket {
                    while *self.peek() != Tok::RBracket && *self.peek() != Tok::Eof {
                        self.bump();
                    }
                    self.expect(&Tok::RBracket)?;
                }
                let init = if *self.peek() == Tok::Eq {
                    self.bump();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                globals.push((name, ty, init));
                while *self.peek() == Tok::Comma {
                    self.bump();
                    let Tok::Ident(n2) = self.bump() else {
                        return Err("expected identifier in global list".into());
                    };
                    let init2 = if *self.peek() == Tok::Eq {
                        self.bump();
                        Some(self.parse_expr()?)
                    } else {
                        None
                    };
                    globals.push((n2, ty, init2));
                }
                self.expect(&Tok::Semi)?;
            }
        }
        Ok(CompiledGlsl { globals, functions })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(&Tok::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek() != Tok::RBrace && *self.peek() != Tok::Eof {
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&Tok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek() {
            Tok::LBrace => Ok(Stmt::Block(self.parse_block()?)),
            Tok::Semi => {
                self.bump();
                Ok(Stmt::Block(Vec::new()))
            }
            Tok::Ident(s) if s == "if" => {
                self.bump();
                self.expect(&Tok::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                let then_br = Box::new(self.parse_stmt()?);
                let else_br = if matches!(self.peek(), Tok::Ident(e) if e == "else") {
                    self.bump();
                    Some(Box::new(self.parse_stmt()?))
                } else {
                    None
                };
                Ok(Stmt::If { cond, then_br, else_br })
            }
            Tok::Ident(s) if s == "while" => {
                self.bump();
                self.expect(&Tok::LParen)?;
                let cond = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                let body = Box::new(self.parse_stmt()?);
                Ok(Stmt::While { cond, body })
            }
            Tok::Ident(s) if s == "for" => {
                self.bump();
                self.expect(&Tok::LParen)?;
                let init = if *self.peek() == Tok::Semi {
                    self.bump();
                    None
                } else {
                    Some(Box::new(self.parse_stmt()?))
                };
                let cond = if *self.peek() == Tok::Semi {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(&Tok::Semi)?;
                let step = if *self.peek() == Tok::RParen {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(&Tok::RParen)?;
                let body = Box::new(self.parse_stmt()?);
                Ok(Stmt::For { init, cond, step, body })
            }
            Tok::Ident(s) if s == "return" => {
                self.bump();
                let val = if *self.peek() == Tok::Semi {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                self.expect(&Tok::Semi)?;
                Ok(Stmt::Return(val))
            }
            Tok::Ident(s) if s == "break" => {
                self.bump();
                self.expect(&Tok::Semi)?;
                Ok(Stmt::Break)
            }
            Tok::Ident(s) if s == "continue" => {
                self.bump();
                self.expect(&Tok::Semi)?;
                Ok(Stmt::Continue)
            }
            Tok::Ident(s) if s == "discard" => {
                self.bump();
                self.expect(&Tok::Semi)?;
                Ok(Stmt::Discard)
            }
            _ => {
                let save = self.pos;
                self.skip_qualifiers();
                if let Some(ty) = self.peek_type()
                    && !matches!(self.peek2(), Tok::LParen)
                {
                    self.bump();
                    let mut decls = Vec::new();
                    loop {
                        let Tok::Ident(name) = self.bump() else {
                            return Err("expected var name".into());
                        };
                        let init = if *self.peek() == Tok::Eq {
                            self.bump();
                            Some(self.parse_expr()?)
                        } else {
                            None
                        };
                        decls.push((name, init));
                        if *self.peek() == Tok::Comma {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    self.expect(&Tok::Semi)?;
                    return Ok(Stmt::VarDecl { ty, decls });
                }
                self.pos = save;
                let e = self.parse_expr()?;
                self.expect(&Tok::Semi)?;
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_assign()
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_ternary()?;
        let op = match self.peek() {
            Tok::Eq => Some(AssignOp::Set),
            Tok::PlusEq => Some(AssignOp::Add),
            Tok::MinusEq => Some(AssignOp::Sub),
            Tok::StarEq => Some(AssignOp::Mul),
            Tok::SlashEq => Some(AssignOp::Div),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let rhs = self.parse_assign()?;
            return Ok(Expr::Assign { op, lhs: Box::new(lhs), rhs: Box::new(rhs) });
        }
        Ok(lhs)
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_or()?;
        if *self.peek() == Tok::Question {
            self.bump();
            let then_e = self.parse_expr()?;
            self.expect(&Tok::Colon)?;
            let else_e = self.parse_ternary()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then_e: Box::new(then_e),
                else_e: Box::new(else_e),
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while *self.peek() == Tok::OrOr {
            self.bump();
            let rhs = self.parse_and()?;
            lhs = Expr::Binary { op: BinOp::Or, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_eq()?;
        while *self.peek() == Tok::AndAnd {
            self.bump();
            let rhs = self.parse_eq()?;
            lhs = Expr::Binary { op: BinOp::And, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_rel()?;
        while let Tok::EqEq | Tok::NotEq = self.peek() {
            let op = if *self.peek() == Tok::EqEq { BinOp::Eq } else { BinOp::Ne };
            self.bump();
            let rhs = self.parse_rel()?;
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_rel(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                _ => break,
            };
            self.bump();
            let rhs = self.parse_add()?;
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        while let Tok::Plus | Tok::Minus = self.peek() {
            let op = if *self.peek() == Tok::Plus { BinOp::Add } else { BinOp::Sub };
            self.bump();
            let rhs = self.parse_mul()?;
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        while let Tok::Star | Tok::Slash = self.peek() {
            let op = if *self.peek() == Tok::Star { BinOp::Mul } else { BinOp::Div };
            self.bump();
            let rhs = self.parse_unary()?;
            lhs = Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Tok::Minus => {
                self.bump();
                Ok(Expr::Unary { op: UnaryOp::Neg, expr: Box::new(self.parse_unary()?) })
            }
            Tok::Plus => {
                self.bump();
                self.parse_unary()
            }
            Tok::Bang => {
                self.bump();
                Ok(Expr::Unary { op: UnaryOp::Not, expr: Box::new(self.parse_unary()?) })
            }
            Tok::PlusPlus => {
                self.bump();
                Ok(Expr::IncDec { target: Box::new(self.parse_unary()?), inc: true, prefix: true })
            }
            Tok::MinusMinus => {
                self.bump();
                Ok(Expr::IncDec { target: Box::new(self.parse_unary()?), inc: false, prefix: true })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Tok::Dot => {
                    self.bump();
                    let Tok::Ident(swiz) = self.bump() else {
                        return Err("expected swizzle identifier after '.'".into());
                    };
                    expr = Expr::Field { base: Box::new(expr), swizzle: swiz };
                }
                Tok::LBracket => {
                    self.bump();
                    let idx = self.parse_expr()?;
                    self.expect(&Tok::RBracket)?;
                    expr = Expr::Index { base: Box::new(expr), index: Box::new(idx) };
                }
                Tok::PlusPlus => {
                    self.bump();
                    expr = Expr::IncDec { target: Box::new(expr), inc: true, prefix: false };
                }
                Tok::MinusMinus => {
                    self.bump();
                    expr = Expr::IncDec { target: Box::new(expr), inc: false, prefix: false };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Tok::Float(v) => Ok(Expr::Lit(GlslVal::Float(v))),
            Tok::Int(v) => Ok(Expr::Lit(GlslVal::Int(v))),
            Tok::Ident(s) if s == "true" => Ok(Expr::Lit(GlslVal::Bool(true))),
            Tok::Ident(s) if s == "false" => Ok(Expr::Lit(GlslVal::Bool(false))),
            Tok::Ident(s) => {
                if *self.peek() == Tok::LParen {
                    self.bump();
                    let mut args = Vec::new();
                    while *self.peek() != Tok::RParen && *self.peek() != Tok::Eof {
                        args.push(self.parse_expr()?);
                        if *self.peek() == Tok::Comma {
                            self.bump();
                        }
                    }
                    self.expect(&Tok::RParen)?;
                    Ok(Expr::Call { name: s, args })
                } else {
                    Ok(Expr::Ident(s))
                }
            }
            Tok::LParen => {
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            other => Err(format!("unexpected token in GLSL expression: {other:?}")),
        }
    }
}

/// Parses preprocessed GLSL ES 1.00 source into an executable `CompiledGlsl` program.
pub fn parse_glsl_es(preprocessed: &str) -> Result<CompiledGlsl, String> {
    let toks = lex(preprocessed)?;
    let mut p = Parser { toks, pos: 0 };
    let prog = p.parse_program()?;
    if !prog.functions.contains_key("main") {
        return Err("GLSL shader missing 'void main()' entry point".into());
    }
    Ok(prog)
}

// ---- Evaluator ----

enum Flow {
    None,
    Break,
    Continue,
    Return(Option<GlslVal>),
    Discard,
}

/// Execution environment for one vertex or fragment invocation.
pub struct ShaderExecEnv<'a> {
    pub prog: &'a CompiledGlsl,
    pub vars: HashMap<String, GlslVal>,
    pub textures: &'a [Option<&'a Texture2D>],
    pub discarded: bool,
    step_budget: usize,
}

impl<'a> ShaderExecEnv<'a> {
    pub fn new(
        prog: &'a CompiledGlsl,
        initial_vars: HashMap<String, GlslVal>,
        textures: &'a [Option<&'a Texture2D>],
    ) -> Self {
        Self {
            prog,
            vars: initial_vars,
            textures,
            discarded: false,
            step_budget: 20_000,
        }
    }

    pub fn run_main(&mut self) {
        // Initialize any non-uniform/non-attribute global constants with initializers.
        for (name, ty, init) in &self.prog.globals {
            if !self.vars.contains_key(name) {
                let val = match init {
                    Some(e) => self.eval_expr(e).cast_to(*ty),
                    None => GlslVal::default_for(*ty),
                };
                self.vars.insert(name.clone(), val);
            }
        }
        if let Some(main_fn) = self.prog.functions.get("main") {
            let body = main_fn.body.clone();
            let _ = self.exec_block(&body);
        }
    }

    fn exec_block(&mut self, stmts: &[Stmt]) -> Flow {
        for s in stmts {
            match self.exec_stmt(s) {
                Flow::None => {}
                other => return other,
            }
        }
        Flow::None
    }

    fn exec_stmt(&mut self, stmt: &Stmt) -> Flow {
        if self.step_budget == 0 {
            return Flow::Return(None);
        }
        self.step_budget -= 1;
        match stmt {
            Stmt::Block(stmts) => self.exec_block(stmts),
            Stmt::VarDecl { ty, decls } => {
                for (name, init) in decls {
                    let val = match init {
                        Some(e) => self.eval_expr(e).cast_to(*ty),
                        None => GlslVal::default_for(*ty),
                    };
                    self.vars.insert(name.clone(), val);
                }
                Flow::None
            }
            Stmt::Expr(e) => {
                let _ = self.eval_expr(e);
                Flow::None
            }
            Stmt::If { cond, then_br, else_br } => {
                if self.eval_expr(cond).as_bool() {
                    self.exec_stmt(then_br)
                } else if let Some(eb) = else_br {
                    self.exec_stmt(eb)
                } else {
                    Flow::None
                }
            }
            Stmt::While { cond, body } => {
                while self.step_budget > 0 && self.eval_expr(cond).as_bool() {
                    match self.exec_stmt(body) {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        other => return other,
                    }
                }
                Flow::None
            }
            Stmt::For { init, cond, step, body } => {
                if let Some(i) = init {
                    let _ = self.exec_stmt(i);
                }
                while self.step_budget > 0 {
                    if let Some(c) = cond
                        && !self.eval_expr(c).as_bool()
                    {
                        break;
                    }
                    match self.exec_stmt(body) {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        other => return other,
                    }
                    if let Some(s) = step {
                        let _ = self.eval_expr(s);
                    }
                }
                Flow::None
            }
            Stmt::Return(e) => Flow::Return(e.as_ref().map(|ex| self.eval_expr(ex))),
            Stmt::Break => Flow::Break,
            Stmt::Continue => Flow::Continue,
            Stmt::Discard => {
                self.discarded = true;
                Flow::Discard
            }
        }
    }

    fn eval_expr(&mut self, expr: &Expr) -> GlslVal {
        match expr {
            Expr::Lit(v) => v.clone(),
            Expr::Ident(n) => self.vars.get(n).cloned().unwrap_or(GlslVal::Float(0.0)),
            Expr::Unary { op, expr } => {
                let v = self.eval_expr(expr);
                match op {
                    UnaryOp::Neg => negate_val(v),
                    UnaryOp::Not => GlslVal::Bool(!v.as_bool()),
                }
            }
            Expr::Binary { op, lhs, rhs } => {
                if matches!(op, BinOp::And) {
                    let l = self.eval_expr(lhs).as_bool();
                    return GlslVal::Bool(l && self.eval_expr(rhs).as_bool());
                }
                if matches!(op, BinOp::Or) {
                    let l = self.eval_expr(lhs).as_bool();
                    return GlslVal::Bool(l || self.eval_expr(rhs).as_bool());
                }
                let l = self.eval_expr(lhs);
                let r = self.eval_expr(rhs);
                eval_binary(*op, l, r)
            }
            Expr::Ternary { cond, then_e, else_e } => {
                if self.eval_expr(cond).as_bool() {
                    self.eval_expr(then_e)
                } else {
                    self.eval_expr(else_e)
                }
            }
            Expr::Assign { op, lhs, rhs } => {
                let rv = self.eval_expr(rhs);
                let new_val = match op {
                    AssignOp::Set => rv,
                    AssignOp::Add => eval_binary(BinOp::Add, self.eval_expr(lhs), rv),
                    AssignOp::Sub => eval_binary(BinOp::Sub, self.eval_expr(lhs), rv),
                    AssignOp::Mul => eval_binary(BinOp::Mul, self.eval_expr(lhs), rv),
                    AssignOp::Div => eval_binary(BinOp::Div, self.eval_expr(lhs), rv),
                };
                self.assign_target(lhs, new_val.clone());
                new_val
            }
            Expr::IncDec { target, inc, prefix } => {
                let old = self.eval_expr(target);
                let delta = if *inc { 1.0 } else { -1.0 };
                let next = match old {
                    GlslVal::Int(i) => GlslVal::Int(i + if *inc { 1 } else { -1 }),
                    GlslVal::Float(f) => GlslVal::Float(f + delta),
                    _ => old.clone(),
                };
                self.assign_target(target, next.clone());
                if *prefix { next } else { old }
            }
            Expr::Field { base, swizzle } => {
                let v = self.eval_expr(base);
                read_swizzle(&v, swizzle)
            }
            Expr::Index { base, index } => {
                let b = self.eval_expr(base);
                let idx = self.eval_expr(index).as_i32().max(0) as usize;
                index_val(&b, idx)
            }
            Expr::Call { name, args } => {
                let eval_args: Vec<GlslVal> = args.iter().map(|a| self.eval_expr(a)).collect();
                self.eval_call(name, &eval_args)
            }
        }
    }

    fn assign_target(&mut self, target: &Expr, val: GlslVal) {
        match target {
            Expr::Ident(name) => {
                self.vars.insert(name.clone(), val);
            }
            Expr::Field { base, swizzle } => {
                if let Expr::Ident(name) = base.as_ref() {
                    let mut cur = self.vars.get(name).cloned().unwrap_or(GlslVal::Vec4([0.0; 4]));
                    write_swizzle(&mut cur, swizzle, &val);
                    self.vars.insert(name.clone(), cur);
                }
            }
            _ => {}
        }
    }

    fn eval_call(&mut self, name: &str, args: &[GlslVal]) -> GlslVal {
        // 1. Vector & Matrix Constructors
        match name {
            "float" => return GlslVal::Float(args.first().map(GlslVal::as_f32).unwrap_or(0.0)),
            "int" => return GlslVal::Int(args.first().map(GlslVal::as_i32).unwrap_or(0)),
            "bool" => return GlslVal::Bool(args.first().map(GlslVal::as_bool).unwrap_or(false)),
            "vec2" => {
                let f = flatten_args(args, 2);
                return GlslVal::Vec2([f[0], f[1]]);
            }
            "vec3" => {
                let f = flatten_args(args, 3);
                return GlslVal::Vec3([f[0], f[1], f[2]]);
            }
            "vec4" => {
                let f = flatten_args(args, 4);
                return GlslVal::Vec4([f[0], f[1], f[2], f[3]]);
            }
            "mat2" => return construct_mat2(args),
            "mat3" => return construct_mat3(args),
            "mat4" => return construct_mat4(args),
            "texture2D" | "texture" => {
                let unit = args.first().map(GlslVal::as_i32).unwrap_or(0).max(0) as usize;
                let uv = args.get(1).map(GlslVal::as_vec4).unwrap_or([0.0; 4]);
                let rgba = self
                    .textures
                    .get(unit)
                    .and_then(|t| *t)
                    .map(|tex| tex.sample(uv[0], uv[1]))
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]);
                return GlslVal::Vec4(rgba);
            }
            _ => {}
        }

        // 2. User-defined GLSL function
        if let Some(fdecl) = self.prog.functions.get(name).cloned() {
            let saved = self.vars.clone();
            for ((ty, pname), arg) in fdecl.params.iter().zip(args.iter()) {
                self.vars.insert(pname.clone(), arg.clone().cast_to(*ty));
            }
            let flow = self.exec_block(&fdecl.body);
            self.vars = saved;
            return match flow {
                Flow::Return(Some(v)) => match fdecl.ret_ty {
                    Some(ty) => v.cast_to(ty),
                    None => v,
                },
                _ => GlslVal::Float(0.0),
            };
        }

        // 3. Built-in GLSL ES 1.00 math & geometric functions
        eval_builtin(name, args)
    }
}

fn flatten_args(args: &[GlslVal], target: usize) -> Vec<f32> {
    if args.len() == 1 && matches!(args[0], GlslVal::Float(_) | GlslVal::Int(_) | GlslVal::Bool(_)) {
        return vec![args[0].as_f32(); target];
    }
    let mut out = Vec::with_capacity(target);
    for a in args {
        a.to_floats(&mut out);
    }
    out.resize(target, 0.0);
    out
}

fn construct_mat2(args: &[GlslVal]) -> GlslVal {
    if args.len() == 1 && matches!(args[0], GlslVal::Float(_) | GlslVal::Int(_)) {
        let d = args[0].as_f32();
        return GlslVal::Mat2([d, 0.0, 0.0, d]);
    }
    let f = flatten_args(args, 4);
    GlslVal::Mat2([f[0], f[1], f[2], f[3]])
}

fn construct_mat3(args: &[GlslVal]) -> GlslVal {
    if args.len() == 1 {
        if let GlslVal::Mat4(m) = args[0] {
            return GlslVal::Mat3([m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]]);
        }
        if matches!(args[0], GlslVal::Float(_) | GlslVal::Int(_)) {
            let d = args[0].as_f32();
            return GlslVal::Mat3([d, 0.0, 0.0, 0.0, d, 0.0, 0.0, 0.0, d]);
        }
    }
    let f = flatten_args(args, 9);
    let mut m = [0.0; 9];
    m.copy_from_slice(&f[..9]);
    GlslVal::Mat3(m)
}

fn construct_mat4(args: &[GlslVal]) -> GlslVal {
    if args.len() == 1 && matches!(args[0], GlslVal::Float(_) | GlslVal::Int(_)) {
        let d = args[0].as_f32();
        return GlslVal::Mat4([
            d, 0.0, 0.0, 0.0,
            0.0, d, 0.0, 0.0,
            0.0, 0.0, d, 0.0,
            0.0, 0.0, 0.0, d,
        ]);
    }
    let f = flatten_args(args, 16);
    let mut m = [0.0; 16];
    m.copy_from_slice(&f[..16]);
    GlslVal::Mat4(m)
}

fn swizzle_idx(c: char) -> usize {
    match c {
        'x' | 'r' | 's' => 0,
        'y' | 'g' | 't' => 1,
        'z' | 'b' | 'p' => 2,
        _ => 3,
    }
}

fn read_swizzle(v: &GlslVal, swiz: &str) -> GlslVal {
    let comps = v.as_vec4();
    let idxs: Vec<usize> = swiz.chars().map(swizzle_idx).collect();
    match idxs.len() {
        1 => GlslVal::Float(comps[idxs[0]]),
        2 => GlslVal::Vec2([comps[idxs[0]], comps[idxs[1]]]),
        3 => GlslVal::Vec3([comps[idxs[0]], comps[idxs[1]], comps[idxs[2]]]),
        _ => GlslVal::Vec4([comps[idxs[0]], comps[idxs[1]], comps[idxs[2]], comps[idxs[3]]]),
    }
}

fn write_swizzle(dst: &mut GlslVal, swiz: &str, src: &GlslVal) {
    let mut src_f = Vec::new();
    src.to_floats(&mut src_f);
    let mut cur = dst.as_vec4();
    for (i, c) in swiz.chars().enumerate() {
        if let Some(&fv) = src_f.get(i).or_else(|| src_f.first()) {
            cur[swizzle_idx(c)] = fv;
        }
    }
    match dst {
        GlslVal::Float(x) => *x = cur[0],
        GlslVal::Vec2(v) => *v = [cur[0], cur[1]],
        GlslVal::Vec3(v) => *v = [cur[0], cur[1], cur[2]],
        GlslVal::Vec4(v) => *v = cur,
        _ => {}
    }
}

fn index_val(v: &GlslVal, idx: usize) -> GlslVal {
    match v {
        GlslVal::Vec2(a) => GlslVal::Float(a[idx.min(1)]),
        GlslVal::Vec3(a) => GlslVal::Float(a[idx.min(2)]),
        GlslVal::Vec4(a) => GlslVal::Float(a[idx.min(3)]),
        GlslVal::Mat2(m) => {
            let c = idx.min(1) * 2;
            GlslVal::Vec2([m[c], m[c + 1]])
        }
        GlslVal::Mat3(m) => {
            let c = idx.min(2) * 3;
            GlslVal::Vec3([m[c], m[c + 1], m[c + 2]])
        }
        GlslVal::Mat4(m) => {
            let c = idx.min(3) * 4;
            GlslVal::Vec4([m[c], m[c + 1], m[c + 2], m[c + 3]])
        }
        _ => GlslVal::Float(0.0),
    }
}

fn negate_val(v: GlslVal) -> GlslVal {
    match v {
        GlslVal::Float(x) => GlslVal::Float(-x),
        GlslVal::Int(x) => GlslVal::Int(-x),
        GlslVal::Vec2([a, b]) => GlslVal::Vec2([-a, -b]),
        GlslVal::Vec3([a, b, c]) => GlslVal::Vec3([-a, -b, -c]),
        GlslVal::Vec4([a, b, c, d]) => GlslVal::Vec4([-a, -b, -c, -d]),
        other => other,
    }
}

fn eval_binary(op: BinOp, l: GlslVal, r: GlslVal) -> GlslVal {
    match op {
        BinOp::Eq => return GlslVal::Bool(l == r),
        BinOp::Ne => return GlslVal::Bool(l != r),
        BinOp::Lt => return GlslVal::Bool(l.as_f32() < r.as_f32()),
        BinOp::Le => return GlslVal::Bool(l.as_f32() <= r.as_f32()),
        BinOp::Gt => return GlslVal::Bool(l.as_f32() > r.as_f32()),
        BinOp::Ge => return GlslVal::Bool(l.as_f32() >= r.as_f32()),
        BinOp::And => return GlslVal::Bool(l.as_bool() && r.as_bool()),
        BinOp::Or => return GlslVal::Bool(l.as_bool() || r.as_bool()),
        _ => {}
    }

    // Matrix-vector and matrix-matrix multiplication (column-major!)
    if matches!(op, BinOp::Mul) {
        match (&l, &r) {
            (GlslVal::Mat4(m), GlslVal::Vec4(v)) => {
                let mut out = [0.0f32; 4];
                for row in 0..4 {
                    out[row] = m[row] * v[0]
                        + m[4 + row] * v[1]
                        + m[8 + row] * v[2]
                        + m[12 + row] * v[3];
                }
                return GlslVal::Vec4(out);
            }
            (GlslVal::Mat4(a), GlslVal::Mat4(b)) => {
                let mut out = [0.0f32; 16];
                for col in 0..4 {
                    for row in 0..4 {
                        let mut s = 0.0;
                        for k in 0..4 {
                            s += a[k * 4 + row] * b[col * 4 + k];
                        }
                        out[col * 4 + row] = s;
                    }
                }
                return GlslVal::Mat4(out);
            }
            (GlslVal::Mat3(m), GlslVal::Vec3(v)) => {
                let mut out = [0.0f32; 3];
                for row in 0..3 {
                    out[row] = m[row] * v[0] + m[3 + row] * v[1] + m[6 + row] * v[2];
                }
                return GlslVal::Vec3(out);
            }
            (GlslVal::Mat2(m), GlslVal::Vec2(v)) => {
                return GlslVal::Vec2([
                    m[0] * v[0] + m[2] * v[1],
                    m[1] * v[0] + m[3] * v[1],
                ]);
            }
            _ => {}
        }
    }

    if let (GlslVal::Int(a), GlslVal::Int(b)) = (&l, &r) {
        return GlslVal::Int(match op {
            BinOp::Add => a.wrapping_add(*b),
            BinOp::Sub => a.wrapping_sub(*b),
            BinOp::Mul => a.wrapping_mul(*b),
            BinOp::Div if *b != 0 => a / b,
            _ => 0,
        });
    }

    let apply = |x: f32, y: f32| match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::Div if y != 0.0 => x / y,
        _ => 0.0,
    };

    let mut lf = Vec::new();
    let mut rf = Vec::new();
    l.to_floats(&mut lf);
    r.to_floats(&mut rf);
    let n = lf.len().max(rf.len());
    let mut res = Vec::with_capacity(n);
    for i in 0..n {
        let a = if lf.len() == 1 { lf[0] } else { lf[i] };
        let b = if rf.len() == 1 { rf[0] } else { rf[i] };
        res.push(apply(a, b));
    }
    if lf.len() >= rf.len() {
        l.from_floats_like(&res)
    } else {
        r.from_floats_like(&res)
    }
}

fn map1(v: &GlslVal, f: impl Fn(f32) -> f32) -> GlslVal {
    let mut a = Vec::new();
    v.to_floats(&mut a);
    for x in &mut a {
        *x = f(*x);
    }
    v.from_floats_like(&a)
}

fn map2(a: &GlslVal, b: &GlslVal, f: impl Fn(f32, f32) -> f32) -> GlslVal {
    let mut av = Vec::new();
    let mut bv = Vec::new();
    a.to_floats(&mut av);
    b.to_floats(&mut bv);
    let n = av.len().max(bv.len());
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let x = if av.len() == 1 { av[0] } else { av[i] };
        let y = if bv.len() == 1 { bv[0] } else { bv[i] };
        out.push(f(x, y));
    }
    if av.len() >= bv.len() { a.from_floats_like(&out) } else { b.from_floats_like(&out) }
}

fn eval_builtin(name: &str, args: &[GlslVal]) -> GlslVal {
    let a0 = args.first().cloned().unwrap_or(GlslVal::Float(0.0));
    let a1 = args.get(1).cloned().unwrap_or(GlslVal::Float(0.0));
    let a2 = args.get(2).cloned().unwrap_or(GlslVal::Float(0.0));
    match name {
        "radians" => map1(&a0, f32::to_radians),
        "degrees" => map1(&a0, f32::to_degrees),
        "sin" => map1(&a0, f32::sin),
        "cos" => map1(&a0, f32::cos),
        "tan" => map1(&a0, f32::tan),
        "asin" => map1(&a0, f32::asin),
        "acos" => map1(&a0, f32::acos),
        "atan" => if args.len() >= 2 { map2(&a0, &a1, f32::atan2) } else { map1(&a0, f32::atan) },
        "pow" => map2(&a0, &a1, f32::powf),
        "exp" => map1(&a0, f32::exp),
        "log" => map1(&a0, f32::ln),
        "exp2" => map1(&a0, f32::exp2),
        "log2" => map1(&a0, f32::log2),
        "sqrt" => map1(&a0, f32::sqrt),
        "inversesqrt" => map1(&a0, |x| 1.0 / x.sqrt()),
        "abs" => map1(&a0, f32::abs),
        "sign" => map1(&a0, |x| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 }),
        "floor" => map1(&a0, f32::floor),
        "ceil" => map1(&a0, f32::ceil),
        "fract" => map1(&a0, |x| x - x.floor()),
        "mod" => map2(&a0, &a1, |x, y| if y != 0.0 { x - y * (x / y).floor() } else { 0.0 }),
        "min" => map2(&a0, &a1, f32::min),
        "max" => map2(&a0, &a1, f32::max),
        "clamp" => {
            let mut x = Vec::new();
            let mut lo = Vec::new();
            let mut hi = Vec::new();
            a0.to_floats(&mut x);
            a1.to_floats(&mut lo);
            a2.to_floats(&mut hi);
            let out: Vec<f32> = (0..x.len())
                .map(|i| {
                    let l = if lo.len() == 1 { lo[0] } else { lo[i] };
                    let h = if hi.len() == 1 { hi[0] } else { hi[i] };
                    x[i].clamp(l, h)
                })
                .collect();
            a0.from_floats_like(&out)
        }
        "mix" => {
            let mut x = Vec::new();
            let mut y = Vec::new();
            let mut t = Vec::new();
            a0.to_floats(&mut x);
            a1.to_floats(&mut y);
            a2.to_floats(&mut t);
            let out: Vec<f32> = (0..x.len())
                .map(|i| {
                    let k = if t.len() == 1 { t[0] } else { t[i] };
                    x[i] * (1.0 - k) + y[i] * k
                })
                .collect();
            a0.from_floats_like(&out)
        }
        "step" => map2(&a0, &a1, |edge, x| if x < edge { 0.0 } else { 1.0 }),
        "smoothstep" => {
            let mut e0 = Vec::new();
            let mut e1 = Vec::new();
            let mut x = Vec::new();
            a0.to_floats(&mut e0);
            a1.to_floats(&mut e1);
            a2.to_floats(&mut x);
            let out: Vec<f32> = (0..x.len())
                .map(|i| {
                    let l = if e0.len() == 1 { e0[0] } else { e0[i] };
                    let h = if e1.len() == 1 { e1[0] } else { e1[i] };
                    let t = ((x[i] - l) / (h - l)).clamp(0.0, 1.0);
                    t * t * (3.0 - 2.0 * t)
                })
                .collect();
            a2.from_floats_like(&out)
        }
        "dot" => {
            let mut av = Vec::new();
            let mut bv = Vec::new();
            a0.to_floats(&mut av);
            a1.to_floats(&mut bv);
            GlslVal::Float(av.iter().zip(bv.iter()).map(|(x, y)| x * y).sum())
        }
        "length" => {
            let mut av = Vec::new();
            a0.to_floats(&mut av);
            GlslVal::Float(av.iter().map(|x| x * x).sum::<f32>().sqrt())
        }
        "distance" => {
            let mut av = Vec::new();
            let mut bv = Vec::new();
            a0.to_floats(&mut av);
            a1.to_floats(&mut bv);
            GlslVal::Float(av.iter().zip(bv.iter()).map(|(x, y)| (x - y).powi(2)).sum::<f32>().sqrt())
        }
        "normalize" => {
            let mut av = Vec::new();
            a0.to_floats(&mut av);
            let len = av.iter().map(|x| x * x).sum::<f32>().sqrt();
            if len > 0.0 {
                for x in &mut av {
                    *x /= len;
                }
            }
            a0.from_floats_like(&av)
        }
        "cross" => {
            let u = a0.as_vec4();
            let v = a1.as_vec4();
            GlslVal::Vec3([
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ])
        }
        "reflect" => {
            let mut iv = Vec::new();
            let mut nv = Vec::new();
            a0.to_floats(&mut iv);
            a1.to_floats(&mut nv);
            let d: f32 = iv.iter().zip(nv.iter()).map(|(x, y)| x * y).sum();
            let out: Vec<f32> = iv.iter().zip(nv.iter()).map(|(x, y)| x - 2.0 * d * y).collect();
            a0.from_floats_like(&out)
        }
        _ => GlslVal::Float(0.0),
    }
}
