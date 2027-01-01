//! The parser: tokens to an AST.
//!
//! Recursive descent with precedence climbing for binary operators. Arrow functions
//! are recognised by trying to read an arrow head and backing up if it is not one.
//! Destructuring assignment (`[a, b] = c`) is parsed as an expression and converted.
//!
//! Early errors that need scope information (duplicate `let`, undeclared exports)
//! belong to the compiler stage and are not reported here.

use crate::ast::*;
use crate::lexer::{LexError, LexState, Lexer};
use crate::span::Span;
use crate::token::{Punct, Token, TokenKind};

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub span: Span,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SyntaxError: {} (line {})", self.message, self.span.line)
    }
}

impl std::error::Error for ParseError {}

impl From<LexError> for ParseError {
    fn from(e: LexError) -> Self {
        Self {
            message: e.message,
            span: e.span,
        }
    }
}

type PResult<T> = Result<T, ParseError>;

/// Parses classic script code.
pub fn parse_script(src: &str) -> PResult<Program> {
    Parser::new(src, false)?.parse_program()
}

/// Parses classic script code that is known to be valid (the engine's own built-in
/// scripts), leaving the bodies of plain functions that are not called at once unparsed:
/// they are compiled lazily from the source anyway, which parses them then. Early errors
/// inside such a body are found only when it is compiled, so this is not for page code.
pub fn parse_script_skipping(src: &str) -> PResult<Program> {
    let mut p = Parser::new(src, false)?;
    p.skip_bodies = true;
    p.parse_program()
}

/// Parses `eval` code, inheriting strict mode and `new.target` / `super.prop` permissions.
pub fn parse_eval(src: &str, strict: bool, allow_new_target: bool, allow_super_prop: bool, in_class_field: bool) -> PResult<Program> {
    parse_eval_in(src, strict, allow_new_target, allow_super_prop, false, in_class_field)
}

/// [`parse_eval`] for an eval inside a derived class constructor (or an arrow in one),
/// where `super()` is allowed (§19.2.1.1).
pub fn parse_eval_in(src: &str, strict: bool, allow_new_target: bool, allow_super_prop: bool, allow_super_call: bool, in_class_field: bool) -> PResult<Program> {
    let mut p = Parser::new(src, false)?;
    p.ctx.in_class_field = in_class_field;
    p.ctx.allow_super_call = allow_super_call;
    p.ctx.strict = strict;
    p.ctx.allow_new_target = allow_new_target;
    p.ctx.allow_super_prop = allow_super_prop;
    p.parse_program()
}

/// Parses again the plain function (`function name(...) {...}`, not async, a generator,
/// a method or an arrow) whose `function` keyword starts at `at` in `src`, for a function
/// compiled lazily: the whole source was parsed (and its early errors reported) already.
/// `strict` is the enclosing code's strictness.
pub fn parse_function_at(src: &str, at: Span, module: bool, strict: bool, is_decl: bool, unnamed_decl: bool) -> PResult<Function> {
    let mut p = Parser::new(src, module)?;
    p.lexer.seek_to(at);
    p.peeked = None;
    p.tok = p.lexer.next_token()?;
    p.ctx.strict = strict || module;
    // In a big script the functions nested in this one are read lazily too, as the script
    // itself was (see `vm::LAZY_PARSE_MIN_BYTES`); this one's own body is parsed in full.
    if !module && src.len() >= crate::vm::LAZY_PARSE_MIN_BYTES {
        p.skip_bodies = true;
        p.no_skip_next = true;
    }
    p.function(false, is_decl, unnamed_decl)
}

/// Parses module code (always strict; `import`/`export` and top-level `await` allowed).
pub fn parse_module(src: &str) -> PResult<Program> {
    Parser::new(src, true)?.parse_program()
}

/// Reserved words (always), as a `match` so the check is a length switch and one compare.
fn is_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "break" | "case" | "catch" | "class" | "const" | "continue" | "debugger" | "default" | "delete" | "do"
            | "else" | "enum" | "export" | "extends" | "false" | "finally" | "for" | "function" | "if"
            | "import" | "in" | "instanceof" | "new" | "null" | "return" | "super" | "switch" | "this"
            | "throw" | "true" | "try" | "typeof" | "var" | "void" | "while" | "with"
    )
}

/// Words reserved only in strict mode code.
fn is_strict_reserved_word(name: &str) -> bool {
    matches!(
        name,
        "implements" | "interface" | "let" | "package" | "private" | "protected" | "public" | "static" | "yield"
    )
}

#[derive(Clone, Copy)]
struct Ctx {
    strict: bool,
    in_function: bool,
    yield_kw: bool,
    await_kw: bool,
    in_class_field: bool,
    allow_super_call: bool,
    allow_super_prop: bool,
    allow_new_target: bool,
    /// Inside a class static block (arrows included, functions not): `await` is reserved.
    in_static_block: bool,
}

#[derive(Clone)]
struct Labels {
    /// The enclosing labels: name, whether it labels a loop, and whether its body is
    /// itself a labelled statement (a label set such as `a: b: for`, where `a` labels
    /// the loop too).
    names: Vec<(String, bool, bool)>,
    iteration_depth: u32,
    switch_depth: u32,
}

pub struct Parser<'a> {
    lexer: Lexer<'a>,
    tok: Token,
    prev_end: u32,
    module: bool,
    ctx: Ctx,
    labels: Labels,
    /// Statements of the lists being parsed, innermost last: a block or function body
    /// collects into this shared stack and takes its own run out in one exact-size
    /// allocation at the end, instead of growing a fresh Vec step by step.
    stmt_scratch: Vec<Stmt>,
    /// Leave the bodies of plain functions unparsed (`parse_script_skipping`).
    skip_bodies: bool,
    /// With `skip_bodies`: the token before the current one was `(` or `!`, so a function
    /// expression here is probably called at once (an IIFE) and is parsed in full.
    prev_open: bool,
    /// With `skip_bodies`: the next `function_rest` parses its body in full.
    no_skip: bool,
    /// With `skip_bodies`: the next `function` parses its body in full (the function that
    /// `parse_function_at` was asked for, whose nested functions may still be skipped).
    no_skip_next: bool,
    /// The token after `tok`, lexed once and reused: (lexer state before it, token, state after).
    peeked: Option<(usize, Token, LexState)>,
    /// A primary expression already parsed by the arrow cover grammar, consumed by
    /// the next call to `lhs_expression`.
    pending_primary: Option<Expr>,
    /// Bounds recursion so hostile nesting is a SyntaxError, not a process abort.
    stack: crate::stack::StackGuard,
    /// Set just before parsing the body of an `if`, loop or `with`, where a labelled
    /// function is an early error; `statement` takes it on entry.
    sub_stmt: bool,
    /// Start offsets of array literals with a comma after a spread element (`[...x,]`),
    /// which cannot become a destructuring pattern.
    spread_trailing_comma: Vec<u32>,
}

struct Checkpoint {
    lex: LexState,
    tok: Token,
    prev_end: u32,
}

impl<'a> Parser<'a> {
    pub fn new(src: &'a str, module: bool) -> PResult<Self> {
        let mut lexer = Lexer::new(src);
        lexer.set_module(module);
        let tok = lexer.next_token()?;
        Ok(Self {
            lexer,
            tok,
            prev_end: 0,
            module,
            ctx: Ctx {
                strict: module,
                in_function: false,
                yield_kw: false,
                await_kw: module,
                in_class_field: false,
                allow_super_call: false,
                allow_super_prop: false,
                allow_new_target: false,
                in_static_block: false,
            },
            labels: Labels {
                names: Vec::new(),
                iteration_depth: 0,
                switch_depth: 0,
            },
            stmt_scratch: Vec::new(),
            skip_bodies: false,
            prev_open: false,
            no_skip: false,
            no_skip_next: false,
            peeked: None,
            pending_primary: None,
            sub_stmt: false,
            spread_trailing_comma: Vec::new(),
            stack: crate::stack::StackGuard::new(),
        })
    }

    // -----------------------------------------------------------------------
    // Token helpers

