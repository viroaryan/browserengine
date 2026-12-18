use priti12::ast::*;
use priti12::{Lexer, TokenKind, parse_module, parse_script};

fn ok(src: &str) -> Program {
    parse_script(src).unwrap_or_else(|e| panic!("should parse: {src:?}\n{e}"))
}

fn bad(src: &str) {
    assert!(parse_script(src).is_err(), "should be a SyntaxError: {src:?}");
}

fn ok_module(src: &str) -> Program {
    parse_module(src).unwrap_or_else(|e| panic!("should parse as module: {src:?}\n{e}"))
}

fn tokens(src: &str) -> Vec<TokenKind> {
    let mut lx = Lexer::new(src);
    let mut out = Vec::new();
    loop {
        let t = lx.next_token().expect("lex");
        if t.kind == TokenKind::Eof {
            break;
        }
        out.push(t.kind);
    }
    out
}

#[test]
fn numbers_lex_in_every_form() {
    let nums: Vec<f64> = tokens("0 42 3.5 .5 5. 1e3 1E-2 0x1F 0o17 0b101 017 089 1_000_000 0.000_1")
        .into_iter()
        .map(|k| match k {
            TokenKind::Number(n) => n,
            other => panic!("not a number: {other:?}"),
        })
        .collect();
    assert_eq!(nums, vec![0.0, 42.0, 3.5, 0.5, 5.0, 1000.0, 0.01, 31.0, 15.0, 5.0, 15.0, 89.0, 1e6, 0.0001]);
    assert_eq!(tokens("123n 0xFFn")[..], [TokenKind::BigInt("123".into()), TokenKind::BigInt("255".into())]);
    assert_eq!(tokens("0x1_0000_0000_0000_0000n")[0], TokenKind::BigInt("18446744073709551616".into()));
    for bad_num in ["1__0", "1_", "0x", "3in", "1e", "0b2"] {
        let mut lx = Lexer::new(bad_num);
        assert!(lx.next_token().is_err(), "{bad_num} should not lex");
    }
}

