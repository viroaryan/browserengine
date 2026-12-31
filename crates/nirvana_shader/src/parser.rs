//! Recursive-descent parser producing the syntax tree.

use crate::CompileError;
use crate::ast::*;
use crate::lexer::{Tok, Token};

type R<T> = Result<T, CompileError>;

pub fn parse(tokens: &[Token]) -> R<Unit> {
    let mut p = Parser { t: tokens, i: 0, depth: 0 };
    let mut items = Vec::new();
    while p.peek() != &Tok::Eof {
        if let Some(item) = p.item()? {
            items.push(item);
        }
    }
    Ok(Unit { items })
}

pub fn type_name(s: &str) -> Option<TypeName> {
    use Scalar::*;
    Some(match s {
        "void" => TypeName::Void,
        "bool" => TypeName::Scalar(Bool),
        "int" => TypeName::Scalar(Int),
        "uint" => TypeName::Scalar(UInt),
        "float" => TypeName::Scalar(Float),
        "sampler2D" => TypeName::Sampler2D,
        _ => {
            let (kind, n) = s.split_at(s.len().checked_sub(1)?);
            let n: u32 = n.parse().ok().filter(|n| (2..=4).contains(n))?;
            let sc = match kind {
                "vec" => Float,
                "ivec" => Int,
                "uvec" => UInt,
                "bvec" => Bool,
                _ => return None,
            };
            TypeName::Vector(sc, n)
        }
    })
}

const IGNORED_QUALIFIERS: &[&str] =
    &["highp", "mediump", "lowp", "smooth", "centroid", "writeonly", "restrict", "coherent", "volatile", "invariant", "precise"];

/// How deeply expressions and statements may nest. A page's shader is parsed, checked and
/// compiled by recursive passes, so without a limit 300 nested parentheses (or a sum of
/// 1,000 terms) overflowed the stack and took the whole browser down. GLSL ES 1.00 §4.1.9
/// and the WebGL conformance suite let a compiler refuse such a shader; ANGLE does the same.
pub const MAX_NESTING: usize = 256;