    fn advance(&mut self) -> PResult<Token> {
        let next = match self.peeked.take() {
            Some((at, tok, after)) if at == self.lexer.pos() => {
                self.lexer.restore(after);
                tok
            }
            _ => self.lexer.next_token()?,
        };
        self.prev_end = self.tok.span.end;
        if self.skip_bodies {
            self.prev_open = matches!(self.tok.kind, TokenKind::Punct(Punct::LParen | Punct::Bang));
        }
        Ok(std::mem::replace(&mut self.tok, next))
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            lex: self.lexer.state(),
            tok: self.tok.clone(),
            prev_end: self.prev_end,
        }
    }

    fn rewind(&mut self, cp: Checkpoint) {
        self.lexer.restore(cp.lex);
        self.tok = cp.tok;
        self.prev_end = cp.prev_end;
    }

    /// The token after the current one, without consuming anything.
    fn peek(&mut self) -> PResult<Token> {
        let at = self.lexer.pos();
        if let Some((p, tok, _)) = &self.peeked
            && *p == at
        {
            return Ok(tok.clone());
        }
        let state = self.lexer.state();
        let t = self.lexer.next_token()?;
        let after = self.lexer.state();
        self.lexer.restore(state);
        self.peeked = Some((at, t.clone(), after));
        Ok(t)
    }

    fn is(&self, p: Punct) -> bool {
        self.tok.is_punct(p)
    }

    fn is_word(&self, w: &str) -> bool {
        self.tok.is_word(w)
    }

    fn eat(&mut self, p: Punct) -> PResult<bool> {
        if self.is(p) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn eat_word(&mut self, w: &str) -> PResult<bool> {
        if self.is_word(w) {
            self.advance()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn expect(&mut self, p: Punct) -> PResult<Token> {
        if self.is(p) {
            self.advance()
        } else {
            Err(self.unexpected(&format!("expected '{}'", p.as_str())))
        }
    }

    fn expect_word(&mut self, w: &str) -> PResult<()> {
        if self.eat_word(w)? {
            Ok(())
        } else {
            Err(self.unexpected(&format!("expected '{w}'")))
        }
    }

    /// Fails once nesting has used up this parse's stack budget.
    #[inline]
    fn guard(&self) -> PResult<()> {
        if self.stack.exceeded() {
            return Err(self.err(self.tok.span, crate::stack::STACK_EXCEEDED));
        }
        Ok(())
    }

    fn err(&self, span: Span, msg: impl Into<String>) -> ParseError {
        ParseError {
            message: msg.into(),
            span,
        }
    }

    fn unexpected(&self, what: &str) -> ParseError {
        let found = match &self.tok.kind {
            TokenKind::Eof => "end of input".to_string(),
            TokenKind::Punct(p) => format!("'{}'", p.as_str()),
            TokenKind::Ident { name, .. } => format!("'{}'", name.as_str()),
            TokenKind::Str { .. } => "string".into(),
            TokenKind::Number(_) | TokenKind::BigInt(_) => "number".into(),
            TokenKind::Template { .. } => "template".into(),
            TokenKind::RegExp(_) => "regular expression".into(),
            TokenKind::PrivateName(n) => format!("'#{n}'"),
        };
        self.err(self.tok.span, format!("{what}, found {found}"))
    }

    fn span_from(&self, start: Span) -> Span {
        Span {
            start: start.start,
            end: self.prev_end.max(start.start),
            line: start.line,
            col: start.col,
        }
    }

    /// Automatic semicolon insertion.
    fn semicolon(&mut self) -> PResult<()> {
        if self.eat(Punct::Semicolon)? {
            return Ok(());
        }
        if self.is(Punct::RBrace) || matches!(self.tok.kind, TokenKind::Eof) || self.tok.newline_before {
            return Ok(());
        }
        Err(self.unexpected("expected ';'"))
    }

    fn with_ctx<T>(&mut self, ctx: Ctx, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        let saved = self.ctx;
        self.ctx = ctx;
        let r = f(self);
        self.ctx = saved;
        r
    }

    // -----------------------------------------------------------------------
    // Identifiers

    fn is_reserved(&self, name: &str) -> bool {
        is_reserved_word(name)
            || (self.ctx.strict && is_strict_reserved_word(name))
            || (name == "yield" && self.ctx.yield_kw)
            || (name == "await" && (self.ctx.await_kw || self.module || self.ctx.in_static_block))
    }

    /// Whether the current token can start an identifier reference or binding.
    fn at_identifier(&self) -> bool {
        match &self.tok.kind {
            TokenKind::Ident { name, .. } => !self.is_reserved(name),
            _ => false,
        }
    }

    fn binding_identifier(&mut self) -> PResult<(Name, Span)> {
        let span = self.tok.span;
        let TokenKind::Ident { name, .. } = &self.tok.kind else {
            return Err(self.unexpected("expected identifier"));
        };
        self.check_binding_name(name, span)?;
        match self.advance()?.kind {
            TokenKind::Ident { name, .. } => Ok((name, span)),
            _ => Err(self.err(span, "expected identifier")),
        }
    }

    fn check_binding_name(&self, name: &str, span: Span) -> PResult<()> {
        if self.is_reserved(name) {
            return Err(self.err(span, format!("unexpected reserved word '{name}'")));
        }
        if self.ctx.strict && (name == "eval" || name == "arguments") {
            return Err(self.err(span, format!("cannot bind '{name}' in strict mode")));
        }
        Ok(())
    }

    /// Any identifier name, including reserved words (property names, labels after `.`).
    fn identifier_name(&mut self) -> PResult<Name> {
        match &self.tok.kind {
            TokenKind::Ident { .. } => match self.advance()?.kind {
                TokenKind::Ident { name, .. } => Ok(name),
                _ => Err(self.unexpected("expected property name")),
            },
            _ => Err(self.unexpected("expected property name")),
        }
    }

    // -----------------------------------------------------------------------
    // Program

    pub fn parse_program(&mut self) -> PResult<Program> {
        let start = self.tok.span;
        let mut body = Vec::new();
        self.directive_prologue(&mut body)?;
        while !matches!(self.tok.kind, TokenKind::Eof) {
            let item = if self.module && self.at_module_declaration()? {
                if self.is_word("import") { self.import_decl()? } else { self.export_decl()? }
            } else {
                self.statement_list_item()?
            };
            body.push(item);
        }
        self.check_top_level_decls(&body, &[], start)?;
        if self.module {
            self.check_module_exports(&body)?;
        }
        if let Some(Stmt::Var(d)) = body.iter().find(|s| is_using_decl(s)) {
            if !self.module {
                return Err(self.err(d.span, "'using' declarations are not allowed at the top level of a script"));
            }
            if body.iter().any(|s| matches!(s, Stmt::Export(_))) {
                body = lower_using_module(body);
            } else {
                // Imports stay at the top; everything else becomes the disposal scope.
                let (imports, rest): (Vec<Stmt>, Vec<Stmt>) = body.into_iter().partition(|s| matches!(s, Stmt::Import(_)));
                body = imports;
                body.extend(lower_using_scope(rest));
            }
        }
        Ok(Program {
            body,
            module: self.module,
            strict: self.ctx.strict,
            span: self.span_from(start),
        })
    }

    /// Reads leading string-literal statements; `"use strict"` turns on strict mode.
    /// Returns whether one of them was `"use strict"`.
    fn directive_prologue(&mut self, body: &mut Vec<Stmt>) -> PResult<bool> {
        let mut use_strict = false;
        let mut octal_before: Option<Span> = None;
        while let TokenKind::Str { legacy_octal, value } = &self.tok.kind {
            let legacy_octal = *legacy_octal;
            let cooked = value.to_string();
            let tok_span = self.tok.span;
            let raw = &self.lexer.source()[tok_span.start as usize + 1..tok_span.end as usize - 1];
            let raw = raw.to_string();
            // A directive must be the whole statement: `"a" + b;` is an expression.
            let cp = self.checkpoint();
            self.advance()?;
            let ends = self.is(Punct::Semicolon)
                || self.is(Punct::RBrace)
                || matches!(self.tok.kind, TokenKind::Eof)
                || (self.tok.newline_before
                    // After a line break the statement goes on only through a binary or
                    // postfix-free continuation (`in`, `instanceof`, an operator, a call,
                    // a member access or a template); otherwise ASI ends it here.
                    && !matches!(&self.tok.kind, TokenKind::Punct(p) if !matches!(p,
                        Punct::LBrace | Punct::PlusPlus | Punct::MinusMinus | Punct::Bang | Punct::Tilde
                        | Punct::Ellipsis | Punct::At))
                    && !self.is_word("in")
                    && !self.is_word("instanceof")
                    && !matches!(self.tok.kind, TokenKind::Template { .. }));
            if !ends {
                self.rewind(cp);
                break;
            }
            self.semicolon()?;
            if legacy_octal && octal_before.is_none() {
                octal_before = Some(tok_span);
            }
            if raw == "use strict" {
                use_strict = true;
                self.ctx.strict = true;
                if let Some(s) = octal_before {
                    return Err(self.err(s, "octal escape before \"use strict\""));
                }
            } else if legacy_octal && self.ctx.strict {
                return Err(self.err(tok_span, "octal escapes are not allowed in strict mode"));
            }
            body.push(Stmt::Directive(raw, cooked, self.span_from(tok_span)));
        }
        Ok(use_strict)
    }

    // -----------------------------------------------------------------------
    // Statements

    fn statement_list_item(&mut self) -> PResult<Stmt> {
        self.guard()?;
        if self.is_word("function") {
            return Ok(Stmt::Function(Box::new(self.function(false, true, false)?)));
        }
        if self.is_word("async") && !self.tok_has_escape() {
            let next = self.peek()?;
            if next.is_word("function") && !next.newline_before {
                let start = self.tok.span;
                self.advance()?;
                let mut f = self.function(true, true, false)?;
                f.span = self.span_from(start);
                return Ok(Stmt::Function(Box::new(f)));
            }
        }
        if self.is_word("class") {
            return Ok(Stmt::Class(Box::new(self.class(true)?)));
        }
        if self.is_word("const") {
            let d = self.var_decl(VarKind::Const, false)?;
            self.semicolon()?;
            return Ok(Stmt::Var(d));
        }
        if self.at_let_declaration()? {
            let d = self.var_decl(VarKind::Let, false)?;
            self.semicolon()?;
            return Ok(Stmt::Var(d));
        }
        if self.at_using_declaration()? {
            let d = self.var_decl(VarKind::Using, false)?;
            self.semicolon()?;
            return Ok(Stmt::Var(d));
        }
        if self.at_await_using_declaration(false)? {
            let start = self.tok.span;
            self.advance()?;
            let mut d = self.var_decl(VarKind::AwaitUsing, false)?;
            d.span = self.span_from(start);
            self.semicolon()?;
            return Ok(Stmt::Var(d));
        }
        if self.module && self.at_module_declaration()? {
            // ModuleItem only: an ImportDeclaration or ExportDeclaration anywhere but the
            // top level of a module is a syntax error (§16.2).
            let what = if self.is_word("import") { "import" } else { "export" };
            return Err(self.err(self.tok.span, format!("'{what}' declarations may only appear at the top level of a module")));
        }
        self.statement()
    }

    /// At an `import` declaration (not `import(` or `import.meta`) or an `export`.
    fn at_module_declaration(&mut self) -> PResult<bool> {
        if self.tok_has_escape() {
            return Ok(false);
        }
        if self.is_word("export") {
            return Ok(true);
        }
        if self.is_word("import") {
            let next = self.peek()?;
            return Ok(!next.is_punct(Punct::LParen) && !next.is_punct(Punct::Dot));
        }
        Ok(false)
    }

    fn tok_has_escape(&self) -> bool {
        matches!(self.tok.kind, TokenKind::Ident { escaped: true, .. })
    }

    fn at_let_declaration(&mut self) -> PResult<bool> {
        if !self.is_word("let") {
            return Ok(false);
        }
        let next = self.peek()?;
        Ok(match &next.kind {
            TokenKind::Punct(Punct::LBracket | Punct::LBrace) => true,
            TokenKind::Ident { name, .. } => {
                // `let in` / `let instanceof` is an expression with `let` as an
                // identifier (`for (let in o)`): neither word can be a binding name.
                !(name == "in" || name == "instanceof")
                    && (!next.newline_before
                        || !is_reserved_word(name)
                        || name == "yield"
                        || name == "await")
            }
            _ => false,
        })
    }

    fn at_using_declaration(&mut self) -> PResult<bool> {
        if !self.is_word("using") {
            return Ok(false);
        }
        let next = self.peek()?;
        Ok(!next.newline_before
            && matches!(&next.kind, TokenKind::Ident { name, .. } if name != "in" && name != "of" && name != "instanceof"))
    }

    /// `await using x` ahead: `await` in a context where it is a keyword, then `using`
    /// and a binding name, with no line break between the three.
    fn at_await_using_declaration(&mut self, in_for_head: bool) -> PResult<bool> {
        if !self.is_word("await") || !self.ctx.await_kw || self.tok_has_escape() {
            return Ok(false);
        }
        let next = self.peek()?;
        if !next.is_word("using") || next.newline_before || matches!(next.kind, TokenKind::Ident { escaped: true, .. }) {
            return Ok(false);
        }
        let cp = self.checkpoint();
        self.advance()?;
        self.advance()?;
        let third = self.tok.clone();
        self.rewind(cp);
        Ok(!third.newline_before
            && matches!(&third.kind, TokenKind::Ident { name, .. }
                if name != "in" && name != "instanceof" && (!in_for_head || name != "of" || self.ctx.await_kw)))
    }

    /// `using of =` ahead, with no line break after `using`.
    fn at_using_of_initializer(&mut self) -> PResult<bool> {
        let next = self.peek()?;
        if !next.is_word("of") || next.newline_before {
            return Ok(false);
        }
        let cp = self.checkpoint();
        self.advance()?;
        self.advance()?;
        let third = self.tok.is_punct(Punct::Eq);
        self.rewind(cp);
        Ok(third)
    }

    fn statement(&mut self) -> PResult<Stmt> {
        self.guard()?;
        let sub = std::mem::take(&mut self.sub_stmt);
        let start = self.tok.span;
        match &self.tok.kind {
            TokenKind::Punct(Punct::LBrace) => {
                let body = self.block()?;
                Ok(Stmt::Block(body, self.span_from(start)))
            }
            TokenKind::Punct(Punct::Semicolon) => {
                self.advance()?;
                Ok(Stmt::Empty(start))
            }
            TokenKind::Ident { name, escaped: false } => {
                // A statement keyword, as a `'static` str so the token can be consumed.
                const KEYWORDS: [&str; 16] = [
                    "var", "if", "for", "while", "do", "continue", "break", "return", "with", "switch", "throw", "try",
                    "debugger", "function", "class", "",
                ];
                let name: &'static str = KEYWORDS.iter().copied().find(|k| *k == name.as_str()).unwrap_or("");
                match name {
                    "var" => {
                        let d = self.var_decl(VarKind::Var, false)?;
                        self.semicolon()?;
                        Ok(Stmt::Var(d))
                    }
                    "if" => self.if_stmt(),
                    "for" => self.for_stmt(),
                    "while" => {
                        self.advance()?;
                        self.expect(Punct::LParen)?;
                        let test = self.expression(false)?;
                        self.expect(Punct::RParen)?;
                        let body = self.loop_body()?;
                        Ok(Stmt::While {
                            test: Box::new(test),
                            body: Box::new(body),
                            span: self.span_from(start),
                        })
                    }
                    "do" => {
                        self.advance()?;
                        let body = self.loop_body()?;
                        self.expect_word("while")?;
                        self.expect(Punct::LParen)?;
                        let test = self.expression(false)?;
                        self.expect(Punct::RParen)?;
                        // After `do ... while (x)` a semicolon is always optional.
                        self.eat(Punct::Semicolon)?;
                        Ok(Stmt::DoWhile {
                            body: Box::new(body),
                            test: Box::new(test),
                            span: self.span_from(start),
                        })
                    }
                    "continue" | "break" => self.break_continue(name == "break"),
                    "return" => {
                        if !self.ctx.in_function {
                            return Err(self.err(start, "'return' outside of a function"));
                        }
                        self.advance()?;
                        let arg = if self.is(Punct::Semicolon)
                            || self.is(Punct::RBrace)
                            || matches!(self.tok.kind, TokenKind::Eof)
                            || self.tok.newline_before
                        {
                            None
                        } else {
                            Some(Box::new(self.expression(false)?))
                        };
                        self.semicolon()?;
                        Ok(Stmt::Return(arg, self.span_from(start)))
                    }
                    "with" => {
                        if self.ctx.strict {
                            return Err(self.err(start, "'with' is not allowed in strict mode"));
                        }
                        self.advance()?;
                        self.expect(Punct::LParen)?;
                        let object = self.expression(false)?;
                        self.expect(Punct::RParen)?;
                        self.sub_stmt = true;
                        let body = self.statement()?;
                        Ok(Stmt::With {
                            object: Box::new(object),
                            body: Box::new(body),
                            span: self.span_from(start),
                        })
                    }
                    "switch" => self.switch_stmt(),
                    "throw" => {
                        self.advance()?;
                        if self.tok.newline_before {
                            return Err(self.err(self.tok.span, "line break after 'throw'"));
                        }
                        let arg = self.expression(false)?;
                        self.semicolon()?;
                        Ok(Stmt::Throw(Box::new(arg), self.span_from(start)))
                    }
                    "try" => self.try_stmt(),
                    "debugger" => {
                        self.advance()?;
                        self.semicolon()?;
                        Ok(Stmt::Debugger(self.span_from(start)))
                    }
                    "function" => {
                        // Annex B allows a function declaration as an if-body in sloppy code;
                        // anywhere else here it is an error.
                        Err(self.err(start, "function declarations are not allowed here"))
                    }
                    "class" => Err(self.err(start, "class declarations are not allowed here")),
                    _ => self.expression_or_labeled(sub),
                }
            }
            _ => self.expression_or_labeled(sub),
        }
    }

    /// Parses statement list items up to (not including) the closing `}`, through
    /// `stmt_scratch`. On an error the partial run is dropped, so a parse that backtracks
    /// (an arrow function guess) leaves the stack as it found it.
    fn statements_until_rbrace(&mut self) -> PResult<Vec<Stmt>> {
        let mark = self.stmt_scratch.len();
        let r = (|| {
            while !self.is(Punct::RBrace) {
                if matches!(self.tok.kind, TokenKind::Eof) {
                    return Err(self.unexpected("expected '}'"));
                }
                let s = self.statement_list_item()?;
                self.stmt_scratch.push(s);
            }
            Ok(())
        })();
        match r {
            Ok(()) => Ok(self.stmt_scratch.drain(mark..).collect()),
            Err(e) => {
                self.stmt_scratch.truncate(mark);
                Err(e)
            }
        }
    }

    /// Reads the tokens of a function body up to its closing `}` without parsing them,
    /// and returns the identifiers it mentions; the current token is then that `}`.
    /// Returns `None` (the caller rewinds and parses) for a body that needs its syntax
    /// tree: one that mentions `eval`, `with` or a `#private` name, since the compiler
    /// treats those functions specially.
    fn skip_function_body(&mut self) -> PResult<Option<Vec<Name>>> {
        // Open braces: true for a template literal's `${`, false for a block or literal.
        let mut open: Vec<bool> = Vec::new();
        let mut names: Vec<Name> = Vec::new();
        // Whether a `/` here starts a regular expression rather than dividing.
        let mut regex_ok = true;
        // Open parentheses: true when the `(` follows `if`, `while`, `for` or `with`, so
        // that a `/` after its `)` starts a regular expression (`if (x) /re/.test(s)`).
        let mut parens: Vec<bool> = Vec::new();
        let mut after_cond_kw = false;
        loop {
            let was_cond_kw = std::mem::take(&mut after_cond_kw);
            match &self.tok.kind {
                TokenKind::Eof => return Ok(None),
                TokenKind::PrivateName(_) => return Ok(None),
                TokenKind::Punct(Punct::RBrace) => match open.pop() {
                    None => return Ok(Some(names)),
                    Some(true) => {
                        let brace = self.tok.clone();
                        self.tok = self.lexer.rescan_template_continuation(&brace)?;
                        if matches!(self.tok.kind, TokenKind::Template { tail: false, .. }) {
                            open.push(true);
                            regex_ok = true;
                        } else {
                            regex_ok = false;
                        }
                        self.advance()?;
                        continue;
                    }
                    Some(false) => regex_ok = false,
                },
                TokenKind::Punct(Punct::LBrace) => {
                    open.push(false);
                    regex_ok = true;
                }
                TokenKind::Punct(p @ (Punct::Slash | Punct::SlashEq)) if regex_ok => {
                    let _ = p;
                    let slash = self.tok.clone();
                    self.tok = self.lexer.rescan_regex(&slash)?;
                    regex_ok = false;
                }
                TokenKind::Punct(Punct::LParen) => {
                    parens.push(was_cond_kw);
                    regex_ok = true;
                }
                TokenKind::Punct(Punct::RParen) => regex_ok = parens.pop().unwrap_or(false),
                TokenKind::Punct(p) => regex_ok = !matches!(p, Punct::RBracket | Punct::PlusPlus | Punct::MinusMinus),
                TokenKind::Template { tail, .. } => {
                    if !*tail {
                        open.push(true);
                        regex_ok = true;
                    } else {
                        regex_ok = false;
                    }
                }
                TokenKind::Ident { name, .. } => {
                    if name == "eval" || name == "with" {
                        return Ok(None);
                    }
                    regex_ok = matches!(
                        name.as_str(),
                        "return" | "typeof" | "instanceof" | "in" | "of" | "new" | "delete" | "void" | "throw" | "case" | "do" | "else" | "yield" | "await"
                    );
                    after_cond_kw = matches!(name.as_str(), "if" | "while" | "for" | "with");
                    names.push(name.clone());
                }
                _ => regex_ok = false,
            }
            self.advance()?;
        }
    }

    fn block(&mut self) -> PResult<Vec<Stmt>> {
        self.expect(Punct::LBrace)?;
        let body = self.statements_until_rbrace()?;
        self.advance()?;
        self.check_block_decls(&body)?;
        Ok(lower_using_scope(body))
    }

    fn loop_body(&mut self) -> PResult<Stmt> {
        self.labels.iteration_depth += 1;
        self.sub_stmt = true;
        let r = self.statement();
        self.labels.iteration_depth -= 1;
        r
    }

    fn if_stmt(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        self.expect(Punct::LParen)?;
        let test = self.expression(false)?;
        self.expect(Punct::RParen)?;
        let cons = self.if_body()?;
        let alt = if self.eat_word("else")? {
            Some(Box::new(self.if_body()?))
        } else {
            None
        };
        Ok(Stmt::If {
            test: Box::new(test),
            cons: Box::new(cons),
            alt,
            span: self.span_from(start),
        })
    }

    /// Annex B: `if (x) function f() {}` in sloppy code.
    fn if_body(&mut self) -> PResult<Stmt> {
        if !self.ctx.strict && self.is_word("function") {
            if self.peek()?.is_punct(Punct::Star) {
                return Err(self.err(self.tok.span, "generator declarations are not allowed here"));
            }
            return Ok(Stmt::Function(Box::new(self.function(false, true, false)?)));
        }
        self.sub_stmt = true;
        self.statement()
    }

    fn break_continue(&mut self, is_break: bool) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        let label = if !self.tok.newline_before
            && let TokenKind::Ident { name, .. } = &self.tok.kind
            && !is_reserved_word(name)
        {
            let name = name.clone();
            self.advance()?;
            match self.labels.names.iter().rev().find(|(l, _, _)| *l == name) {
                None => return Err(self.err(start, format!("undefined label '{}'", name.as_str()))),
                Some((_, is_loop, _)) if !is_break && !*is_loop => {
                    return Err(self.err(start, format!("'{}' does not label a loop", name.as_str())));
                }
                _ => {}
            }
            Some(name)
        } else {
            None
        };
        if label.is_none() {
            if is_break && self.labels.iteration_depth == 0 && self.labels.switch_depth == 0 {
                return Err(self.err(start, "'break' outside of a loop or switch"));
            }
            if !is_break && self.labels.iteration_depth == 0 {
                return Err(self.err(start, "'continue' outside of a loop"));
            }
        }
        self.semicolon()?;
        let span = self.span_from(start);
        Ok(if is_break {
            Stmt::Break(label.map(String::from), span)
        } else {
            Stmt::Continue(label.map(String::from), span)
        })
    }

    fn switch_stmt(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        self.expect(Punct::LParen)?;
        let discriminant = self.expression(false)?;
        self.expect(Punct::RParen)?;
        self.expect(Punct::LBrace)?;
        self.labels.switch_depth += 1;
        let mut cases = Vec::new();
        let mut seen_default = false;
        while !self.eat(Punct::RBrace)? {
            let cstart = self.tok.span;
            let test = if self.eat_word("case")? {
                Some(Box::new(self.expression(false)?))
            } else {
                self.expect_word("default")?;
                if seen_default {
                    return Err(self.err(cstart, "more than one 'default' clause"));
                }
                seen_default = true;
                None
            };
            self.expect(Punct::Colon)?;
            let mut body = Vec::new();
            while !self.is(Punct::RBrace) && !self.is_word("case") && !self.is_word("default") {
                if matches!(self.tok.kind, TokenKind::Eof) {
                    return Err(self.unexpected("expected '}'"));
                }
                body.push(self.statement_list_item()?);
            }
            cases.push(SwitchCase {
                test,
                body,
                span: self.span_from(cstart),
            });
        }
        self.labels.switch_depth -= 1;
        if let Some(Stmt::Var(d)) = cases.iter().flat_map(|c| c.body.iter()).find(|s| is_using_decl(s)) {
            return Err(self.err(d.span, "'using' declarations are not allowed directly in a case clause"));
        }
        let all_case_stmts: Vec<&Stmt> = cases.iter().flat_map(|c| c.body.iter()).collect();
        self.check_block_decls_refs(&all_case_stmts)?;
        Ok(Stmt::Switch {
            discriminant: Box::new(discriminant),
            cases,
            span: self.span_from(start),
        })
    }

    fn try_stmt(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        let block = self.block()?;
        let handler = if self.is_word("catch") {
            let cstart = self.tok.span;
            self.advance()?;
            let param = if self.eat(Punct::LParen)? {
                let p = self.binding_target()?;
                self.expect(Punct::RParen)?;
                Some(p)
            } else {
                None
            };
            let body = self.block()?;
            if let Some(p) = &param {
                let mut names = Vec::new();
                collect_pattern_names(p, &mut names);
                for (i, (n, sp)) in names.iter().enumerate() {
                    if names[..i].iter().any(|(m, _)| m == n) {
                        return Err(self.err(*sp, format!("Identifier '{}' has already been declared", n.as_str())));
                    }
                }
                for st in &body {
                    let mut lex = Vec::new();
                    match st {
                        Stmt::Var(vd) if !matches!(vd.kind, VarKind::Var) => {
                            for d in &vd.decls {
                                collect_pattern_names(&d.target, &mut lex);
                            }
                        }
                        Stmt::Class(c) => lex.extend(c.name.clone().map(|n| (n, c.span))),
                        Stmt::Function(f) => lex.extend(f.name.clone().map(|n| (n, f.span))),
                        _ => {}
                    }
                    if let Some((n, sp)) = lex.iter().find(|(n, _)| names.iter().any(|(m, _)| m == n)) {
                        return Err(self.err(*sp, format!("Identifier '{}' has already been declared", n.as_str())));
                    }
                }
            }
            Some(CatchClause {
                param,
                body,
                span: self.span_from(cstart),
            })
        } else {
            None
        };
        let finalizer = if self.eat_word("finally")? {
            Some(self.block()?)
        } else {
            None
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(self.unexpected("expected 'catch' or 'finally'"));
        }
        Ok(Stmt::Try {
            block,
            handler: handler.map(Box::new),
            finalizer,
            span: self.span_from(start),
        })
    }

    fn for_stmt(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        let is_await = if self.is_word("await") && (self.ctx.await_kw) {
            self.advance()?;
            true
        } else {
            false
        };
        self.expect(Punct::LParen)?;

        // Head: a declaration, an expression, or nothing.
        let mut init: Option<ForInit> = None;
        if self.is(Punct::Semicolon) {
            // empty init
        } else {
            let decl_kind = if self.is_word("var") {
                Some(VarKind::Var)
            } else if self.is_word("const") {
                Some(VarKind::Const)
            } else if self.at_let_declaration()? {
                Some(VarKind::Let)
            } else if self.at_using_declaration()? {
                Some(VarKind::Using)
            } else if self.is_word("using") && self.at_using_of_initializer()? {
                // `for (using of = r;;)`: only for-of forbids a `using` binding named `of`.
                Some(VarKind::Using)
            } else if self.at_await_using_declaration(true)? {
                self.advance()?;
                Some(VarKind::AwaitUsing)
            } else {
                None
            };
            if let Some(kind) = decl_kind {
                let is_using = matches!(kind, VarKind::Using | VarKind::AwaitUsing);
                let decl = self.var_decl(kind, true)?;
                if is_using && self.is_word("in") {
                    return Err(self.err(decl.span, "'using' declarations are not allowed in for-in loops"));
                }
                if (self.is_word("of") || self.is_word("in")) && decl.decls.len() == 1 {
                    let is_of = self.is_word("of");
                    let d = &decl.decls[0];
                    if d.init.is_some() {
                        // Annex B: `for (var x = 1 in o)` in sloppy code.
                        let legacy = !is_of && kind == VarKind::Var && !self.ctx.strict
                            && matches!(d.target, Pattern::Ident(..));
                        if !legacy {
                            return Err(self.err(d.span, "for-in/of declaration may not have an initializer"));
                        }
                    }
                    let target = decl.decls.into_iter().next().map(|d| d.target).ok_or_else(|| self.err(start, "empty declaration"))?;
                    return self.for_in_of_rest(start, ForHead::Var(kind, Box::new(target)), is_of, is_await);
                }
                for d in &decl.decls {
                    if d.init.is_none() && (kind == VarKind::Const || is_using || !matches!(d.target, Pattern::Ident(..))) {
                        return Err(self.err(d.span, "missing initializer in declaration"));
                    }
                }
                init = Some(ForInit::Var(Box::new(decl)));
            } else {
                let expr_start = self.tok.clone();
                let expr = self.expression_no_in_or_lhs()?;
                if self.is_word("of") || self.is_word("in") {
                    let is_of = self.is_word("of");
                    if is_of && expr_start.is_word("let") {
                        return Err(self.err(expr_start.span, "for-of may not start with 'let'"));
                    }
                    if is_of && expr_start.is_word("async") && !expr_start.newline_before
                        && matches!(expr, Expr::Ident(..)) && !is_await
                    {
                        return Err(self.err(expr_start.span, "for-of may not start with 'async'"));
                    }
                    let pat = self.expr_to_pattern(expr, false)?;
                    return self.for_in_of_rest(start, ForHead::Pattern(Box::new(pat)), is_of, is_await);
                }
                self.check_no_cover_init(&expr)?;
                init = Some(ForInit::Expr(Box::new(expr)));
            }
        }
        if is_await {
            return Err(self.err(start, "'for await' requires 'of'"));
        }
        self.expect(Punct::Semicolon)?;
        let test = if self.is(Punct::Semicolon) {
            None
        } else {
            Some(Box::new(self.expression(false)?))
        };
        self.expect(Punct::Semicolon)?;
        let update = if self.is(Punct::RParen) {
            None
        } else {
            Some(Box::new(self.expression(false)?))
        };
        self.expect(Punct::RParen)?;
        let body = self.loop_body()?;
        let span = self.span_from(start);
        if let Some(ForInit::Var(d)) = &init
            && d.kind != VarKind::Var
        {
            let pats: Vec<&Pattern> = d.decls.iter().map(|x| &x.target).collect();
            self.check_for_head_names(&pats, &body)?;
        }
        if let Some(ForInit::Var(d)) = &init
            && matches!(d.kind, VarKind::Using | VarKind::AwaitUsing)
        {
            // `for (using x = r; ...)`: the resources live as long as the whole loop.
            let Some(ForInit::Var(d)) = init else { unreachable!() };
            let looped = Stmt::For { init: None, test, update, body: Box::new(body), span };
            return Ok(Stmt::Block(lower_using_scope(vec![Stmt::Var(*d), looped]), span));
        }
        Ok(Stmt::For {
            init,
            test,
            update,
            body: Box::new(body),
            span,
        })
    }

    /// The left side of a for statement when it is an expression: parsed without `in`.
    fn expression_no_in_or_lhs(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        let first = self.assignment(true)?;
        if self.is(Punct::Comma) {
            let mut list = vec![first];
            while self.eat(Punct::Comma)? {
                list.push(self.assignment(true)?);
            }
            return Ok(Expr::Sequence(list, self.span_from(start)));
        }
        Ok(first)
    }

    /// Early errors of a lexical for head (§14.7.4.1, §14.7.5.1): its bound names must be
    /// distinct and none may also be a var-declared name of the body.
    fn check_for_head_names(&self, pats: &[&Pattern], body: &Stmt) -> PResult<()> {
        let mut names = Vec::new();
        for p in pats {
            collect_pattern_names(p, &mut names);
        }
        for (i, (n, sp)) in names.iter().enumerate() {
            if names[..i].iter().any(|(m, _)| m == n) {
                return Err(self.err(*sp, format!("Identifier '{}' has already been declared", n.as_str())));
            }
        }
        let mut vars = Vec::new();
        collect_stmt_var_names(body, &mut vars);
        for (v, sp) in vars {
            if names.iter().any(|(n, _)| *n == v) {
                return Err(self.err(sp, format!("Identifier '{}' has already been declared", v.as_str())));
            }
        }
        Ok(())
    }

    fn for_in_of_rest(&mut self, start: Span, left: ForHead, is_of: bool, is_await: bool) -> PResult<Stmt> {
        self.advance()?;
        let right = if is_of {
            self.assignment(false)?
        } else {
            self.expression(false)?
        };
        self.expect(Punct::RParen)?;
        let mut body = self.loop_body()?;
        let span = self.span_from(start);
        if let ForHead::Var(kind, p) = &left
            && *kind != VarKind::Var
        {
            self.check_for_head_names(&[p], &body)?;
        }
        let mut left = left;
        if let ForHead::Var(kind @ (VarKind::Using | VarKind::AwaitUsing), pat) = &left
            && let Pattern::Ident(name, nspan) = &**pat
        {
            // `for (using x of xs) body`: each iteration's value is disposed when that
            // iteration ends.
            let is_async = *kind == VarKind::AwaitUsing;
            let add = add_resource_stmt(is_async, name, *nspan);
            body = Stmt::Block(wrap_dispose(vec![add, body], is_async, span), span);
            left = ForHead::Var(VarKind::Const, Box::new(Pattern::Ident(name.clone(), *nspan)));
        }
        Ok(if is_of {
            Stmt::ForOf {
                left,
                right: Box::new(right),
                body: Box::new(body),
                is_await,
                span,
            }
        } else {
            Stmt::ForIn {
                left,
                right: Box::new(right),
                body: Box::new(body),
                span,
            }
        })
    }

    fn expression_or_labeled(&mut self, sub: bool) -> PResult<Stmt> {
        let start = self.tok.span;
        // `label: statement`
        let label_name = self.tok.ident_name().map(str::to_string);
        if let Some(label) = label_name
            && self.peek()?.is_punct(Punct::Colon)
            && !self.is_reserved(&label)
        {
            self.advance()?;
            self.advance()?;
            if self.labels.names.iter().any(|(l, _, _)| *l == label) {
                return Err(self.err(start, format!("label '{label}' already declared")));
            }
            let is_loop = self.is_word("for") || self.is_word("while") || self.is_word("do");
            let chained = !is_loop
                && self.tok.ident_name().is_some_and(|n| !self.is_reserved(n))
                && self.peek()?.is_punct(Punct::Colon);
            if is_loop {
                // The labels of the same label set (`a: b: for`) all label this loop.
                for entry in self.labels.names.iter_mut().rev() {
                    if !entry.2 {
                        break;
                    }
                    entry.1 = true;
                }
            }
            self.labels.names.push((label.clone(), is_loop, chained));
            let body = if self.is_word("function") {
                // Annex B: a labelled plain function in sloppy code, except as the body
                // of an `if`, a loop or `with`.
                if self.ctx.strict || sub || self.peek()?.is_punct(Punct::Star) {
                    Err(self.err(self.tok.span, "function declarations are not allowed here"))
                } else {
                    self.function(false, true, false).map(|f| Stmt::Function(Box::new(f)))
                }
            } else {
                self.sub_stmt = sub;
                self.statement()
            };
            self.labels.names.pop();
            return Ok(Stmt::Labeled {
                label,
                body: Box::new(body?),
                span: self.span_from(start),
            });
        }
        if self.is_word("let") && self.peek()?.is_punct(Punct::LBracket) {
            return Err(self.err(start, "an expression statement cannot start with 'let ['"));
        }
        if self.is_word("async") && !self.tok_has_escape() {
            let next = self.peek()?;
            if next.is_word("function") && !next.newline_before {
                return Err(self.err(start, "async function declarations are not allowed here"));
            }
        }
        let expr = self.expression(false)?;
        self.semicolon()?;
        Ok(Stmt::Expr(Box::new(expr), self.span_from(start)))
    }

    fn var_decl(&mut self, kind: VarKind, in_for: bool) -> PResult<VarDecl> {
        let start = self.tok.span;
        self.advance()?;
        let mut decls = Vec::new();
        loop {
            let dstart = self.tok.span;
            let target = if kind == VarKind::Using || kind == VarKind::AwaitUsing {
                let (n, s) = self.binding_identifier()?;
                Pattern::Ident(n, s)
            } else {
                self.binding_target()?
            };
            if let Pattern::Ident(n, s) = &target
                && n == "let"
                && kind != VarKind::Var
            {
                return Err(self.err(*s, "'let' cannot be a lexically bound name"));
            }
            let init = if self.eat(Punct::Eq)? {
                Some(Box::new(self.assignment(in_for)?))
            } else {
                None
            };
            if !in_for && init.is_none() {
                if kind == VarKind::Const {
                    return Err(self.err(dstart, "missing initializer in const declaration"));
                }
                if kind == VarKind::Using || kind == VarKind::AwaitUsing {
                    return Err(self.err(dstart, "missing initializer in 'using' declaration"));
                }
                if !matches!(target, Pattern::Ident(..)) {
                    return Err(self.err(dstart, "missing initializer in destructuring declaration"));
                }
            }
            decls.push(VarDeclarator {
                target,
                init,
                span: self.span_from(dstart),
            });
            if !self.eat(Punct::Comma)? {
                break;
            }
        }
        Ok(VarDecl {
            kind,
            decls,
            span: self.span_from(start),
        })
    }

    // -----------------------------------------------------------------------
    // Binding patterns

    fn binding_target(&mut self) -> PResult<Pattern> {
        self.guard()?;
        let start = self.tok.span;
        if self.is(Punct::LBracket) {
            self.advance()?;
            let mut elems = Vec::new();
            let mut rest = None;
            loop {
                if self.eat(Punct::RBracket)? {
                    break;
                }
                if self.eat(Punct::Comma)? {
                    elems.push(None);
                    continue;
                }
                if self.eat(Punct::Ellipsis)? {
                    rest = Some(Box::new(self.binding_target()?));
                    self.eat(Punct::Comma).ok();
                    self.expect(Punct::RBracket)?;
                    break;
                }
                let target = self.binding_target()?;
                let default = if self.eat(Punct::Eq)? {
                    Some(Box::new(self.assignment(false)?))
                } else {
                    None
                };
                elems.push(Some(PatternElem { target, default }));
                if !self.is(Punct::RBracket) {
                    self.expect(Punct::Comma)?;
                }
            }
            return Ok(Pattern::Array {
                elems,
                rest,
                span: self.span_from(start),
            });
        }
        if self.is(Punct::LBrace) {
            self.advance()?;
            let mut props = Vec::new();
            let mut rest = None;
            loop {
                if self.eat(Punct::RBrace)? {
                    break;
                }
                if self.eat(Punct::Ellipsis)? {
                    let (n, s) = self.binding_identifier()?;
                    rest = Some(Box::new(Pattern::Ident(n, s)));
                    self.expect(Punct::RBrace)?;
                    break;
                }
                let key_tok = self.tok.clone();
                let key = self.property_key()?;
                let (value, shorthand) = if self.eat(Punct::Colon)? {
                    (self.binding_target()?, false)
                } else {
                    let PropKey::Ident(name) = &key else {
                        return Err(self.unexpected("expected ':'"));
                    };
                    self.check_binding_name(name, key_tok.span)?;
                    (Pattern::Ident(name.clone(), key_tok.span), true)
                };
                let default = if self.eat(Punct::Eq)? {
                    Some(Box::new(self.assignment(false)?))
                } else {
                    None
                };
                props.push(ObjectPatternProp {
                    key,
                    value,
                    default,
                    shorthand,
                });
                if !self.is(Punct::RBrace) {
                    self.expect(Punct::Comma)?;
                }
            }
            return Ok(Pattern::Object {
                props,
                rest,
                span: self.span_from(start),
            });
        }
        let (n, s) = self.binding_identifier()?;
        Ok(Pattern::Ident(n, s))
    }

    // -----------------------------------------------------------------------
    // Functions

    /// Parses `function [*] name? (params) { body }` starting at `function`.
    fn function(&mut self, is_async: bool, is_decl: bool, is_default_export: bool) -> PResult<Function> {
        let start = self.tok.span;
        let iife_like = !is_decl && self.prev_open;
        self.expect_word("function")?;
        let is_generator = self.eat(Punct::Star)?;
        let name = if self.is(Punct::LParen) && (is_default_export || !is_decl) {
            None
        } else {
            // A function expression's own name follows its own yield/await rules;
            // a declaration's name follows the enclosing ones.
            let span = self.tok.span;
            let TokenKind::Ident { name, .. } = &self.tok.kind else {
                return Err(self.unexpected("expected function name"));
            };
            let name = name.clone();
            if !is_decl {
                let inner = Ctx {
                    yield_kw: is_generator,
                    await_kw: is_async || self.module,
                    in_static_block: false,
                    ..self.ctx
                };
                self.with_ctx(inner, |p| p.check_binding_name(&name, span))?;
            } else {
                self.check_binding_name(&name, span)?;
            }
            self.advance()?;
            Some(name)
        };
        self.no_skip = iife_like || std::mem::take(&mut self.no_skip_next);
        let mut f = self.function_rest(start, is_async, is_generator, false)?;
        if f.strict && matches!(name.as_deref(), Some("eval" | "arguments")) {
            return Err(self.err(start, "a strict function cannot be named 'eval' or 'arguments'"));
        }
        f.name = name;
        Ok(f)
    }

    /// Parameters and body. The current token is `(`.
    fn function_rest(
        &mut self,
        start: Span,
        is_async: bool,
        is_generator: bool,
        is_method: bool,
    ) -> PResult<Function> {
        // Taken here, before the parameters, whose default values may hold functions too.
        let no_skip = std::mem::take(&mut self.no_skip);
        let ctx = Ctx {
            strict: self.ctx.strict,
            in_function: true,
            yield_kw: is_generator,
            await_kw: is_async || (self.module && false),
            in_class_field: false,
            allow_super_call: self.ctx.allow_super_call && is_method,
            allow_super_prop: is_method,
            allow_new_target: true,
            in_static_block: false,
        };
        let ctx = Ctx {
            allow_super_call: if is_method { self.ctx.allow_super_call } else { false },
            ..ctx
        };
        let saved_labels = std::mem::replace(
            &mut self.labels,
            Labels {
                names: Vec::new(),
                iteration_depth: 0,
                switch_depth: 0,
            },
        );
        let r = self.with_ctx(ctx, |p| {
            let params = p.formal_params()?;
            if (is_generator || is_async) && params_contain_yield_or_await(&params, is_generator, is_async) {
                // Early errors (§15.5.1, §15.8.1, §15.6.1): FormalParameters Contains
                // YieldExpression / AwaitExpression.
                return Err(p.err(start, "yield and await expressions are not allowed in formal parameters"));
            }
            let simple = params.iter().all(|x| x.default.is_none() && !x.rest && matches!(x.pattern, Pattern::Ident(..)));
            p.expect(Punct::LBrace)?;
            let mut body = Vec::new();
            let use_strict = p.directive_prologue(&mut body)?;
            if use_strict && !simple {
                return Err(p.err(start, "\"use strict\" not allowed in a function with non-simple parameters"));
            }
            if p.ctx.strict {
                p.recheck_params_strict(&params)?;
            }
            if (p.ctx.strict || !simple || is_method) && has_duplicate_params(&params) {
                return Err(p.err(start, "duplicate parameter name"));
            }
            let skip = p.skip_bodies && !no_skip && !is_method && !is_async && !is_generator;
            if skip {
                let cp = p.checkpoint();
                match p.skip_function_body() {
                    Ok(Some(names)) => {
                        p.advance()?;
                        return Ok(Function {
                            name: None,
                            params,
                            body: FunctionBody::Skipped(names.into_boxed_slice()),
                            is_async,
                            is_generator,
                            is_arrow: false,
                            strict: p.ctx.strict,
                            simple_params: simple,
                            span: p.span_from(start),
                        });
                    }
                    _ => p.rewind(cp),
                }
            }
            let rest = p.statements_until_rbrace()?;
            if body.is_empty() {
                body = rest;
            } else {
                body.extend(rest);
            }
            p.advance()?;
            let mut param_names = Vec::new();
            for prm in &params {
                collect_pattern_names(&prm.pattern, &mut param_names);
            }
            p.check_top_level_decls(&body, &param_names, start)?;
            Ok(Function {
                name: None,
                params,
                body: FunctionBody::Block(lower_using_body(body)),
                is_async,
                is_generator,
                is_arrow: false,
                strict: p.ctx.strict,
                simple_params: simple,
                span: p.span_from(start),
            })
        });
        self.labels = saved_labels;
        r
    }

    fn formal_params(&mut self) -> PResult<Vec<Param>> {
        self.expect(Punct::LParen)?;
        let mut params = Vec::new();
        while !self.eat(Punct::RParen)? {
            if self.eat(Punct::Ellipsis)? {
                let pattern = self.binding_target()?;
                params.push(Param {
                    pattern,
                    default: None,
                    rest: true,
                });
                self.expect(Punct::RParen)?;
                break;
            }
            let pattern = self.binding_target()?;
            let default = if self.eat(Punct::Eq)? {
                Some(Box::new(self.assignment(false)?))
            } else {
                None
            };
            params.push(Param {
                pattern,
                default,
                rest: false,
            });
            if !self.is(Punct::RParen) {
                self.expect(Punct::Comma)?;
            }
        }
        Ok(params)
    }

    fn recheck_params_strict(&self, params: &[Param]) -> PResult<()> {
        let mut names = Vec::new();
        for p in params {
            collect_pattern_names(&p.pattern, &mut names);
        }
        for (n, s) in names {
            if n == "eval" || n == "arguments" || is_strict_reserved_word(&n) {
                return Err(self.err(s, format!("'{}' is not a valid parameter name in strict mode", n.as_str())));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Classes

    fn class(&mut self, is_decl: bool) -> PResult<Class> {
        self.class_inner(is_decl, false, Vec::new())
    }

    fn class_inner(&mut self, is_decl: bool, optional_name: bool, decorators: Vec<Expr>) -> PResult<Class> {
        let start = self.tok.span;
        self.expect_word("class")?;
        let saved_strict = self.ctx.strict;
        self.ctx.strict = true;
        let r = (|| {
            let name = if self.at_identifier() && !self.is_word("extends") {
                Some(self.binding_identifier()?.0)
            } else if is_decl && !optional_name {
                return Err(self.unexpected("expected class name"));
            } else {
                None
            };
            let super_class = if self.eat_word("extends")? {
                Some(Box::new(self.lhs_expression()?))
            } else {
                None
            };
            let derived = super_class.is_some();
            self.expect(Punct::LBrace)?;
            let mut members = Vec::new();
            let mut has_ctor = false;
            while !self.eat(Punct::RBrace)? {
                if self.eat(Punct::Semicolon)? {
                    continue;
                }
                let m = self.class_member(derived)?;
                if let ClassMember::Method { kind: MethodKind::Constructor, .. } = m {
                    if has_ctor {
                        return Err(self.err(start, "a class may only have one constructor"));
                    }
                    has_ctor = true;
                }
                members.push(m);
            }
            Ok(Class {
                name,
                super_class,
                members,
                decorators,
                span: self.span_from(start),
            })
        })();
        self.ctx.strict = saved_strict;
        r
    }

    fn decorators(&mut self) -> PResult<Vec<Expr>> {
        let mut list = Vec::new();
        while self.eat(Punct::At)? {
            list.push(self.lhs_expression()?);
        }
        Ok(list)
    }

    fn class_member(&mut self, derived: bool) -> PResult<ClassMember> {
        let start = self.tok.span;
        let decorators = self.decorators()?;
        let mut is_static = false;
        let mut is_async = false;
        let mut is_generator = false;
        let mut kind = MethodKind::Method;
        let mut is_accessor = false;

        // A modifier word is a modifier only if a member name follows it.
        let modifier_follows = |p: &mut Self| -> PResult<bool> {
            let next = p.peek()?;
            Ok(!(next.is_punct(Punct::LParen)
                || next.is_punct(Punct::Eq)
                || next.is_punct(Punct::Semicolon)
                || next.is_punct(Punct::RBrace)
                || (next.newline_before && !next.is_punct(Punct::LBracket) && !matches!(next.kind, TokenKind::Ident { .. } | TokenKind::PrivateName(_) | TokenKind::Str { .. } | TokenKind::Number(_)))))
        };

        if self.is_word("static") && modifier_follows(self)? {
            self.advance()?;
            is_static = true;
            if self.is(Punct::LBrace) {
                // static initialization block
                let ctx = Ctx {
                    in_function: false,
                    yield_kw: false,
                    await_kw: false,
                    in_class_field: true,
                    allow_super_call: false,
                    allow_super_prop: true,
                    allow_new_target: true,
                    in_static_block: true,
                    ..self.ctx
                };
                let saved = std::mem::replace(&mut self.labels, Labels { names: vec![], iteration_depth: 0, switch_depth: 0 });
                let body = self.with_ctx(ctx, |p| {
                    if p.is_word("await") {
                        return Err(p.err(p.tok.span, "'await' is not allowed in a static block"));
                    }
                    p.block()
                });
                self.labels = saved;
                return Ok(ClassMember::StaticBlock(body?, self.span_from(start)));
            }
        }
        // A method's source text (Function.prototype.toString) starts after `static`.
        let method_start = self.tok.span;
        if self.is_word("accessor") && modifier_follows(self)? && !self.peek()?.newline_before {
            self.advance()?;
            is_accessor = true;
        }
        if !is_accessor && self.is_word("async") && modifier_follows(self)? && !self.peek()?.newline_before {
            self.advance()?;
            is_async = true;
        }
        if !is_accessor && self.eat(Punct::Star)? {
            is_generator = true;
        }
        if !is_accessor && !is_async && !is_generator && (self.is_word("get") || self.is_word("set")) && modifier_follows(self)? {
            kind = if self.is_word("get") { MethodKind::Get } else { MethodKind::Set };
            self.advance()?;
        }

        let key_span = self.tok.span;
        let key = self.class_key()?;
        let is_ctor_name = !is_static && (matches!(&key, PropKey::Ident(n) if n == "constructor") || matches!(&key, PropKey::Str(n) if n == "constructor"));

        if self.is(Punct::LParen) {
            if matches!(&key, PropKey::Private(n) if n == "constructor") {
                return Err(self.err(key_span, "'#constructor' is not allowed"));
            }
            if is_ctor_name {
                if kind != MethodKind::Method || is_async || is_generator {
                    return Err(self.err(key_span, "the constructor cannot be a getter, setter, async or generator"));
                }
                kind = MethodKind::Constructor;
            }
            if is_static && (matches!(&key, PropKey::Ident(n) if n == "prototype") || matches!(&key, PropKey::Str(n) if n == "prototype")) {
                return Err(self.err(key_span, "a static method cannot be named 'prototype'"));
            }
            let saved = self.ctx.allow_super_call;
            self.ctx.allow_super_call = kind == MethodKind::Constructor && derived;
            let func = self.function_rest(method_start, is_async, is_generator, true);
            self.ctx.allow_super_call = saved;
            let func = func?;
            check_accessor_params(kind, &func).map_err(|m| self.err(key_span, m))?;
            return Ok(ClassMember::Method {
                key,
                func: Box::new(func),
                kind,
                is_static,
                decorators,
                span: self.span_from(start),
            });
        }
        if kind != MethodKind::Method || is_async || is_generator {
            return Err(self.unexpected("expected '('"));
        }
        // A field.
        if (matches!(&key, PropKey::Ident(n) if n == "constructor") || matches!(&key, PropKey::Str(n) | PropKey::Private(n) if n == "constructor")) {
            return Err(self.err(key_span, "a class field cannot be named 'constructor'"));
        }
        if is_static && (matches!(&key, PropKey::Ident(n) if n == "prototype") || matches!(&key, PropKey::Str(n) if n == "prototype")) {
            return Err(self.err(key_span, "a static field cannot be named 'prototype'"));
        }
        let value = if self.eat(Punct::Eq)? {
            let ctx = Ctx {
                in_function: false,
                yield_kw: false,
                await_kw: false,
                in_class_field: true,
                allow_super_call: false,
                allow_super_prop: true,
                allow_new_target: true,
                in_static_block: false,
                ..self.ctx
            };
            Some(Box::new(self.with_ctx(ctx, |p| p.assignment(false))?))
        } else {
            None
        };
        self.semicolon()?;
        Ok(ClassMember::Field {
            key,
            value,
            is_static,
            is_accessor,
            decorators,
            span: self.span_from(start),
        })
    }

    fn class_key(&mut self) -> PResult<PropKey> {
        if let TokenKind::PrivateName(n) = &self.tok.kind {
            let n = n.clone();
            self.advance()?;
            return Ok(PropKey::Private(n));
        }
        self.property_key()
    }

    fn property_key(&mut self) -> PResult<PropKey> {
        let key = match &self.tok.kind {
            TokenKind::Ident { .. } => {
                return match self.advance()?.kind {
                    TokenKind::Ident { name, .. } => Ok(PropKey::Ident(name)),
                    _ => Err(self.unexpected("expected property name")),
                };
            }
            TokenKind::Str { legacy_octal, .. } => {
                if *legacy_octal && self.ctx.strict {
                    return Err(self.err(self.tok.span, "octal escapes are not allowed in strict mode"));
                }
                return match self.advance()?.kind {
                    TokenKind::Str { value, .. } => Ok(PropKey::Str(value)),
                    _ => Err(self.unexpected("expected property name")),
                };
            }
            TokenKind::Number(n) => {
                self.check_legacy_octal_number()?;
                PropKey::Number(*n)
            }
            TokenKind::BigInt(b) => PropKey::BigInt(b.clone()),
            TokenKind::Punct(Punct::LBracket) => {
                self.advance()?;
                let e = self.assignment(false)?;
                self.expect(Punct::RBracket)?;
                return Ok(PropKey::Computed(Box::new(e)));
            }
            _ => return Err(self.unexpected("expected property name")),
        };
        self.advance()?;
        Ok(key)
    }

    fn check_legacy_octal_number(&self) -> PResult<()> {
        if self.ctx.strict {
            let s = self.tok.span;
            let text = &self.lexer.source()[s.start as usize..s.end as usize];
            if text.len() > 1 && text.starts_with('0') && text.as_bytes()[1].is_ascii_digit() {
                return Err(self.err(s, "legacy octal literals are not allowed in strict mode"));
            }
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Modules

    fn module_string(&mut self) -> PResult<String> {
        match &self.tok.kind {
            TokenKind::Str { value, .. } => {
                let v = value.clone();
                self.advance()?;
                Ok(v)
            }
            _ => Err(self.unexpected("expected module specifier string")),
        }
    }

    /// An export or import name: an identifier name or a string. A string name must be
    /// well-formed Unicode (IsStringWellFormedUnicode, §16.2.1.1): no lone surrogates.
    fn module_export_name(&mut self) -> PResult<String> {
        if let TokenKind::Str { value, .. } = &self.tok.kind {
            let v = value.clone();
            let s = self.tok.span;
            let raw = &self.lexer.source()[s.start as usize..s.end as usize];
            if raw_string_has_lone_surrogate(raw) {
                return Err(self.err(s, "a module export name must be a well-formed Unicode string"));
            }
            self.advance()?;
            return Ok(v);
        }
        self.identifier_name().map(String::from)
    }

    /// An import attribute key: an identifier name or any string.
    fn attribute_key(&mut self) -> PResult<String> {
        if let TokenKind::Str { value, .. } = &self.tok.kind {
            let v = value.clone();
            self.advance()?;
            return Ok(v);
        }
        self.identifier_name().map(String::from)
    }

    fn import_attributes(&mut self) -> PResult<Vec<(String, String)>> {
        let mut attrs = Vec::new();
        if !self.tok.newline_before && (self.is_word("with") || self.is_word("assert")) {
            self.advance()?;
            self.expect(Punct::LBrace)?;
            while !self.eat(Punct::RBrace)? {
                let span = self.tok.span;
                let k = self.attribute_key()?;
                self.expect(Punct::Colon)?;
                let v = self.module_string()?;
                // WithClauseToAttributes: two attributes with the same key are an early error.
                if attrs.iter().any(|(seen, _)| *seen == k) {
                    return Err(self.err(span, format!("duplicate import attribute '{k}'")));
                }
                attrs.push((k, v));
                if !self.is(Punct::RBrace) {
                    self.expect(Punct::Comma)?;
                }
            }
        }
        Ok(attrs)
    }

    fn import_decl(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        let mut specifiers = Vec::new();
        if let TokenKind::Str { .. } = self.tok.kind {
            let source = self.module_string()?;
            let attributes = self.import_attributes()?;
            self.semicolon()?;
            return Ok(Stmt::Import(Box::new(ImportDecl {
                specifiers,
                defer: false,
                source,
                attributes,
                span: self.span_from(start),
            })));
        }
        // `import defer * as ns`: only the namespace form has a defer phase, and
        // `defer` written with an escape is a plain identifier.
        if self.is_word("defer") && self.peek()?.is_punct(Punct::Star) {
            self.advance()?;
            self.advance()?;
            self.expect_word("as")?;
            let (n, _) = self.binding_identifier()?;
            specifiers.push(ImportSpecifier::Namespace(n.to_string()));
            return self.import_from_phase(start, specifiers, true);
        }
        if self.at_identifier() {
            let (n, _) = self.binding_identifier()?;
            specifiers.push(ImportSpecifier::Default(n.to_string()));
            if !self.eat(Punct::Comma)? {
                return self.import_from(start, specifiers);
            }
        }
        if self.eat(Punct::Star)? {
            self.expect_word("as")?;
            let (n, _) = self.binding_identifier()?;
            specifiers.push(ImportSpecifier::Namespace(n.to_string()));
        } else if self.eat(Punct::LBrace)? {
            while !self.eat(Punct::RBrace)? {
                let is_str = matches!(self.tok.kind, TokenKind::Str { .. });
                let span = self.tok.span;
                let imported = self.module_export_name()?;
                let local = if self.eat_word("as")? {
                    self.binding_identifier()?.0.to_string()
                } else {
                    if is_str {
                        return Err(self.err(span, "a string import name needs 'as'"));
                    }
                    self.check_binding_name(&imported, span)?;
                    imported.clone()
                };
                specifiers.push(ImportSpecifier::Named { imported, local });
                if !self.is(Punct::RBrace) {
                    self.expect(Punct::Comma)?;
                }
            }
        } else {
            return Err(self.unexpected("expected import specifiers"));
        }
        self.import_from(start, specifiers)
    }

    fn import_from(&mut self, start: Span, specifiers: Vec<ImportSpecifier>) -> PResult<Stmt> {
        self.import_from_phase(start, specifiers, false)
    }

    fn import_from_phase(
        &mut self,
        start: Span,
        specifiers: Vec<ImportSpecifier>,
        defer: bool,
    ) -> PResult<Stmt> {
        self.expect_word("from")?;
        let source = self.module_string()?;
        let attributes = self.import_attributes()?;
        self.semicolon()?;
        Ok(Stmt::Import(Box::new(ImportDecl {
            specifiers,
            defer,
            source,
            attributes,
            span: self.span_from(start),
        })))
    }

    fn export_decl(&mut self) -> PResult<Stmt> {
        let start = self.tok.span;
        self.advance()?;
        if self.eat(Punct::Star)? {
            let alias = if self.eat_word("as")? {
                Some(self.module_export_name()?)
            } else {
                None
            };
            self.expect_word("from")?;
            let source = self.module_string()?;
            self.import_attributes()?;
            self.semicolon()?;
            return Ok(Stmt::Export(Box::new(ExportDecl::All {
                alias,
                source,
                span: self.span_from(start),
            })));
        }
        if self.eat_word("default")? {
            let decl = if self.is_word("function") {
                Stmt::Function(Box::new(self.function(false, true, true)?))
            } else if self.is_word("async")
                && self.peek()?.is_word("function")
                && !self.peek()?.newline_before
            {
                self.advance()?;
                Stmt::Function(Box::new(self.function(true, true, true)?))
            } else if self.is_word("class") || self.is(Punct::At) {
                let decorators = self.decorators()?;
                Stmt::Class(Box::new(self.class_inner(true, true, decorators)?))
            } else {
                let estart = self.tok.span;
                let e = self.assignment(false)?;
                self.semicolon()?;
                Stmt::Expr(Box::new(e), self.span_from(estart))
            };
            return Ok(Stmt::Export(Box::new(ExportDecl::Default(decl, self.span_from(start)))));
        }
        if self.eat(Punct::LBrace)? {
            let mut specifiers = Vec::new();
            let mut string_locals = false;
            while !self.eat(Punct::RBrace)? {
                if matches!(self.tok.kind, TokenKind::Str { .. }) {
                    string_locals = true;
                }
                let local = self.module_export_name()?;
                let exported = if self.eat_word("as")? {
                    self.module_export_name()?
                } else {
                    local.clone()
                };
                specifiers.push((local, exported));
                if !self.is(Punct::RBrace) {
                    self.expect(Punct::Comma)?;
                }
            }
            let source = if self.eat_word("from")? {
                let s = self.module_string()?;
                self.import_attributes()?;
                Some(s)
            } else {
                if string_locals {
                    return Err(self.err(start, "string export names need 'from'"));
                }
                for (local, _) in &specifiers {
                    if is_reserved_word(local) || is_strict_reserved_word(local) || local == "await" {
                        return Err(self.err(start, format!("cannot export reserved word '{local}'")));
                    }
                }
                None
            };
            self.semicolon()?;
            return Ok(Stmt::Export(Box::new(ExportDecl::Named {
                specifiers,
                source,
                span: self.span_from(start),
            })));
        }
        let decl = if self.is_word("var") {
            let d = self.var_decl(VarKind::Var, false)?;
            self.semicolon()?;
            Stmt::Var(d)
        } else if self.is_word("let") || self.is_word("const") {
            let kind = if self.is_word("let") { VarKind::Let } else { VarKind::Const };
            let d = self.var_decl(kind, false)?;
            self.semicolon()?;
            Stmt::Var(d)
        } else if self.is_word("function") {
            Stmt::Function(Box::new(self.function(false, true, false)?))
        } else if self.is_word("async") {
            self.advance()?;
            if self.tok.newline_before {
                return Err(self.unexpected("expected 'function'"));
            }
            Stmt::Function(Box::new(self.function(true, true, false)?))
        } else if self.is_word("class") || self.is(Punct::At) {
            let decorators = self.decorators()?;
            Stmt::Class(Box::new(self.class_inner(true, false, decorators)?))
        } else {
            return Err(self.unexpected("expected a declaration after 'export'"));
        };
        Ok(Stmt::Export(Box::new(ExportDecl::Decl(decl, self.span_from(start)))))
    }

    // -----------------------------------------------------------------------
    // Expressions

    /// Expression (with commas).
    pub fn expression(&mut self, no_in: bool) -> PResult<Expr> {
        let start = self.tok.span;
        let first = self.assignment(no_in)?;
        if !self.is(Punct::Comma) {
            self.check_no_cover_init(&first)?;
            return Ok(first);
        }
        let mut list = vec![first];
        while self.eat(Punct::Comma)? {
            list.push(self.assignment(no_in)?);
        }
        for e in &list {
            self.check_no_cover_init(e)?;
        }
        Ok(Expr::Sequence(list, self.span_from(start)))
    }

    /// AssignmentExpression.
    fn assignment(&mut self, no_in: bool) -> PResult<Expr> {
        self.guard()?;
        let start = self.tok.span;

        // `yield`
        if self.ctx.yield_kw && self.is_word("yield") {
            if self.ctx.in_class_field {
                return Err(self.err(start, "'yield' is not allowed here"));
            }
            return self.yield_expr(no_in);
        }

        // Arrow functions: `x =>`, `async x =>`, `(...) =>`, `async (...) =>`.
        if let Some(arrow) = self.try_arrow(no_in)? {
            return Ok(arrow);
        }

        let left = self.conditional(no_in)?;
        let op = match &self.tok.kind {
            TokenKind::Punct(p) => match p {
                Punct::Eq => Some(AssignOp::Assign),
                Punct::PlusEq => Some(AssignOp::Binary(BinaryOp::Add)),
                Punct::MinusEq => Some(AssignOp::Binary(BinaryOp::Sub)),
                Punct::StarEq => Some(AssignOp::Binary(BinaryOp::Mul)),
                Punct::SlashEq => Some(AssignOp::Binary(BinaryOp::Div)),
                Punct::PercentEq => Some(AssignOp::Binary(BinaryOp::Mod)),
                Punct::StarStarEq => Some(AssignOp::Binary(BinaryOp::Exp)),
                Punct::ShlEq => Some(AssignOp::Binary(BinaryOp::Shl)),
                Punct::ShrEq => Some(AssignOp::Binary(BinaryOp::Shr)),
                Punct::UShrEq => Some(AssignOp::Binary(BinaryOp::UShr)),
                Punct::AmpEq => Some(AssignOp::Binary(BinaryOp::BitAnd)),
                Punct::PipeEq => Some(AssignOp::Binary(BinaryOp::BitOr)),
                Punct::CaretEq => Some(AssignOp::Binary(BinaryOp::BitXor)),
                Punct::AmpAmpEq => Some(AssignOp::Logical(LogicalOp::And)),
                Punct::PipePipeEq => Some(AssignOp::Logical(LogicalOp::Or)),
                Punct::QuestionQuestionEq => Some(AssignOp::Logical(LogicalOp::Nullish)),
                _ => None,
            },
            _ => None,
        };
        let Some(op) = op else {
            return Ok(left);
        };
        let target = if op == AssignOp::Assign {
            // A parenthesised name stays an expression target, so the compiler can tell
            // `(f) = function () {}` (no NamedEvaluation) from `f = function () {}`.
            if let Expr::Paren(inner, _) = &left
                && matches!(&**inner, Expr::Ident(..))
            {
                let kept = left.clone();
                self.expr_to_pattern(left, false)?;
                Pattern::Expr(Box::new(kept))
            } else {
                self.expr_to_pattern(left, false)?
            }
        } else {
            if !self.is_simple_target(&left) {
                return Err(self.err(left.span(), "invalid assignment target"));
            }
            Pattern::Expr(Box::new(left))
        };
        self.advance()?;
        let value = self.assignment(no_in)?;
        Ok(Expr::Assign {
            op,
            target: Box::new(target),
            value: Box::new(value),
            span: self.span_from(start),
        })
    }

    fn yield_expr(&mut self, no_in: bool) -> PResult<Expr> {
        let start = self.tok.span;
        if self.tok_has_escape() {
            return Err(self.err(start, "'yield' may not contain escapes"));
        }
        self.advance()?;
        if self.tok.newline_before {
            return Ok(Expr::Yield { arg: None, delegate: false, span: self.span_from(start) });
        }
        let delegate = self.eat(Punct::Star)?;
        let ends = matches!(
            &self.tok.kind,
            TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::Comma | Punct::Semicolon | Punct::Colon)
                | TokenKind::Eof
        ) || (self.is_word("in") && !delegate)
            || (matches!(&self.tok.kind, TokenKind::Template { tail: false, .. }) && false);
        let arg = if delegate || !ends {
            if !delegate && self.is(Punct::Question) {
                None
            } else {
                Some(Box::new(self.assignment(no_in)?))
            }
        } else {
            None
        };
        Ok(Expr::Yield {
            arg,
            delegate,
            span: self.span_from(start),
        })
    }

    /// Tries to read an arrow function at the current position.
    fn try_arrow(&mut self, no_in: bool) -> PResult<Option<Expr>> {
        let start = self.tok.span;
        let mut is_async = false;
        // Only `async` is ever consumed before deciding, so only then is a checkpoint needed.
        let cp = if self.is_word("async") { Some(self.checkpoint()) } else { None };

        if self.is_word("async") && !self.tok_has_escape() {
            let next = self.peek()?;
            if next.newline_before {
                return Ok(None);
            }
            if next.is_punct(Punct::LParen) || matches!(next.kind, TokenKind::Ident { .. }) {
                is_async = true;
                self.advance()?;
            } else {
                return Ok(None);
            }
        }

        // Single identifier parameter: `x =>`.
        if matches!(self.tok.kind, TokenKind::Ident { .. }) && !self.is(Punct::LParen) {
            let next = self.peek()?;
            if !next.is_punct(Punct::Arrow) || next.newline_before {
                if is_async && let Some(cp) = cp {
                    self.rewind(cp);
                }
                return Ok(None);
            }
            let span = self.tok.span;
            let name = Name::from(self.tok.ident_name().unwrap_or_default());
            let inner = Ctx { await_kw: is_async || self.ctx.await_kw, ..self.ctx };
            self.with_ctx(inner, |p| p.check_binding_name(&name, span))?;
            if is_async && name == "await" {
                return Err(self.err(span, "'await' is not a valid parameter name"));
            }
            self.advance()?;
            self.advance()?; // =>
            let params = vec![Param {
                pattern: Pattern::Ident(name, span),
                default: None,
                rest: false,
            }];
            return Ok(Some(self.arrow_body(start, params, is_async, no_in)?));
        }

        if !self.is(Punct::LParen) {
            if is_async && let Some(cp) = cp {
                self.rewind(cp);
            }
            return Ok(None);
        }

        // Cover grammar: read `( ... )` once as expressions, then either turn the items
        // into arrow parameters (when `=>` follows) or keep them as a parenthesised
        // expression / `async(...)` call that the caller continues parsing from.
        let paren_start = self.tok.span;
        self.advance()?; // (
        let mut items: Vec<ArrayElem> = Vec::new();
        let mut trailing_comma = false;
        while !self.is(Punct::RParen) {
            trailing_comma = false;
            if self.eat(Punct::Ellipsis)? {
                items.push(ArrayElem::Spread(self.assignment(false)?));
            } else {
                items.push(ArrayElem::Expr(self.assignment(false)?));
            }
            if !self.is(Punct::RParen) {
                self.expect(Punct::Comma)?;
                trailing_comma = true;
            }
        }
        self.advance()?; // )
        let paren_span = self.span_from(paren_start);

        if self.is(Punct::Arrow) && !self.tok.newline_before {
            self.advance()?; // =>
            let n = items.len();
            let mut params = Vec::with_capacity(n);
            for (i, item) in items.into_iter().enumerate() {
                let param = match item {
                    ArrayElem::Spread(e) => {
                        if i + 1 != n || trailing_comma {
                            return Err(self.err(paren_span, "rest parameter must be last"));
                        }
                        if matches!(e, Expr::Assign { .. }) {
                            return Err(self.err(paren_span, "rest parameter may not have a default"));
                        }
                        Param { pattern: self.expr_to_pattern(e, true)?, default: None, rest: true }
                    }
                    ArrayElem::Expr(e @ Expr::Assign { op: AssignOp::Assign, .. }) => {
                        let el = self.expr_to_elem(e, true)?;
                        Param { pattern: el.target, default: el.default, rest: false }
                    }
                    ArrayElem::Expr(e) => Param { pattern: self.expr_to_pattern(e, true)?, default: None, rest: false },
                };
                if pattern_has_expr_target(&param.pattern) || matches!(param.pattern, Pattern::Expr(_)) {
                    return Err(self.err(paren_span, "invalid arrow parameter"));
                }
                let mut names = Vec::new();
                collect_pattern_names(&param.pattern, &mut names);
                for (name, span) in names {
                    self.check_binding_name(&name, span)?;
                    if is_async && name == "await" {
                        return Err(self.err(span, "'await' is not a valid parameter name"));
                    }
                }
                params.push(param);
            }
            if params_contain_yield_or_await(&params, self.ctx.yield_kw, is_async || self.ctx.await_kw) {
                return Err(self.err(start, "yield/await expression in arrow parameters"));
            }
            return Ok(Some(self.arrow_body(start, params, is_async, no_in)?));
        }

        // Not an arrow.
        let expr = if is_async {
            for item in &items {
                if let ArrayElem::Expr(e) = item {
                    self.check_no_cover_init(e)?;
                }
            }
            Expr::Call {
                callee: Box::new(Expr::Ident("async".into(), start)),
                args: items,
                optional: false,
                span: self.span_from(start),
            }
        } else {
            if items.is_empty() || trailing_comma {
                return Err(self.err(paren_span, "expected an expression"));
            }
            let mut exprs = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    ArrayElem::Expr(e) => {
                        self.check_no_cover_init(&e)?;
                        exprs.push(e);
                    }
                    ArrayElem::Spread(_) => return Err(self.err(paren_span, "unexpected '...'")),
                }
            }
            let inner = if exprs.len() == 1 {
                exprs.pop().unwrap_or(Expr::Null(paren_span))
            } else {
                let s = Span { start: paren_span.start + 1, end: paren_span.end.saturating_sub(1), line: paren_span.line, col: paren_span.col + 1 };
                Expr::Sequence(exprs, s)
            };
            Expr::Paren(Box::new(inner), paren_span)
        };
        self.pending_primary = Some(expr);
        Ok(None)
    }

    fn arrow_body(&mut self, start: Span, params: Vec<Param>, is_async: bool, no_in: bool) -> PResult<Expr> {
        let simple = params.iter().all(|x| x.default.is_none() && !x.rest && matches!(x.pattern, Pattern::Ident(..)));
        if has_duplicate_params(&params) {
            return Err(self.err(start, "duplicate parameter name in arrow function"));
        }
        let ctx = Ctx {
            in_function: true,
            yield_kw: false,
            await_kw: is_async,
            in_class_field: self.ctx.in_class_field && !is_async,
            in_static_block: false,
            ..self.ctx
        };
        let saved_labels = std::mem::replace(&mut self.labels, Labels { names: vec![], iteration_depth: 0, switch_depth: 0 });
        let r = self.with_ctx(ctx, |p| {
            if p.is(Punct::LBrace) {
                p.advance()?;
                let mut body = Vec::new();
                let use_strict = p.directive_prologue(&mut body)?;
                if use_strict && !simple {
                    return Err(p.err(start, "\"use strict\" not allowed in a function with non-simple parameters"));
                }
                if p.ctx.strict {
                    p.recheck_params_strict(&params)?;
                }
                let rest = p.statements_until_rbrace()?;
                if body.is_empty() {
                    body = rest;
                } else {
                    body.extend(rest);
                }
                p.advance()?;
                let mut param_names = Vec::new();
                for prm in &params {
                    collect_pattern_names(&prm.pattern, &mut param_names);
                }
                p.check_top_level_decls(&body, &param_names, start)?;
                Ok((FunctionBody::Block(lower_using_body(body)), p.ctx.strict))
            } else {
                if p.ctx.strict {
                    p.recheck_params_strict(&params)?;
                }
                let e = p.assignment(no_in)?;
                Ok((FunctionBody::Expr(Box::new(e)), p.ctx.strict))
            }
        });
        self.labels = saved_labels;
        let (body, strict) = r?;
        Ok(Expr::Arrow(Box::new(Function {
            name: None,
            params,
            body,
            is_async,
            is_generator: false,
            is_arrow: true,
            strict,
            simple_params: simple,
            span: self.span_from(start),
        })))
    }

    fn conditional(&mut self, no_in: bool) -> PResult<Expr> {
        let start = self.pending_primary.as_ref().map(|e| e.span()).unwrap_or(self.tok.span);
        let test = self.binary(0, no_in)?;
        if !self.eat(Punct::Question)? {
            return Ok(test);
        }
        let cons = self.assignment(false)?;
        self.expect(Punct::Colon)?;
        let alt = self.assignment(no_in)?;
        Ok(Expr::Conditional {
            test: Box::new(test),
            cons: Box::new(cons),
            alt: Box::new(alt),
            span: self.span_from(start),
        })
    }

    /// The binary operator at the current token, with its precedence.
    fn binary_op(&self, no_in: bool) -> Option<(u8, Result<BinaryOp, LogicalOp>)> {
        use BinaryOp::*;
        Some(match &self.tok.kind {
            TokenKind::Punct(p) => match p {
                Punct::QuestionQuestion => (1, Err(LogicalOp::Nullish)),
                Punct::PipePipe => (2, Err(LogicalOp::Or)),
                Punct::AmpAmp => (3, Err(LogicalOp::And)),
                Punct::Pipe => (4, Ok(BitOr)),
                Punct::Caret => (5, Ok(BitXor)),
                Punct::Amp => (6, Ok(BitAnd)),
                Punct::EqEq => (7, Ok(Eq)),
                Punct::NotEq => (7, Ok(NotEq)),
                Punct::EqEqEq => (7, Ok(StrictEq)),
                Punct::NotEqEq => (7, Ok(StrictNotEq)),
                Punct::Lt => (8, Ok(Lt)),
                Punct::Gt => (8, Ok(Gt)),
                Punct::LtEq => (8, Ok(LtEq)),
                Punct::GtEq => (8, Ok(GtEq)),
                Punct::Shl => (9, Ok(Shl)),
                Punct::Shr => (9, Ok(Shr)),
                Punct::UShr => (9, Ok(UShr)),
                Punct::Plus => (10, Ok(Add)),
                Punct::Minus => (10, Ok(Sub)),
                Punct::Star => (11, Ok(Mul)),
                Punct::Slash => (11, Ok(Div)),
                Punct::Percent => (11, Ok(Mod)),
                Punct::StarStar => (12, Ok(Exp)),
                _ => return None,
            },
            TokenKind::Ident { name, escaped: false } => match name.as_str() {
                "instanceof" => (8, Ok(InstanceOf)),
                "in" if !no_in => (8, Ok(In)),
                _ => return None,
            },
            _ => return None,
        })
    }

    fn binary(&mut self, min_prec: u8, no_in: bool) -> PResult<Expr> {
        let start = self.pending_primary.as_ref().map(|e| e.span()).unwrap_or(self.tok.span);
        // `#x in obj`
        let mut left = if self.pending_primary.is_none()
            && let TokenKind::PrivateName(name) = &self.tok.kind
        {
            let name = name.clone();
            self.advance()?;
            if !self.is_word("in") || no_in || min_prec > 8 {
                return Err(self.unexpected("expected 'in' after private name"));
            }
            self.advance()?;
            let right = self.binary(9, no_in)?;
            Expr::PrivateIn {
                name,
                right: Box::new(right),
                span: self.span_from(start),
            }
        } else {
            self.unary()?
        };
        while let Some((prec, op)) = self.binary_op(no_in) {
            // Left-associative operators recurse at `prec + 1`; `**` recurses at its own level.
            if prec < min_prec {
                break;
            }
            if prec == 12 && matches!(left, Expr::Unary { .. } | Expr::Await(..)) {
                return Err(self.err(left.span(), "unary expression before '**' needs parentheses"));
            }
            self.advance()?;
            let right = if prec == 12 {
                self.binary(12, no_in)?
            } else {
                self.binary(prec + 1, no_in)?
            };
            left = match op {
                Ok(op) => Expr::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span: self.span_from(start),
                },
                Err(op) => {
                    // `??` cannot mix with `&&`/`||` without parentheses.
                    let mixes = |e: &Expr, other: LogicalOp| matches!(e, Expr::Logical { op, .. } if *op != other && (*op == LogicalOp::Nullish || other == LogicalOp::Nullish));
                    if mixes(&left, op) || mixes(&right, op) {
                        return Err(self.err(start, "cannot mix '??' with '&&' or '||' without parentheses"));
                    }
                    Expr::Logical {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                        span: self.span_from(start),
                    }
                }
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> PResult<Expr> {
        self.guard()?;
        if self.pending_primary.is_some() {
            return self.postfix();
        }
        let start = self.tok.span;
        let op = match &self.tok.kind {
            TokenKind::Punct(Punct::Bang) => Some(UnaryOp::Not),
            TokenKind::Punct(Punct::Tilde) => Some(UnaryOp::BitNot),
            TokenKind::Punct(Punct::Plus) => Some(UnaryOp::Plus),
            TokenKind::Punct(Punct::Minus) => Some(UnaryOp::Minus),
            TokenKind::Ident { name, escaped: false } => match name.as_str() {
                "typeof" => Some(UnaryOp::TypeOf),
                "void" => Some(UnaryOp::Void),
                "delete" => Some(UnaryOp::Delete),
                _ => None,
            },
            _ => None,
        };
        if let Some(op) = op {
            self.advance()?;
            let arg = self.unary()?;
            if op == UnaryOp::Delete && self.ctx.strict && matches!(strip_parens(&arg), Expr::Ident(..)) {
                return Err(self.err(start, "cannot delete an unqualified name in strict mode"));
            }
            if op == UnaryOp::Delete
                && let Expr::Member { prop: MemberProp::Private(_), .. } = strip_parens(&arg)
            {
                return Err(self.err(start, "cannot delete a private field"));
            }
            return Ok(Expr::Unary {
                op,
                arg: Box::new(arg),
                span: self.span_from(start),
            });
        }
        if self.is(Punct::PlusPlus) || self.is(Punct::MinusMinus) {
            let op = if self.is(Punct::PlusPlus) { UpdateOp::Inc } else { UpdateOp::Dec };
            self.advance()?;
            let arg = self.unary()?;
            if !self.is_simple_target(&arg) {
                return Err(self.err(arg.span(), "invalid update target"));
            }
            return Ok(Expr::Update {
                op,
                prefix: true,
                arg: Box::new(arg),
                span: self.span_from(start),
            });
        }
        if self.is_word("await") && self.await_is_operator() {
            if self.ctx.in_class_field {
                return Err(self.err(start, "'await' is not allowed here"));
            }
            if self.tok_has_escape() {
                return Err(self.err(start, "'await' may not contain escapes"));
            }
            self.advance()?;
            let arg = self.unary()?;
            return Ok(Expr::Await(Box::new(arg), self.span_from(start)));
        }
        self.postfix()
    }

    fn await_is_operator(&self) -> bool {
        self.ctx.await_kw || (self.module && !self.ctx.in_function)
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let start = self.pending_primary.as_ref().map(|e| e.span()).unwrap_or(self.tok.span);
        let expr = self.lhs_expression()?;
        if (self.is(Punct::PlusPlus) || self.is(Punct::MinusMinus)) && !self.tok.newline_before {
            if !self.is_simple_target(&expr) {
                return Err(self.err(expr.span(), "invalid update target"));
            }
            let op = if self.is(Punct::PlusPlus) { UpdateOp::Inc } else { UpdateOp::Dec };
            self.advance()?;
            return Ok(Expr::Update {
                op,
                prefix: false,
                arg: Box::new(expr),
                span: self.span_from(start),
            });
        }
        Ok(expr)
    }

    /// LeftHandSideExpression: member access, calls, `new`, optional chains.
    fn lhs_expression(&mut self) -> PResult<Expr> {
        let pending = self.pending_primary.take();
        let start = pending.as_ref().map(|e| e.span()).unwrap_or(self.tok.span);
        let mut expr = if let Some(e) = pending {
            e
        } else if self.is_word("new") {
            self.new_expression()?
        } else if self.is_word("super") {
            self.super_expr()?
        } else if self.is_word("import") {
            self.import_expr()?
        } else {
            self.primary()?
        };
        let mut in_chain = false;
        loop {
            if self.eat(Punct::Dot)? {
                let prop = self.member_name()?;
                expr = Expr::Member { object: Box::new(expr), prop, optional: false, span: self.span_from(start) };
            } else if self.is(Punct::QuestionDot) {
                self.advance()?;
                in_chain = true;
                if self.is(Punct::LParen) {
                    let args = self.arguments()?;
                    expr = Expr::Call { callee: Box::new(expr), args, optional: true, span: self.span_from(start) };
                } else if self.eat(Punct::LBracket)? {
                    let e = self.expression(false)?;
                    self.expect(Punct::RBracket)?;
                    expr = Expr::Member { object: Box::new(expr), prop: computed_member_prop(e), optional: true, span: self.span_from(start) };
                } else if matches!(self.tok.kind, TokenKind::Template { .. }) {
                    return Err(self.err(self.tok.span, "tagged template in an optional chain"));
                } else {
                    let prop = self.member_name()?;
                    expr = Expr::Member { object: Box::new(expr), prop, optional: true, span: self.span_from(start) };
                }
            } else if self.eat(Punct::LBracket)? {
                let e = self.expression(false)?;
                self.expect(Punct::RBracket)?;
                expr = Expr::Member { object: Box::new(expr), prop: computed_member_prop(e), optional: false, span: self.span_from(start) };
            } else if self.is(Punct::LParen) {
                let args = self.arguments()?;
                expr = Expr::Call { callee: Box::new(expr), args, optional: false, span: self.span_from(start) };
            } else if matches!(self.tok.kind, TokenKind::Template { .. }) {
                if in_chain {
                    return Err(self.err(self.tok.span, "tagged template in an optional chain"));
                }
                let (quasis, exprs) = self.template(true)?;
                expr = Expr::TaggedTemplate { tag: Box::new(expr), quasis: quasis.into(), exprs: exprs.into(), span: self.span_from(start) };
            } else {
                break;
            }
        }
        if in_chain {
            expr = Expr::OptionalChain(Box::new(expr), self.span_from(start));
        }
        Ok(expr)
    }

    fn member_name(&mut self) -> PResult<MemberProp> {
        if let TokenKind::PrivateName(n) = &self.tok.kind {
            let n = n.clone();
            self.advance()?;
            return Ok(MemberProp::Private(n));
        }
        Ok(MemberProp::Ident(self.identifier_name()?))
    }

    fn new_expression(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        self.advance()?; // new
        if self.eat(Punct::Dot)? {
            if !self.is_word("target") {
                return Err(self.unexpected("expected 'target' after 'new.'"));
            }
            self.advance()?;
            if !self.ctx.allow_new_target {
                return Err(self.err(start, "'new.target' outside of a function"));
            }
            return Ok(Expr::NewTarget(self.span_from(start)));
        }
        // `new import.meta` is a MemberExpression (a TypeError when it runs); `new import(x)`
        // and the other `import.` forms are calls, which `new` cannot take.
        let import_at = self.is_word("import").then_some(self.tok.span);
        if let Some(at) = import_at
            && !self.peek()?.is_punct(Punct::Dot)
        {
            return Err(self.err(at, "cannot use 'new' with 'import'"));
        }
        // The callee: a member expression without calls.
        let mut callee = if self.is_word("new") {
            self.new_expression()?
        } else if self.is_word("super") {
            self.super_expr()?
        } else if import_at.is_some() {
            self.import_expr()?
        } else {
            self.primary()?
        };
        if let Some(at) = import_at
            && !matches!(callee, Expr::ImportMeta(_))
        {
            return Err(self.err(at, "cannot use 'new' with 'import'"));
        }
        loop {
            if self.eat(Punct::Dot)? {
                let prop = self.member_name()?;
                callee = Expr::Member { object: Box::new(callee), prop, optional: false, span: self.span_from(start) };
            } else if self.eat(Punct::LBracket)? {
                let e = self.expression(false)?;
                self.expect(Punct::RBracket)?;
                callee = Expr::Member { object: Box::new(callee), prop: computed_member_prop(e), optional: false, span: self.span_from(start) };
            } else if matches!(self.tok.kind, TokenKind::Template { .. }) {
                let (quasis, exprs) = self.template(true)?;
                callee = Expr::TaggedTemplate { tag: Box::new(callee), quasis: quasis.into(), exprs: exprs.into(), span: self.span_from(start) };
            } else if self.is(Punct::QuestionDot) {
                return Err(self.err(self.tok.span, "optional chain in a 'new' expression"));
            } else {
                break;
            }
        }
        let args = if self.is(Punct::LParen) { self.arguments()? } else { Vec::new() };
        Ok(Expr::New { callee: Box::new(callee), args, span: self.span_from(start) })
    }

    fn super_expr(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        self.advance()?;
        if self.is(Punct::LParen) {
            if !self.ctx.allow_super_call {
                return Err(self.err(start, "'super()' is only valid in a derived class constructor"));
            }
        } else if self.is(Punct::Dot) || self.is(Punct::LBracket) {
            if !self.ctx.allow_super_prop {
                return Err(self.err(start, "'super' property access is only valid in methods"));
            }
        } else {
            return Err(self.err(start, "'super' must be followed by a call or property access"));
        }
        Ok(Expr::Super(start))
    }

    fn import_expr(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        self.advance()?;
        let mut source_phase = false;
        let mut defer_phase = false;
        if self.eat(Punct::Dot)?
            && !{
                // `import.source(x)` / `import.defer(x)`: the phase call forms.
                source_phase = self.is_word("source");
                defer_phase = self.is_word("defer");
                if source_phase || defer_phase {
                    self.advance()?;
                }
                source_phase || defer_phase
            }
        {
            if !self.is_word("meta") {
                return Err(self.unexpected("expected 'meta' after 'import.'"));
            }
            self.advance()?;
            if !self.module {
                return Err(self.err(start, "'import.meta' is only valid in modules"));
            }
            return Ok(Expr::ImportMeta(self.span_from(start)));
        }
        self.expect(Punct::LParen)?;
        let source = self.assignment(false)?;
        let mut options = None;
        if self.eat(Punct::Comma)? && !self.is(Punct::RParen) {
            options = Some(Box::new(self.assignment(false)?));
            self.eat(Punct::Comma)?;
        }
        self.expect(Punct::RParen)?;
        Ok(Expr::ImportCall {
            source: Box::new(source),
            options,
            source_phase,
            defer_phase,
            span: self.span_from(start),
        })
    }

    fn arguments(&mut self) -> PResult<Vec<ArrayElem>> {
        self.expect(Punct::LParen)?;
        let mut args = Vec::new();
        while !self.eat(Punct::RParen)? {
            if self.eat(Punct::Ellipsis)? {
                args.push(ArrayElem::Spread(self.assignment(false)?));
            } else {
                let e = self.assignment(false)?;
                self.check_no_cover_init(&e)?;
                args.push(ArrayElem::Expr(e));
            }
            if !self.is(Punct::RParen) {
                self.expect(Punct::Comma)?;
            }
        }
        Ok(args)
    }

    fn primary(&mut self) -> PResult<Expr> {
        self.guard()?;
        let start = self.tok.span;
        // Matched by reference: the token's strings move into the AST from the token that
        // `advance` hands back, so a primary expression copies no text.
        match &self.tok.kind {
            TokenKind::Number(n) => {
                let n = *n;
                self.check_legacy_octal_number()?;
                self.advance()?;
                Ok(Expr::Number(n, start))
            }
            TokenKind::BigInt(_) => match self.advance()?.kind {
                TokenKind::BigInt(b) => Ok(Expr::BigInt(b, start)),
                _ => Err(self.err(start, "expected BigInt")),
            },
            TokenKind::Str { legacy_octal, .. } => {
                if *legacy_octal && self.ctx.strict {
                    return Err(self.err(start, "octal escapes are not allowed in strict mode"));
                }
                match self.advance()?.kind {
                    TokenKind::Str { value, .. } => Ok(Expr::Str(value, start)),
                    _ => Err(self.err(start, "expected string")),
                }
            }
            TokenKind::Template { .. } => {
                let (quasis, exprs) = self.template(false)?;
                Ok(Expr::Template { quasis: quasis.into(), exprs, span: self.span_from(start) })
            }
            TokenKind::Punct(Punct::Slash | Punct::SlashEq) => {
                self.peeked = None;
                let tok = self.tok.clone();
                let re = self.lexer.rescan_regex(&tok)?;
                self.tok = re;
                let TokenKind::RegExp(re) = std::mem::replace(&mut self.tok.kind, TokenKind::Eof) else {
                    return Err(self.err(start, "expected regular expression"));
                };
                let (pattern, flags) = *re;
                // Early error (ES 13.2.7.2): the body and flags must form a valid pattern.
                if let Err(msg) = validate_regexp(&pattern, &flags) {
                    return Err(self.err(start, format!("Invalid regular expression: /{pattern}/{flags}: {msg}")));
                }
                self.advance()?;
                Ok(Expr::RegExp { pattern: pattern.into(), flags: flags.into(), span: self.span_from(start) })
            }
            TokenKind::Punct(Punct::LParen) => {
                self.advance()?;
                let e = self.expression(false)?;
                self.expect(Punct::RParen)?;
                Ok(Expr::Paren(Box::new(e), self.span_from(start)))
            }
            TokenKind::Punct(Punct::LBracket) => self.array_literal(),
            TokenKind::Punct(Punct::LBrace) => self.object_literal(),
            TokenKind::Punct(Punct::At) => {
                let decorators = self.decorators()?;
                Ok(Expr::Class(Box::new(self.class_inner(false, true, decorators)?)))
            }
            TokenKind::Ident { name, escaped } => {
                let kw: &'static str = if *escaped {
                    ""
                } else {
                    ["function", "class", "this", "null", "true", "false", "async"]
                        .into_iter()
                        .find(|k| *k == name.as_str())
                        .unwrap_or("")
                };
                {
                    match kw {
                        "function" => return Ok(Expr::Function(Box::new(self.function(false, false, false)?))),
                        "class" => return Ok(Expr::Class(Box::new(self.class(false)?))),
                        "this" => {
                            self.advance()?;
                            return Ok(Expr::This(start));
                        }
                        "null" => {
                            self.advance()?;
                            return Ok(Expr::Null(start));
                        }
                        "true" | "false" => {
                            self.advance()?;
                            return Ok(Expr::Bool(kw == "true", start));
                        }
                        "async" => {
                            let next = self.peek()?;
                            if next.is_word("function") && !next.newline_before {
                                self.advance()?;
                                let mut f = self.function(true, false, false)?;
                                f.span = self.span_from(start);
                                return Ok(Expr::Function(Box::new(f)));
                            }
                        }
                        _ => {}
                    }
                }
                let TokenKind::Ident { name, .. } = &self.tok.kind else {
                    return Err(self.err(start, "expected identifier"));
                };
                if self.is_reserved(name) {
                    return Err(self.err(start, format!("unexpected reserved word '{}'", name.as_str())));
                }
                if self.ctx.in_class_field && name == "arguments" {
                    return Err(self.err(start, "'arguments' is not allowed in class field initializers"));
                }
                match self.advance()?.kind {
                    TokenKind::Ident { name, .. } => Ok(Expr::Ident(name, start)),
                    _ => Err(self.err(start, "expected identifier")),
                }
            }
            TokenKind::PrivateName(_) => Err(self.unexpected("unexpected private name")),
            TokenKind::RegExp(_) | TokenKind::Punct(_) | TokenKind::Eof => Err(self.unexpected("unexpected token")),
        }
    }

    fn template(&mut self, tagged: bool) -> PResult<(Vec<TemplatePart>, Vec<Expr>)> {
        let mut quasis = Vec::new();
        let mut exprs = Vec::new();
        loop {
            if !matches!(self.tok.kind, TokenKind::Template { .. }) {
                return Err(self.unexpected("expected template"));
            }
            let TokenKind::Template { text, tail } = std::mem::replace(&mut self.tok.kind, TokenKind::Eof) else {
                unreachable!()
            };
            let (cooked, raw) = *text;
            if cooked.is_none() && !tagged {
                return Err(self.err(self.tok.span, "invalid escape sequence in template"));
            }
            quasis.push(TemplatePart { cooked, raw });
            if tail {
                self.advance()?;
                break;
            }
            self.advance()?;
            exprs.push(self.expression(false)?);
            if !self.is(Punct::RBrace) {
                return Err(self.unexpected("expected '}' in template"));
            }
            let brace = self.tok.clone();
            self.peeked = None;
            self.tok = self.lexer.rescan_template_continuation(&brace)?;
        }
        Ok((quasis, exprs))
    }

    fn array_literal(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        self.advance()?;
        let mut elems = Vec::new();
        while !self.eat(Punct::RBracket)? {
            if self.eat(Punct::Comma)? {
                elems.push(None);
                continue;
            }
            let spread = self.eat(Punct::Ellipsis)?;
            let e = if spread {
                ArrayElem::Spread(self.assignment(false)?)
            } else {
                ArrayElem::Expr(self.assignment(false)?)
            };
            elems.push(Some(e));
            if !self.is(Punct::RBracket) {
                self.expect(Punct::Comma)?;
                if spread && self.is(Punct::RBracket) {
                    self.spread_trailing_comma.push(start.start);
                }
            }
        }
        Ok(Expr::Array(elems, self.span_from(start)))
    }

    fn object_literal(&mut self) -> PResult<Expr> {
        let start = self.tok.span;
        self.advance()?;
        let mut props = Vec::new();
        while !self.eat(Punct::RBrace)? {
            if self.eat(Punct::Ellipsis)? {
                props.push(ObjectProp::Spread(self.assignment(false)?));
                // `{...rest,}` is a fine literal but no pattern: remember the comma.
                if self.is(Punct::Comma) && self.peek()?.is_punct(Punct::RBrace) {
                    self.spread_trailing_comma.push(start.start);
                }
            } else {
                // A second `__proto__: v` is an early error only if this stays an object
                // literal (`check_no_cover_init`); as an assignment pattern it is fine.
                props.push(self.object_property()?);
            }
            if !self.is(Punct::RBrace) {
                self.expect(Punct::Comma)?;
            }
        }
        Ok(Expr::Object(props, self.span_from(start)))
    }

    fn object_property(&mut self) -> PResult<ObjectProp> {
        let start = self.tok.span;
        let mut is_async = false;
        let mut is_generator = false;
        let mut kind = MethodKind::Method;

        let next = self.peek()?;
        let next_is_key = !(next.is_punct(Punct::LParen) || next.is_punct(Punct::Comma) || next.is_punct(Punct::RBrace) || next.is_punct(Punct::Colon) || next.is_punct(Punct::Eq));
        if self.is_word("async") && next_is_key && !next.newline_before {
            self.advance()?;
            is_async = true;
        } else if (self.is_word("get") || self.is_word("set")) && next_is_key {
            kind = if self.is_word("get") { MethodKind::Get } else { MethodKind::Set };
            self.advance()?;
        }
        if kind == MethodKind::Method && self.eat(Punct::Star)? {
            is_generator = true;
        }

        let key_tok = self.tok.clone();
        let key = self.property_key()?;
        if self.is(Punct::LParen) {
            let func = self.function_rest(start, is_async, is_generator, true)?;
            check_accessor_params(kind, &func).map_err(|m| self.err(key_tok.span, m))?;
            return Ok(ObjectProp::Method { key, func: Box::new(func), kind });
        }
        if is_async || is_generator || kind != MethodKind::Method {
            return Err(self.unexpected("expected '('"));
        }
        if self.eat(Punct::Colon)? {
            let v = self.assignment(false)?;
            return Ok(ObjectProp::KeyValue(key, v));
        }
        // Shorthand `{ a }` or cover-grammar `{ a = 1 }`.
        let PropKey::Ident(name) = key else {
            return Err(self.unexpected("expected ':'"));
        };
        if matches!(key_tok.kind, TokenKind::Ident { .. }) && self.is_reserved(&name) {
            return Err(self.err(key_tok.span, format!("unexpected reserved word '{}'", name.as_str())));
        }
        let init = if self.eat(Punct::Eq)? {
            Some(Box::new(self.assignment(false)?))
        } else {
            None
        };
        Ok(ObjectProp::Shorthand(name, init, key_tok.span))
    }

    // -----------------------------------------------------------------------
    // Expression to pattern conversion

    fn is_simple_target(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => !(self.ctx.strict && (n == "eval" || n == "arguments")),
            Expr::Member { .. } => true,
            Expr::Paren(inner, _) => self.is_simple_target(inner),
            // Annex B: calls as assignment targets are a runtime ReferenceError in sloppy code.
            Expr::Call { optional: false, .. } => !self.ctx.strict,
            _ => false,
        }
    }

    fn expr_to_pattern(&self, mut e: Expr, binding: bool) -> PResult<Pattern> {
        match &mut e {
            Expr::Ident(n, s) => {
                let (n, s) = (std::mem::take(n), *s);
                if self.ctx.strict && (n == "eval" || n == "arguments") {
                    return Err(self.err(s, format!("cannot assign to '{}' in strict mode", n.as_str())));
                }
                Ok(Pattern::Ident(n, s))
            }
            Expr::Member { optional: false, .. } if !binding => Ok(Pattern::Expr(Box::new(e))),
            Expr::Call { optional: false, .. } if !binding && !self.ctx.strict => Ok(Pattern::Expr(Box::new(e))),
            Expr::Paren(inner, s) => match &**inner {
                Expr::Object(..) | Expr::Array(..) => Err(self.err(*s, "invalid destructuring target")),
                _ => self.expr_to_pattern(inner.take(), binding),
            },
            Expr::Array(elems, span) => {
                let (elems, span) = (std::mem::take(elems), *span);
                let mut out = Vec::new();
                let mut rest = None;
                let n = elems.len();
                for (i, el) in elems.into_iter().enumerate() {
                    match el {
                        None => out.push(None),
                        Some(ArrayElem::Spread(e)) => {
                            if i + 1 != n || self.spread_trailing_comma.contains(&span.start) {
                                return Err(self.err(span, "rest element must be last"));
                            }
                            if matches!(e, Expr::Assign { .. }) {
                                return Err(self.err(span, "rest element may not have a default"));
                            }
                            rest = Some(Box::new(self.expr_to_pattern(e, binding)?));
                        }
                        Some(ArrayElem::Expr(e)) => out.push(Some(self.expr_to_elem(e, binding)?)),
                    }
                }
                Ok(Pattern::Array { elems: out, rest, span })
            }
            Expr::Object(props, span) => {
                let (props, span) = (std::mem::take(props), *span);
                let mut out = Vec::new();
                let mut rest = None;
                let n = props.len();
                for (i, p) in props.into_iter().enumerate() {
                    match p {
                        ObjectProp::Shorthand(name, init, s) => {
                            if self.ctx.strict && (name == "eval" || name == "arguments") {
                                return Err(self.err(s, format!("cannot assign to '{}' in strict mode", name.as_str())));
                            }
                            out.push(ObjectPatternProp {
                                key: PropKey::Ident(name.clone()),
                                value: Pattern::Ident(name, s),
                                default: init,
                                shorthand: true,
                            });
                        }
                        ObjectProp::KeyValue(key, v) => {
                            let el = self.expr_to_elem(v, binding)?;
                            out.push(ObjectPatternProp { key, value: el.target, default: el.default, shorthand: false });
                        }
                        ObjectProp::Spread(e) => {
                            if i + 1 != n || self.spread_trailing_comma.contains(&span.start) {
                                return Err(self.err(span, "rest element must be last"));
                            }
                            let p = self.expr_to_pattern(e, binding)?;
                            if !matches!(p, Pattern::Ident(..) | Pattern::Expr(..)) {
                                return Err(self.err(span, "invalid rest element"));
                            }
                            rest = Some(Box::new(p));
                        }
                        ObjectProp::Method { .. } => return Err(self.err(span, "invalid destructuring target")),
                    }
                }
                Ok(Pattern::Object { props: out, rest, span })
            }
            Expr::Assign { .. } => Err(self.err(e.span(), "invalid destructuring target")),
            other => Err(self.err(other.span(), "invalid assignment target")),
        }
    }

    fn expr_to_elem(&self, mut e: Expr, binding: bool) -> PResult<PatternElem> {
        if let Expr::Assign { op: AssignOp::Assign, target, value, span } = &mut e {
            let target = std::mem::replace(&mut **target, Pattern::Ident(Name::default(), *span));
            let value = std::mem::replace(value, Box::new(Expr::Null(*span)));
            return Ok(PatternElem { target, default: Some(value) });
        }
        Ok(PatternElem { target: self.expr_to_pattern(e, binding)?, default: None })
    }

    /// `{ a = 1 }` and a repeated `__proto__: v` are only valid when the literal ends up
    /// as a pattern.
    fn check_no_cover_init(&self, e: &Expr) -> PResult<()> {
        match e {
            Expr::Object(props, span) => {
                let protos = props
                    .iter()
                    .filter(|p| {
                        matches!(p, ObjectProp::KeyValue(PropKey::Ident(n), _) if n == "__proto__")
                            || matches!(p, ObjectProp::KeyValue(PropKey::Str(n), _) if n == "__proto__")
                    })
                    .count();
                if protos > 1 {
                    return Err(self.err(*span, "duplicate __proto__ property"));
                }
                for p in props {
                    match p {
                        ObjectProp::Shorthand(_, Some(_), s) => {
                            return Err(self.err(*s, "shorthand property initializer outside a pattern"));
                        }
                        ObjectProp::KeyValue(_, v) | ObjectProp::Spread(v) => self.check_no_cover_init(v)?,
                        _ => {}
                    }
                }
                Ok(())
            }
            Expr::Array(elems, _) => {
                for el in elems.iter().flatten() {
                    match el {
                        ArrayElem::Expr(v) | ArrayElem::Spread(v) => self.check_no_cover_init(v)?,
                    }
                }
                Ok(())
            }
            Expr::Paren(inner, _) => self.check_no_cover_init(inner),
            _ => Ok(()),
        }
    }
    fn check_block_decls(&self, body: &[Stmt]) -> PResult<()> {
        let refs: Vec<&Stmt> = body.iter().collect();
        self.check_block_decls_refs(&refs)
    }

    fn check_block_decls_refs(&self, body: &[&Stmt]) -> PResult<()> {
        use std::collections::HashSet;
        let mut lex_all = HashSet::new();
        let mut lex_strict = HashSet::new();
        let mut plain_fns: HashSet<String> = HashSet::new();
        let mut lex_tmp = Vec::new();
        for stmt in body {
            match stmt {
                Stmt::Var(vd) if !matches!(vd.kind, VarKind::Var) => {
                    lex_tmp.clear();
                    for d in &vd.decls {
                        collect_pattern_names(&d.target, &mut lex_tmp);
                    }
                    for (name, span) in &lex_tmp {
                        if !lex_all.insert(name.clone()) {
                            return Err(self.err(*span, format!("Identifier '{}' has already been declared", name.as_str())));
                        }
                        lex_strict.insert(name.clone());
                    }
                }
                Stmt::Class(cls) => {
                    if let Some(ref name) = cls.name {
                        if !lex_all.insert(name.clone()) {
                            return Err(self.err(cls.span, format!("Identifier '{}' has already been declared", name.as_str())));
                        }
                        lex_strict.insert(name.clone());
                    }
                }
                Stmt::Function(f) => {
                    if let Some(ref name) = f.name {
                        let plain = !f.is_async && !f.is_generator;
                        if !lex_all.insert(name.clone()) {
                            // B.3.2.4: sloppy blocks may repeat plain function declarations.
                            if !(plain && !self.ctx.strict && plain_fns.contains(name.as_str())) {
                                return Err(self.err(f.span, format!("Identifier '{}' has already been declared", name.as_str())));
                            }
                        }
                        if plain {
                            plain_fns.insert(name.to_string());
                        } else {
                            plain_fns.remove(name.as_str());
                        }
                        lex_strict.insert(name.clone());
                    }
                }
                _ => {}
            }
        }
        let mut vars = Vec::new();
        for stmt in body {
            collect_stmt_var_names(stmt, &mut vars);
        }
        for (name, span) in vars {
            if lex_strict.contains(&name) {
                return Err(self.err(span, format!("Identifier '{}' has already been declared", name.as_str())));
            }
        }
        Ok(())
    }

    /// Module early errors (§16.2.1.1): no exported name twice, and every name in a local
    /// `export { x }` is declared in the module (a global such as `Number` is not).
    fn check_module_exports(&self, body: &[Stmt]) -> PResult<()> {
        use std::collections::HashSet;
        // Every top-level declared name: imports, lexical and var declarations (var names
        // nested in blocks included), functions and classes.
        let mut declared: HashSet<Name> = HashSet::new();
        let mut names = Vec::new();
        for stmt in body {
            collect_stmt_var_names(stmt, &mut names);
            let inner = match stmt {
                Stmt::Import(imp) => {
                    for spec in &imp.specifiers {
                        match spec {
                            ImportSpecifier::Default(n) | ImportSpecifier::Namespace(n) | ImportSpecifier::Named { local: n, .. } => {
                                declared.insert(n.clone().into());
                            }
                        }
                    }
                    continue;
                }
                Stmt::Export(exp) => match &**exp {
                    ExportDecl::Decl(inner, _) | ExportDecl::Default(inner, _) => inner,
                    _ => continue,
                },
                other => other,
            };
            stmt_declared_names(inner, &mut names);
        }
        declared.extend(names.into_iter().map(|(n, _)| n));
        let mut exported: HashSet<String> = HashSet::new();
        let mut add = |name: &str, span: Span| -> PResult<()> {
            if !exported.insert(name.to_string()) {
                return Err(self.err(span, format!("Duplicate export of '{name}'")));
            }
            Ok(())
        };
        for stmt in body {
            let Stmt::Export(exp) = stmt else { continue };
            match &**exp {
                ExportDecl::Decl(inner, span) => {
                    let mut own = Vec::new();
                    stmt_declared_names(inner, &mut own);
                    if let Stmt::Var(vd) = inner
                        && matches!(vd.kind, VarKind::Var)
                    {
                        for d in &vd.decls {
                            collect_pattern_names(&d.target, &mut own);
                        }
                    }
                    for (n, _) in own {
                        add(&n, *span)?;
                    }
                }
                ExportDecl::Default(_, span) => add("default", *span)?,
                ExportDecl::Named { specifiers, source, span } => {
                    for (local, exported_name) in specifiers {
                        add(exported_name, *span)?;
                        if source.is_none() && !declared.contains(local.as_str()) {
                            return Err(self.err(*span, format!("Export '{local}' is not defined in module")));
                        }
                    }
                }
                ExportDecl::All { alias: Some(a), span, .. } => add(a, *span)?,
                ExportDecl::All { .. } => {}
            }
        }
        Ok(())
    }

    fn check_top_level_decls(
        &self,
        body: &[Stmt],
        params: &[(Name, Span)],
        _fallback_span: Span,
    ) -> PResult<()> {
        use std::collections::HashSet;
        let mut top_lex = HashSet::new();
        let mut lex_tmp = Vec::new();
        let push_lex = |name: &str, span: Span, set: &mut HashSet<String>| -> PResult<()> {
            if !set.insert(name.to_string()) {
                return Err(self.err(span, format!("Identifier '{name}' has already been declared")));
            }
            Ok(())
        };
        for stmt in body {
            let inner = match stmt {
                Stmt::Export(exp) => match &**exp {
                    ExportDecl::Decl(inner, _) => Some(inner),
                    ExportDecl::Default(inner, _) => Some(inner),
                    _ => None,
                },
                other => Some(other),
            };
            if self.module
                && let Stmt::Import(imp) = stmt
            {
                for spec in &imp.specifiers {
                    let local = match spec {
                        ImportSpecifier::Default(n)
                        | ImportSpecifier::Namespace(n)
                        | ImportSpecifier::Named { local: n, .. } => n,
                    };
                    push_lex(local, imp.span, &mut top_lex)?;
                }
            }
            if let Some(s) = inner {
                match s {
                    Stmt::Var(vd) if !matches!(vd.kind, VarKind::Var) => {
                        lex_tmp.clear();
                        for d in &vd.decls {
                            collect_pattern_names(&d.target, &mut lex_tmp);
                        }
                        for (name, span) in &lex_tmp {
                            push_lex(name, *span, &mut top_lex)?;
                        }
                    }
                    Stmt::Class(cls) => {
                        if let Some(ref name) = cls.name {
                            push_lex(name, cls.span, &mut top_lex)?;
                        }
                    }
                    Stmt::Function(f) if self.module => {
                        if let Some(ref name) = f.name {
                            push_lex(name, f.span, &mut top_lex)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        if top_lex.is_empty() {
            return Ok(());
        }
        for (p, span) in params {
            if top_lex.contains(p.as_str()) {
                return Err(self.err(*span, format!("Identifier '{}' has already been declared", p.as_str())));
            }
        }
        let mut vars = Vec::new();
        for stmt in body {
            collect_stmt_var_names(stmt, &mut vars);
            if !self.module
                && let Stmt::Function(f) = stmt
                && let Some(ref name) = f.name
            {
                vars.push((name.clone(), f.span));
            }
        }
        for (name, span) in vars {
            if top_lex.contains(name.as_str()) {
                return Err(self.err(span, format!("Identifier '{}' has already been declared", name.as_str())));
            }
        }
        Ok(())
    }
}

fn collect_stmt_var_names(stmt: &Stmt, out: &mut Vec<(Name, Span)>) {
    match stmt {
        Stmt::Var(vd) if matches!(vd.kind, VarKind::Var) => {
            for d in &vd.decls {
                collect_pattern_names(&d.target, out);
            }
        }
        Stmt::Export(exp) => {
            if let ExportDecl::Decl(inner, _) = &**exp {
                collect_stmt_var_names(inner, out);
            }
        }
        Stmt::Block(stmts, _) => {
            for s in stmts {
                collect_stmt_var_names(s, out);
            }
        }
        Stmt::If { cons, alt, .. } => {
            collect_stmt_var_names(cons, out);
            if let Some(a) = alt {
                collect_stmt_var_names(a, out);
            }
        }
        Stmt::Labeled { body, .. }
        | Stmt::With { body, .. }
        | Stmt::While { body, .. }
        | Stmt::DoWhile { body, .. } => collect_stmt_var_names(body, out),
        Stmt::Switch { cases, .. } => {
            for c in cases {
                for s in &c.body {
                    collect_stmt_var_names(s, out);
                }
            }
        }
        Stmt::Try { block, handler, finalizer, .. } => {
            for s in block {
                collect_stmt_var_names(s, out);
            }
            if let Some(h) = handler {
                for s in &h.body {
                    collect_stmt_var_names(s, out);
                }
            }
            if let Some(fin) = finalizer {
                for s in fin {
                    collect_stmt_var_names(s, out);
                }
            }
        }
        Stmt::For { init, body, .. } => {
            if let Some(ForInit::Var(vd)) = init
                && matches!(vd.kind, VarKind::Var)
            {
                for d in &vd.decls {
                    collect_pattern_names(&d.target, out);
                }
            }
            collect_stmt_var_names(body, out);
        }
        Stmt::ForIn { left, body, .. } | Stmt::ForOf { left, body, .. } => {
            if let ForHead::Var(VarKind::Var, pat) = left {
                collect_pattern_names(pat, out);
            }
            collect_stmt_var_names(body, out);
        }
        _ => {}
    }
}

fn strip_parens(e: &Expr) -> &Expr {
    match e {
        Expr::Paren(inner, _) => strip_parens(inner),
        other => other,
    }
}

fn check_accessor_params(kind: MethodKind, f: &Function) -> Result<(), &'static str> {
    match kind {
        MethodKind::Get if !f.params.is_empty() => Err("a getter takes no parameters"),
        MethodKind::Set if f.params.len() != 1 || f.params[0].rest => Err("a setter takes exactly one parameter"),
        _ => Ok(()),
    }
}

fn collect_pattern_names(p: &Pattern, out: &mut Vec<(Name, Span)>) {
    match p {
        Pattern::Ident(n, s) => out.push((n.clone(), *s)),
        Pattern::Object { props, rest, .. } => {
            for prop in props {
                collect_pattern_names(&prop.value, out);
            }
            if let Some(r) = rest {
                collect_pattern_names(r, out);
            }
        }
        Pattern::Array { elems, rest, .. } => {
            for el in elems.iter().flatten() {
                collect_pattern_names(&el.target, out);
            }
            if let Some(r) = rest {
                collect_pattern_names(r, out);
            }
        }
        Pattern::Expr(_) => {}
    }
}

fn has_duplicate_params(params: &[Param]) -> bool {
    let mut names = Vec::new();
    for p in params {
        collect_pattern_names(&p.pattern, &mut names);
    }
    if names.len() <= 16 {
        return names.iter().enumerate().any(|(i, (n, _))| names[..i].iter().any(|(m, _)| m == n));
    }
    let mut seen = std::collections::HashSet::new();
    names.into_iter().any(|(n, _)| !seen.insert(n))
}

/// Arrow parameters may not contain `yield`/`await` expressions.
fn params_contain_yield_or_await(params: &[Param], yield_kw: bool, await_kw: bool) -> bool {
    fn expr_has(e: &Expr, y: bool, a: bool) -> bool {
        match e {
            Expr::Yield { .. } => y,
            Expr::Await(..) => a,
            Expr::Paren(i, _) | Expr::Unary { arg: i, .. } | Expr::Update { arg: i, .. } => expr_has(i, y, a),
            Expr::Binary { .. } | Expr::Logical { .. } => {
                let mut cur = e;
                while let Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } = cur {
                    if expr_has(right, y, a) {
                        return true;
                    }
                    cur = left;
                }
                expr_has(cur, y, a)
            }
            Expr::Assign { value, .. } => expr_has(value, y, a),
            Expr::Conditional { test, cons, alt, .. } => expr_has(test, y, a) || expr_has(cons, y, a) || expr_has(alt, y, a),
            Expr::Sequence(list, _) => list.iter().any(|x| expr_has(x, y, a)),
            Expr::Call { callee, args, .. } | Expr::New { callee, args, .. } => {
                expr_has(callee, y, a) || args.iter().any(|x| matches!(x, ArrayElem::Expr(e) | ArrayElem::Spread(e) if expr_has(e, y, a)))
            }
            Expr::Member { object, .. } => expr_has(object, y, a),
            // Under [+Await] (an async arrow head read as a call first), `await` is no
            // identifier: neither a reference nor a nested arrow's parameter.
            Expr::Ident(n, _) => a && n == "await",
            Expr::Arrow(f) if a => f.params.iter().any(|p| {
                let mut names = Vec::new();
                collect_pattern_names(&p.pattern, &mut names);
                names.iter().any(|(n, _)| n == "await")
                    || p.default.as_ref().is_some_and(|d| expr_has(d, y, a))
            }),
            _ => false,
        }
    }
    params.iter().any(|p| p.default.as_ref().is_some_and(|d| expr_has(d, yield_kw, await_kw)))
}

/// True when a pattern assigns to a member expression somewhere (not allowed in bindings).
fn pattern_has_expr_target(p: &Pattern) -> bool {
    match p {
        Pattern::Ident(..) => false,
        Pattern::Expr(_) => true,
        Pattern::Object { props, rest, .. } => {
            props.iter().any(|x| pattern_has_expr_target(&x.value)) || rest.as_deref().is_some_and(pattern_has_expr_target)
        }
        Pattern::Array { elems, rest, .. } => {
            elems.iter().flatten().any(|x| pattern_has_expr_target(&x.target)) || rest.as_deref().is_some_and(pattern_has_expr_target)
        }
    }
}

// ---------------------------------------------------------------------------
// Lowering of `using` / `await using` (Explicit Resource Management)
//
// A statement list that declares `using` bindings becomes
//
//     const %ds = %DisposeNew();
//     try {
//         const x = init; if (%DisposeAddSync(%ds, x)) {}      // per binding, in order
//         ...the rest of the list...
//     } catch (%e) { if (%DisposeSetError(%ds, %e)) {} }
//     finally { if (%DisposeAllSync(%ds)) {} }
//
// and, when any binding is `await using`, a finally that awaits between resources:
//
//     finally {
//         while (%DisposeStep(%ds)) {
//             try { if (await %DisposeTakePending(%ds)) {} } catch (%e) { if (%DisposeSetError(%ds, %e)) {} }
//         }
//         if (%DisposeFinish(%ds)) {}
//     }
//
// `%` names cannot be written in source, so the lowering never collides with user code.
// Wrapping hidden calls in `if` keeps them out of the statement-list completion value.

const DISPOSE_CAP: &str = "%ds";
const DISPOSE_ERR: &str = "%e";

fn is_using_decl(s: &Stmt) -> bool {
    matches!(s, Stmt::Var(d) if matches!(d.kind, VarKind::Using | VarKind::AwaitUsing))
}

fn hidden_call(name: &str, args: Vec<Expr>, span: Span) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Ident(Name::from(name), span)),
        args: args.into_iter().map(ArrayElem::Expr).collect(),
        optional: false,
        span,
    }
}

fn ident(name: &str, span: Span) -> Expr {
    Expr::Ident(Name::from(name), span)
}

/// `if (e) {}`: evaluates `e` for its effects without touching the completion value.
fn effect_stmt(e: Expr, span: Span) -> Stmt {
    Stmt::If { test: Box::new(e), cons: Box::new(Stmt::Empty(span)), alt: None, span }
}

fn add_resource_stmt(is_async: bool, name: &str, span: Span) -> Stmt {
    let f = if is_async { "%DisposeAddAsync" } else { "%DisposeAddSync" };
    effect_stmt(hidden_call(f, vec![ident(DISPOSE_CAP, span), ident(name, span)], span), span)
}

fn set_error_handler(span: Span) -> CatchClause {
    CatchClause {
        param: Some(Pattern::Ident(Name::from(DISPOSE_ERR), span)),
        body: vec![effect_stmt(hidden_call("%DisposeSetError", vec![ident(DISPOSE_CAP, span), ident(DISPOSE_ERR, span)], span), span)],
        span,
    }
}

/// The statements that dispose the scope's resources: the `finally` of the lowering.
fn dispose_finalizer(is_async: bool, span: Span) -> Vec<Stmt> {
    let cap = || ident(DISPOSE_CAP, span);
    if !is_async {
        return vec![effect_stmt(hidden_call("%DisposeAllSync", vec![cap()], span), span)];
    }
    let awaited = Expr::Await(Box::new(hidden_call("%DisposeTakePending", vec![cap()], span)), span);
    let step = Stmt::Try {
        block: vec![effect_stmt(awaited, span)],
        handler: Some(Box::new(set_error_handler(span))),
        finalizer: None,
        span,
    };
    vec![
        Stmt::While { test: Box::new(hidden_call("%DisposeStep", vec![cap()], span)), body: Box::new(Stmt::Block(vec![step], span)), span },
        effect_stmt(hidden_call("%DisposeFinish", vec![cap()], span), span),
    ]
}

/// `const %ds = %DisposeNew();`
fn cap_decl(span: Span) -> Stmt {
    Stmt::Var(VarDecl {
        kind: VarKind::Const,
        decls: vec![VarDeclarator {
            target: Pattern::Ident(Name::from(DISPOSE_CAP), span),
            init: Some(Box::new(hidden_call("%DisposeNew", Vec::new(), span))),
            span,
        }],
        span,
    })
}

/// Wraps `body` in the try statement that disposes the scope's resources.
fn wrap_dispose(body: Vec<Stmt>, is_async: bool, span: Span) -> Vec<Stmt> {
    let finalizer = dispose_finalizer(is_async, span);
    vec![
        cap_decl(span),
        Stmt::Try { block: body, handler: Some(Box::new(set_error_handler(span))), finalizer: Some(finalizer), span },
    ]
}

/// Replaces each `using` declaration with `const` bindings, each followed by the call
/// that adds it to the scope's resources. Returns the span of the first one and whether
/// any is `await using`.
fn expand_using_decls(stmts: Vec<Stmt>) -> (Vec<Stmt>, Option<Span>, bool) {
    let mut first = None;
    let mut is_async = false;
    let mut body = Vec::with_capacity(stmts.len() + 4);
    for s in stmts {
        match s {
            Stmt::Var(d) if matches!(d.kind, VarKind::Using | VarKind::AwaitUsing) => {
                let decl_async = d.kind == VarKind::AwaitUsing;
                is_async |= decl_async;
                first.get_or_insert(d.span);
                for decl in d.decls {
                    let Pattern::Ident(name, nspan) = &decl.target else { unreachable!("using binds identifiers only") };
                    let add = add_resource_stmt(decl_async, name, *nspan);
                    body.push(Stmt::Var(VarDecl { kind: VarKind::Const, decls: vec![decl], span: d.span }));
                    body.push(add);
                }
            }
            other => body.push(other),
        }
    }
    (body, first, is_async)
}

/// A module that exports bindings keeps its declarations at the top level: its `using`
/// resources are disposed when evaluation reaches the end of the module.
fn lower_using_module(stmts: Vec<Stmt>) -> Vec<Stmt> {
    let (body, first, is_async) = expand_using_decls(stmts);
    let Some(span) = first else { return body };
    let (imports, rest): (Vec<Stmt>, Vec<Stmt>) = body.into_iter().partition(|s| matches!(s, Stmt::Import(_)));
    let mut out = imports;
    out.push(cap_decl(span));
    out.extend(rest);
    out.extend(dispose_finalizer(is_async, span));
    out
}

/// Lowers a block's statement list when it declares `using` bindings (see above).
fn lower_using_scope(stmts: Vec<Stmt>) -> Vec<Stmt> {
    if !stmts.iter().any(is_using_decl) {
        return stmts;
    }
    let (body, first, is_async) = expand_using_decls(stmts);
    wrap_dispose(body, is_async, first.unwrap_or_default())
}

/// Lowers a function body, keeping its directive prologue in front.
fn lower_using_body(mut stmts: Vec<Stmt>) -> Vec<Stmt> {
    if !stmts.iter().any(is_using_decl) {
        return stmts;
    }
    let n = stmts.iter().take_while(|s| matches!(s, Stmt::Directive(..))).count();
    let rest = stmts.split_off(n);
    stmts.extend(lower_using_scope(rest));
    stmts
}

/// `o["name"]` is the same property access as `o.name`, so a string-literal key that is not
/// an array index takes the named path, with its inline cache. Obfuscated scripts write
/// nearly every access this way (`this["jLZ"]`).
/// The early-error check of a RegExp literal (ES 13.2.7.2). Bundles repeat the same
/// literal hundreds of times (minified helpers inlined per module), so pairs that passed
/// are remembered and not compiled again.
fn validate_regexp(pattern: &str, flags: &str) -> Result<(), String> {
    use std::cell::RefCell;
    use std::collections::HashSet;
    thread_local! {
        static VALID: RefCell<HashSet<(String, String)>> = RefCell::new(HashSet::new());
    }
    let key = (pattern.to_string(), flags.to_string());
    if VALID.with(|v| v.borrow().contains(&key)) {
        return Ok(());
    }
    crate::regexp::CompiledRegExp::compile(pattern, flags)?;
    VALID.with(|v| {
        let mut v = v.borrow_mut();
        if v.len() >= 1024 {
            v.clear();
        }
        v.insert(key);
    });
    Ok(())
}

fn computed_member_prop(mut key: Expr) -> MemberProp {
    if let Expr::Str(name, _) = &mut key
        && !is_array_index_string(name)
    {
        return MemberProp::Ident(Name::from(std::mem::take(name)));
    }
    MemberProp::Computed(Box::new(key))
}

/// Canonical numeric strings ("0", "42", "-1", "1.5", "NaN"...) keep the indexed path,
/// which is where arrays and typed arrays store their elements.
fn is_array_index_string(s: &str) -> bool {
    match s.parse::<f64>() {
        Ok(_) => true,
        Err(_) => matches!(s, "NaN" | "Infinity" | "-Infinity"),
    }
}

/// The names a top-level `let`/`const`/`using`, function or class declaration binds.
fn stmt_declared_names(stmt: &Stmt, out: &mut Vec<(Name, Span)>) {
    match stmt {
        Stmt::Var(vd) if !matches!(vd.kind, VarKind::Var) => {
            for d in &vd.decls {
                collect_pattern_names(&d.target, out);
            }
        }
        Stmt::Function(f) => {
            if let Some(n) = &f.name {
                out.push((n.clone(), f.span));
            }
        }
        Stmt::Class(c) => {
            if let Some(n) = &c.name {
                out.push((n.clone(), c.span));
            }
        }
        _ => {}
    }
}

/// Whether a string literal's source text (quotes included) holds a `\u` escape that
/// leaves a lone surrogate. The lexer turns lone surrogates into U+FFFD, so module
/// export names (which must be well-formed Unicode) are checked on the raw text.
fn raw_string_has_lone_surrogate(raw: &str) -> bool {
    let b = raw.as_bytes();
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut i = 1; // skip the opening quote
    let end = b.len().saturating_sub(1);
    let hex = |s: &[u8]| -> Option<u32> { u32::from_str_radix(std::str::from_utf8(s).ok()?, 16).ok() };
    while i < end {
        if b[i] == b'\\' && i + 1 < end {
            if b[i + 1] == b'u' {
                if b.get(i + 2) == Some(&b'{') {
                    if let Some(close) = b[i + 3..end].iter().position(|&c| c == b'}') {
                        if let Some(cp) = hex(&b[i + 3..i + 3 + close]) {
                            if cp >= 0x10000 {
                                let v = cp - 0x10000;
                                units.push(0xD800 + (v >> 10) as u16);
                                units.push(0xDC00 + (v & 0x3FF) as u16);
                            } else {
                                units.push(cp as u16);
                            }
                        }
                        i += 4 + close;
                        continue;
                    }
                } else if i + 6 <= end
                    && let Some(u) = hex(&b[i + 2..i + 6])
                {
                    units.push(u as u16);
                    i += 6;
                    continue;
                }
            }
            units.push(0x41);
            i += 2;
            continue;
        }
        let ch_len = match b[i] {
            0x00..=0x7F => 1,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            _ => 4,
        };
        if let Some(c) = raw.get(i..(i + ch_len).min(end)).and_then(|s| s.chars().next()) {
            let mut buf = [0u16; 2];
            units.extend_from_slice(c.encode_utf16(&mut buf));
        }
        i += ch_len;
    }
    char::decode_utf16(units).any(|r| r.is_err())
}