#[test]
fn strings_and_escapes() {
    let s = |src: &str| match &tokens(src)[0] {
        TokenKind::Str { value, .. } => value.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(s(r#""a\nb\t\x41B\u{1F600}""#), "a\nb\tAB😀");
    assert_eq!(s("'line\\\ncontinued'"), "linecontinued");
    assert_eq!(s(r"'\101'"), "A");
    assert!(matches!(tokens(r"'\101'")[0], TokenKind::Str { legacy_octal: true, .. }));
    assert_eq!(s(r"'\0'"), "\0");
}

#[test]
fn comments_and_html_comments() {
    assert_eq!(tokens("a /* x */ b // y\n c").len(), 3);
    assert_eq!(tokens("a <!-- hidden\n b").len(), 2);
    assert_eq!(tokens("a\n--> hidden\n b").len(), 2);
    let mut lx = Lexer::new("a <!-- b");
    lx.set_module(true);
    assert!(lx.next_token().is_ok());
    assert!(matches!(lx.next_token().unwrap().kind, TokenKind::Punct(_)));
}

#[test]
fn regex_versus_division() {
    let p = ok("var a = b / c / d; var r = /[/]+/gi; x = a /2/ 1;");
    assert_eq!(p.body.len(), 3);
    let p = ok("if (x) /re/.test(y)");
    assert!(matches!(&p.body[0], Stmt::If { .. }));
    let p = ok("x = y\n/foo/g.exec(z)");
    // Division across the newline, not a regex: `y / foo / g.exec(z)`.
    assert!(matches!(&p.body[0], Stmt::Expr(e, _) if matches!(**e, Expr::Assign { .. })));
    bad("/unterminated");
    bad("/a/gg");
}

#[test]
fn templates_nest() {
    let p = ok("`a${b + `c${d}e`}f${g}`");
    let Stmt::Expr(e, _) = &p.body[0] else { panic!() };
    let Expr::Template { quasis, exprs, .. } = &**e else { panic!("{e:?}") };
    assert_eq!(quasis.len(), 3);
    assert_eq!(exprs.len(), 2);
    assert_eq!(quasis[0].cooked.as_deref(), Some("a"));
    ok(r"tag`\unicode and \u{55}`");
    bad(r"`\unicode`");
    ok("`${ {a: 1}.a }`");
}

#[test]
fn asi_and_restricted_productions() {
    let p = ok("a = 1\nb = 2\n");
    assert_eq!(p.body.len(), 2);
    let p = ok("function f() { return\n42 }");
    let Stmt::Function(f) = &p.body[0] else { panic!() };
    let FunctionBody::Block(body) = &f.body else { panic!() };
    assert!(matches!(body[0], Stmt::Return(None, _)));
    assert_eq!(body.len(), 2);
    let p = ok("a\n++b");
    assert_eq!(p.body.len(), 2);
    bad("a b");
    bad("throw\nnew Error()");
    ok("do x++; while (x < 3) y()");
}

#[test]
fn arrow_functions() {
    ok("x => x * 2");
    ok("(a, b) => { return a + b }");
    ok("() => ({})");
    ok("async x => await x");
    ok("async (a, ...rest) => a");
    ok("([a, b], {c = 1}) => a");
    ok("(a = 1, b = a) => b");
    ok("f(x => y, (z) => w)");
    ok("var f = async () => {}; async();");
    ok("a ? (b) : c => d");
    ok("a ? (b) => c : d");
    bad("(a, a) => 1");
    bad("x\n=> 1");
    bad("async (await) => 1");
    let p = ok("(a, b)");
    assert!(matches!(&p.body[0], Stmt::Expr(e, _) if matches!(**e, Expr::Paren(..))));
}

#[test]
fn destructuring() {
    ok("var {a, b: [c, d = 2], ...rest} = obj;");
    ok("[a, , b = 1, ...c] = arr;");
    ok("({a, b: {c}} = obj);");
    ok("({ a = 1 } = {});");
    ok("for (const [k, v] of map) {}");
    ok("for ({a} of list);");
    bad("({ a = 1 });");
    bad("[...a, b] = c");
    bad("({a: 1} = b)");
    bad("let [a] ;");
}

#[test]
fn classes() {
    let p = ok("class A extends B { #x = 1; static y; static { init() } constructor() { super(); this.#x++ } get v() { return this.#x } set v(n) {} static async *gen() {} #priv() {} has(o) { return #x in o } accessor z = 2 }");
    let Stmt::Class(c) = &p.body[0] else { panic!() };
    assert_eq!(c.members.len(), 10);
    bad("class A { constructor() {} constructor() {} }");
    bad("class A { constructor() { super() } }");
    bad("class A { get constructor() {} }");
    bad("class A { static prototype() {} }");
    bad("function f() { super.x }");
    ok("var o = { m() { return super.m() } };");
    bad("class A { x = arguments }");
}

#[test]
fn generators_and_async() {
    ok("function* g() { yield; yield 1; yield* other(); const x = yield }");
    ok("async function f() { await x; for await (const y of z) {} }");
    ok("function yield_ok() { var yield = 1 }");
    bad("function* g() { var yield }");
    bad("async function f() { var await }");
    ok("var await = 1;");
    ok("label: for (;;) { break label; continue label }");
    bad("break;");
    bad("lbl: { continue lbl }");
}

#[test]
fn operators_and_precedence() {
    let p = ok("a + b * c ** d ** e");
    let Stmt::Expr(e, _) = &p.body[0] else { panic!() };
    let Expr::Binary { op: BinaryOp::Add, right, .. } = &**e else { panic!("{e:?}") };
    let Expr::Binary { op: BinaryOp::Mul, right: pow, .. } = &**right else { panic!() };
    let Expr::Binary { op: BinaryOp::Exp, right: inner, .. } = &**pow else { panic!() };
    assert!(matches!(**inner, Expr::Binary { op: BinaryOp::Exp, .. }));
    ok("a ?? b; (a || b) ?? c; a?.b?.[c]?.(d)");
    bad("a || b ?? c");
    bad("-a ** 2");
    ok("(-a) ** 2");
    ok("x ||= y; x &&= y; x ??= y; x >>>= 1");
    ok("new new A()(); new A.b.c; function f() { return new.target === undefined || 1 }");
    bad("new.target");
    bad("a?.b = 1");
    bad("1 = 2");
    bad("a++ = 1");
}

#[test]
fn strict_mode_rules() {
    bad("'use strict'; with (a) {}");
    bad("'use strict'; var eval;");
    bad("'use strict'; 010");
    bad("'use strict'; delete x");
    bad("'use strict'; var let = 1");
    bad("function f(a = 1) { 'use strict' }");
    bad("function f(a, a) { 'use strict' }");
    ok("function f(a, a) {}");
    ok("with (a) {} var let = 1; 010; delete x");
    let p = ok("'use strict'; x");
    assert!(p.strict);
    let p = ok("'use strict' + x");
    assert!(!p.strict);
}

#[test]
fn modules() {
    let p = ok_module(
        "import a, { b as c, d } from './x.js'; import * as ns from 'y'; import 'side';\n\
         import json from './d.json' with { type: 'json' };\n\
         export const k = 1; export function f() {} export default class {}\n\
         export { k as kk, f as ff }; export * from 'z'; export * as all from 'w';\n\
         const m = await import('./lazy.js'); console.log(import.meta.url);",
    );
    assert!(p.module && p.strict);
    assert!(parse_module("with (a) {}").is_err());
    // Early errors of a module (§16.2.1.1): one name exported twice, an export of an
    // undeclared name, and `import` / `export` below the top level.
    assert!(parse_module("export function f() {} export { f };").is_err());
    assert!(parse_module("export { nope };").is_err());
    assert!(parse_module("{ export const x = 1; }").is_err());
    assert!(parse_module("if (a) import 'x';").is_err());
    assert!(parse_script("import a from 'x'").is_err());
    assert!(parse_script("import('x').then(f)").is_ok());
    assert!(parse_script("import.meta").is_err());
}

#[test]
fn annex_b_web_compat() {
    ok("if (a) function f() {}");
    ok("for (var i = 0 in o);");
    ok("<!-- old browsers\nvar x = 1;\n--> done");
    ok("f() = 1");
    bad("'use strict'; f() = 1");
}

#[test]
fn the_browser_js_preludes_parse() {
    for (name, src) in [
        ("dom_prelude.js", include_str!("../../nirvana_js/src/dom/dom_prelude.js")),
        ("canvas_prelude.js", include_str!("../../nirvana_js/src/dom/canvas_prelude.js")),
        ("streams_prelude.js", include_str!("../../nirvana_js/src/webapi/streams_prelude.js")),
        ("net_prelude.js", include_str!("../../nirvana_js/src/net_prelude.js")),
    ] {
        if let Err(e) = parse_script(src) {
            let line = src.lines().nth(e.span.line as usize - 1).unwrap_or("");
            panic!("{name}: {e}\n  {line}");
        }
    }
}

#[test]
fn async_arrows_inside_class_fields_may_await() {
    ok("class A { f = async (e, t) => { return await e } }");
    bad("class A { f = await x }");
}