struct Parser<'a> {
    t: &'a [Token],
    i: usize,
    /// Current nesting of expressions and statements, plus the length of the operator
    /// chain being built, which nests the tree just as deeply.
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> &Tok {
        &self.t[self.i].tok
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.t[(self.i + n).min(self.t.len() - 1)].tok
    }
    fn pos(&self) -> Pos {
        self.t[self.i].pos
    }
    fn bump(&mut self) {
        if self.i + 1 < self.t.len() {
            self.i += 1;
        }
    }
    /// Runs `f` one nesting level deeper, refusing past [`MAX_NESTING`].
    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        if self.depth >= MAX_NESTING {
            return self.err("expression or statement nested too deeply");
        }
        self.depth += 1;
        let out = f(self);
        self.depth -= 1;
        out
    }

    fn err<T>(&self, msg: impl Into<String>) -> R<T> {
        let p = self.pos();
        Err(CompileError { line: p.line, col: p.col, message: msg.into() })
    }
    fn is(&self, p: &str) -> bool {
        matches!(self.peek(), Tok::Punct(q) if *q == p)
    }
    fn eat(&mut self, p: &str) -> bool {
        if self.is(p) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, p: &str) -> R<()> {
        if self.eat(p) { Ok(()) } else { self.err(format!("expected '{p}', found {}", self.describe())) }
    }
    fn describe(&self) -> String {
        match self.peek() {
            Tok::Ident(s) => format!("'{s}'"),
            Tok::Int(v) | Tok::UInt(v) => format!("'{v}'"),
            Tok::Float(v) => format!("'{v}'"),
            Tok::Punct(p) => format!("'{p}'"),
            Tok::Eof => "end of input".into(),
        }
    }
    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == kw)
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn ident(&mut self) -> R<String> {
        match self.peek().clone() {
            Tok::Ident(s) if type_name(&s).is_none() => {
                self.bump();
                Ok(s)
            }
            _ => self.err(format!("expected a name, found {}", self.describe())),
        }
    }
    fn uint_lit(&mut self) -> R<u32> {
        match *self.peek() {
            Tok::Int(v) | Tok::UInt(v) if v <= u32::MAX as u64 => {
                self.bump();
                Ok(v as u32)
            }
            _ => self.err("expected an integer"),
        }
    }
    fn ty(&mut self) -> R<TypeName> {
        while matches!(self.peek(), Tok::Ident(s) if IGNORED_QUALIFIERS.contains(&s.as_str())) {
            self.bump();
        }
        if let Tok::Ident(s) = self.peek() {
            if let Some(t) = type_name(s) {
                self.bump();
                return Ok(t);
            }
            if s.starts_with("mat") {
                return self.err("matrix types are not supported");
            }
        }
        self.err(format!("expected a type, found {}", self.describe()))
    }
    fn at_type(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Tok::Ident(s) if type_name(s).is_some())
    }

    fn layout(&mut self, l: &mut Layout) -> R<()> {
        self.expect("(")?;
        loop {
            let pos = self.pos();
            let name = match self.peek().clone() {
                Tok::Ident(s) => s,
                _ => return self.err("expected a layout qualifier"),
            };
            self.bump();
            let value = if self.eat("=") { Some(self.uint_lit()?) } else { None };
            let need = |v: Option<u32>| v.ok_or(CompileError { line: pos.line, col: pos.col, message: format!("'{name}' needs a value") });
            match name.as_str() {
                "location" => l.location = Some(need(value)?),
                "set" => l.set = Some(need(value)?),
                "binding" => l.binding = Some(need(value)?),
                "push_constant" => l.push_constant = true,
                "std140" => l.std140 = true,
                "std430" => l.std430 = true,
                _ => return Err(CompileError { line: pos.line, col: pos.col, message: format!("unsupported layout qualifier '{name}'") }),
            }
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")
    }

    fn item(&mut self) -> R<Option<Item>> {
        if self.eat(";") {
            return Ok(None);
        }
        if self.eat_kw("precision") {
            while !self.eat(";") {
                if self.peek() == &Tok::Eof {
                    return self.err("expected ';'");
                }
                self.bump();
            }
            return Ok(None);
        }
        let pos = self.pos();
        let mut layout = Layout::default();
        let mut storage = Storage::None;
        let mut interp = Interp::Smooth;
        let (mut readonly, mut is_const) = (false, false);
        loop {
            if self.eat_kw("layout") {
                self.layout(&mut layout)?;
                continue;
            }
            let Tok::Ident(s) = self.peek() else { break };
            match s.as_str() {
                "in" => storage = Storage::In,
                "out" => storage = Storage::Out,
                "uniform" => storage = Storage::Uniform,
                "buffer" => storage = Storage::Buffer,
                "const" => is_const = true,
                "flat" => interp = Interp::Flat,
                "noperspective" => interp = Interp::NoPerspective,
                "readonly" => readonly = true,
                "inout" => return self.err("'inout' globals are not supported"),
                s if IGNORED_QUALIFIERS.contains(&s) => {}
                _ => break,
            }
            self.bump();
        }
        if matches!(storage, Storage::Uniform | Storage::Buffer)
            && matches!(self.peek(), Tok::Ident(s) if type_name(s).is_none())
            && self.peek_at(1) == &Tok::Punct("{")
        {
            return self.block(pos, layout, storage, readonly).map(|b| Some(Item::Block(b)));
        }
        if storage == Storage::In && self.is(";") {
            return self.err("compute shaders are not supported");
        }
        let ty = self.ty()?;
        let name = self.ident()?;
        if self.is("(") {
            if storage != Storage::None || is_const {
                return self.err("functions cannot have storage qualifiers");
            }
            return self.function(pos, ty, name).map(|f| Some(Item::Func(f)));
        }
        if self.is("[") {
            return self.err("global arrays are only supported inside buffer blocks");
        }
        if is_const {
            if storage != Storage::None {
                return self.err("'const' cannot be combined with in/out/uniform");
            }
            self.expect("=")?;
            let value = self.expr()?;
            self.expect(";")?;
            return Ok(Some(Item::Const(ConstDecl { pos, ty, name, value })));
        }
        if self.is("=") {
            return self.err("only 'const' globals can have an initializer");
        }
        self.expect(";")?;
        if storage == Storage::None {
            return Err(CompileError { line: pos.line, col: pos.col, message: "global variables need 'in', 'out', 'uniform' or 'const'".into() });
        }
        Ok(Some(Item::Var(GlobalVar { pos, layout, storage, interp, ty, name })))
    }

    fn block(&mut self, pos: Pos, layout: Layout, storage: Storage, readonly: bool) -> R<BlockDecl> {
        let name = self.ident()?;
        self.expect("{")?;
        let mut members = Vec::new();
        while !self.eat("}") {
            while self.eat_kw("readonly") {}
            let mpos = self.pos();
            let ty = self.ty()?;
            let mname = self.ident()?;
            let array = if self.eat("[") {
                if self.eat("]") {
                    Some(None)
                } else {
                    let n = self.uint_lit()?;
                    self.expect("]")?;
                    Some(Some(n))
                }
            } else {
                None
            };
            self.expect(";")?;
            members.push(BlockMember { pos: mpos, ty, name: mname, array });
        }
        let instance = if matches!(self.peek(), Tok::Ident(_)) { Some(self.ident()?) } else { None };
        if self.is("[") {
            return self.err("arrays of blocks are not supported");
        }
        self.expect(";")?;
        Ok(BlockDecl { pos, layout, storage, readonly, name, members, instance })
    }

    fn function(&mut self, pos: Pos, ret: TypeName, name: String) -> R<FuncDef> {
        self.expect("(")?;
        let mut params = Vec::new();
        if self.is_kw("void") && self.peek_at(1) == &Tok::Punct(")") {
            self.bump();
        }
        if !self.is(")") {
            loop {
                let ppos = self.pos();
                while self.eat_kw("in") || self.eat_kw("const") {}
                if self.is_kw("out") || self.is_kw("inout") {
                    return self.err("'out' and 'inout' parameters are not supported");
                }
                let ty = self.ty()?;
                let pname = self.ident()?;
                if self.is("[") {
                    return self.err("array parameters are not supported");
                }
                params.push(Param { pos: ppos, ty, name: pname });
                if !self.eat(",") {
                    break;
                }
            }
        }
        self.expect(")")?;
        if self.is(";") {
            return self.err("function prototypes are not supported; define functions before use");
        }
        self.expect("{")?;
        let body = self.stmts_until_brace()?;
        Ok(FuncDef { pos, ret, name, params, body })
    }

    fn stmts_until_brace(&mut self) -> R<Vec<Stmt>> {
        let mut out = Vec::new();
        while !self.eat("}") {
            if self.peek() == &Tok::Eof {
                return self.err("expected '}'");
            }
            out.push(self.stmt()?);
        }
        Ok(out)
    }

    fn is_decl_start(&self) -> bool {
        if self.is_kw("const") {
            return true;
        }
        let mut n = 0;
        while matches!(self.peek_at(n), Tok::Ident(s) if IGNORED_QUALIFIERS.contains(&s.as_str())) {
            n += 1;
        }
        self.at_type(n) && matches!(self.peek_at(n + 1), Tok::Ident(_))
    }

    fn decl(&mut self) -> R<Stmt> {
        let pos = self.pos();
        let is_const = self.eat_kw("const");
        let ty = self.ty()?;
        let mut vars = Vec::new();
        loop {
            let name = self.ident()?;
            if self.is("[") {
                return self.err("local arrays are not supported");
            }
            let init = if self.eat("=") { Some(self.assign()?) } else { None };
            vars.push((name, init));
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        Ok(Stmt::Decl { pos, ty, is_const, vars })
    }

    fn stmt(&mut self) -> R<Stmt> {
        self.nested(Self::stmt_inner)
    }

    fn stmt_inner(&mut self) -> R<Stmt> {
        let pos = self.pos();
        if self.eat("{") {
            return Ok(Stmt::Block(self.stmts_until_brace()?));
        }
        if self.eat(";") {
            return Ok(Stmt::Empty);
        }
        if self.eat_kw("if") {
            self.expect("(")?;
            let cond = self.expr()?;
            self.expect(")")?;
            let then = Box::new(self.stmt()?);
            let els = if self.eat_kw("else") { Some(Box::new(self.stmt()?)) } else { None };
            return Ok(Stmt::If { cond, then, els });
        }
        if self.eat_kw("for") {
            self.expect("(")?;
            let init = if self.eat(";") {
                None
            } else if self.is_decl_start() {
                Some(Box::new(self.decl()?))
            } else {
                let e = self.expr()?;
                self.expect(";")?;
                Some(Box::new(Stmt::Expr(e)))
            };
            let cond = if self.is(";") { None } else { Some(self.expr()?) };
            self.expect(";")?;
            let step = if self.is(")") { None } else { Some(self.expr()?) };
            self.expect(")")?;
            let body = Box::new(self.stmt()?);
            return Ok(Stmt::For { init, cond, step, body });
        }
        if self.eat_kw("while") {
            self.expect("(")?;
            let cond = self.expr()?;
            self.expect(")")?;
            let body = Box::new(self.stmt()?);
            return Ok(Stmt::While { cond, body });
        }
        if self.is_kw("do") || self.is_kw("switch") {
            return self.err(format!("{} is not supported", self.describe()));
        }
        if self.eat_kw("return") {
            let e = if self.is(";") { None } else { Some(self.expr()?) };
            self.expect(";")?;
            return Ok(Stmt::Return(pos, e));
        }
        for (kw, which) in [("break", 0), ("continue", 1), ("discard", 2)] {
            if self.eat_kw(kw) {
                self.expect(";")?;
                return Ok(match which {
                    0 => Stmt::Break(pos),
                    1 => Stmt::Continue(pos),
                    _ => Stmt::Discard(pos),
                });
            }
        }
        if self.is_decl_start() {
            return self.decl();
        }
        if matches!(self.peek(), Tok::Ident(s) if s.starts_with("mat") && s[3..].starts_with(|c: char| c.is_ascii_digit())) {
            return self.err("matrix types are not supported");
        }
        let e = self.expr()?;
        self.expect(";")?;
        Ok(Stmt::Expr(e))
    }

    fn expr(&mut self) -> R<Expr> {
        let e = self.assign()?;
        if self.is(",") {
            return self.err("the comma operator is not supported");
        }
        Ok(e)
    }

    fn assign(&mut self) -> R<Expr> {
        self.nested(Self::assign_inner)
    }

    fn assign_inner(&mut self) -> R<Expr> {
        let lhs = self.ternary()?;
        let pos = self.pos();
        let op = match self.peek() {
            Tok::Punct("=") => None,
            Tok::Punct("+=") => Some(BinOp::Add),
            Tok::Punct("-=") => Some(BinOp::Sub),
            Tok::Punct("*=") => Some(BinOp::Mul),
            Tok::Punct("/=") => Some(BinOp::Div),
            Tok::Punct("%=") => Some(BinOp::Mod),
            Tok::Punct("&=") => Some(BinOp::BitAnd),
            Tok::Punct("|=") => Some(BinOp::BitOr),
            Tok::Punct("^=") => Some(BinOp::BitXor),
            Tok::Punct("<<=") => Some(BinOp::Shl),
            Tok::Punct(">>=") => Some(BinOp::Shr),
            _ => return Ok(lhs),
        };
        self.bump();
        let rhs = self.assign()?;
        Ok(Expr { pos, kind: ExprKind::Assign(op, Box::new(lhs), Box::new(rhs)) })
    }

    fn ternary(&mut self) -> R<Expr> {
        let c = self.binary(1)?;
        if self.is("?") {
            let pos = self.pos();
            self.bump();
            let a = self.assign()?;
            self.expect(":")?;
            let b = self.assign()?;
            return Ok(Expr { pos, kind: ExprKind::Ternary(Box::new(c), Box::new(a), Box::new(b)) });
        }
        Ok(c)
    }

    fn binop(&self) -> Option<(BinOp, u8)> {
        let Tok::Punct(p) = self.peek() else { return None };
        Some(match *p {
            "||" => (BinOp::Or, 1),
            "^^" => (BinOp::Xor, 2),
            "&&" => (BinOp::And, 3),
            "|" => (BinOp::BitOr, 4),
            "^" => (BinOp::BitXor, 5),
            "&" => (BinOp::BitAnd, 6),
            "==" => (BinOp::Eq, 7),
            "!=" => (BinOp::Ne, 7),
            "<" => (BinOp::Lt, 8),
            ">" => (BinOp::Gt, 8),
            "<=" => (BinOp::Le, 8),
            ">=" => (BinOp::Ge, 8),
            "<<" => (BinOp::Shl, 9),
            ">>" => (BinOp::Shr, 9),
            "+" => (BinOp::Add, 10),
            "-" => (BinOp::Sub, 10),
            "*" => (BinOp::Mul, 11),
            "/" => (BinOp::Div, 11),
            "%" => (BinOp::Mod, 11),
            _ => return None,
        })
    }

    fn binary(&mut self, min: u8) -> R<Expr> {
        let mut lhs = self.unary()?;
        let base = self.depth;
        while let Some((op, prec)) = self.binop() {
            if prec < min {
                break;
            }
            // Each operator in a chain puts the tree one level deeper (`a + b + c` is
            // `(a + b) + c`), and the passes after parsing recurse that deep.
            if self.depth >= MAX_NESTING {
                self.depth = base;
                return self.err("expression nested too deeply");
            }
            self.depth += 1;
            let pos = self.pos();
            self.bump();
            let rhs = match self.binary(prec + 1) {
                Ok(r) => r,
                Err(e) => {
                    self.depth = base;
                    return Err(e);
                }
            };
            lhs = Expr { pos, kind: ExprKind::Binary(op, Box::new(lhs), Box::new(rhs)) };
        }
        self.depth = base;
        Ok(lhs)
    }

    fn unary(&mut self) -> R<Expr> {
        self.nested(Self::unary_inner)
    }

    fn unary_inner(&mut self) -> R<Expr> {
        let pos = self.pos();
        let op = match self.peek() {
            Tok::Punct("-") => Some(UnOp::Neg),
            Tok::Punct("+") => Some(UnOp::Plus),
            Tok::Punct("!") => Some(UnOp::Not),
            Tok::Punct("~") => Some(UnOp::BitNot),
            Tok::Punct("++") | Tok::Punct("--") => {
                let delta = if self.is("++") { 1 } else { -1 };
                self.bump();
                let target = Box::new(self.unary()?);
                return Ok(Expr { pos, kind: ExprKind::IncDec { pre: true, delta, target } });
            }
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let e = self.unary()?;
            return Ok(Expr { pos, kind: ExprKind::Unary(op, Box::new(e)) });
        }
        self.postfix()
    }

    fn args(&mut self) -> R<Vec<Expr>> {
        self.expect("(")?;
        let mut args = Vec::new();
        if self.is_kw("void") && self.peek_at(1) == &Tok::Punct(")") {
            self.bump();
        }
        if !self.eat(")") {
            loop {
                args.push(self.assign()?);
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        Ok(args)
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            let pos = self.pos();
            if self.eat("[") {
                let idx = self.expr()?;
                self.expect("]")?;
                e = Expr { pos, kind: ExprKind::Index(Box::new(e), Box::new(idx)) };
            } else if self.eat(".") {
                let Tok::Ident(name) = self.peek().clone() else { return self.err("expected a field name") };
                self.bump();
                e = Expr { pos, kind: ExprKind::Field(Box::new(e), name) };
            } else if self.is("++") || self.is("--") {
                let delta = if self.is("++") { 1 } else { -1 };
                self.bump();
                e = Expr { pos, kind: ExprKind::IncDec { pre: false, delta, target: Box::new(e) } };
            } else {
                return Ok(e);
            }
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let pos = self.pos();
        let kind = match self.peek().clone() {
            Tok::Int(v) => {
                self.bump();
                ExprKind::Int(v)
            }
            Tok::UInt(v) => {
                self.bump();
                ExprKind::UInt(v)
            }
            Tok::Float(v) => {
                self.bump();
                ExprKind::Float(v)
            }
            Tok::Punct("(") => {
                self.bump();
                let e = self.expr()?;
                self.expect(")")?;
                return Ok(e);
            }
            Tok::Ident(s) => {
                if s == "true" || s == "false" {
                    self.bump();
                    ExprKind::Bool(s == "true")
                } else if let Some(t) = type_name(&s) {
                    self.bump();
                    if !self.is("(") {
                        return self.err(format!("expected '(' after type '{s}'"));
                    }
                    ExprKind::Construct(t, self.args()?)
                } else {
                    self.bump();
                    if self.is("(") { ExprKind::Call(s, self.args()?) } else { ExprKind::Ident(s) }
                }
            }
            _ => return self.err(format!("expected an expression, found {}", self.describe())),
        };
        Ok(Expr { pos, kind })
    }
}
