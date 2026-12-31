//! Round 39: identifier names are shared (one copy per distinct name in a script) and
//! punctuators are read byte by byte. These cases pin down tokenizing and the name-based
//! early errors that now compare shared names: longest-match punctuators, `?.` before a
//! digit, escaped and non-ASCII identifiers, duplicate parameters (short and long lists),
//! redeclarations, labels, keywords as property names and HTML-like comments. Expected
//! values are what Node prints.

use priti12::{Value, Vm};

fn run(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval_script(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(e) => format!("threw {}", vm.describe_error(&e)),
    }
}

#[test]
fn punct_longest_match() {
    assert_eq!(run(r###"var r=[]; var x=8; x>>>=1; r.push(x); x=-16; x>>=2; r.push(x); x<<=1; r.push(x); x=3; x**=2; r.push(x); var n=null; n??=5; r.push(n); var t=1; t&&=7; r.push(t); var f=0; f||=9; r.push(f); r.push(1<2, 2<=2, 3>=4, 1===1, 1!==2, 1==1, 1!=1, 2**3, 5%3, 6/3, 7^1, 6&3, 6|1, -8>>>28, 1<<3, -8>>1, ~5, !0, 1&&2, 0||3, null??4); var y=5; y+=1; y-=2; y*=3; y/=4; y%=2; y^=1; y&=1; y|=6; r.push(y, y++, y--, ++y, --y); String(r)"###), r###"4,-4,-8,9,5,7,9,true,true,false,true,true,true,false,8,2,2,6,2,7,15,8,-4,-6,true,2,3,4,6,6,7,7,6"###);
}

#[test]
fn question_dot_digit() {
    assert_eq!(run(r###"var c = true; var v = c?.5:1; var o={p:{q:4}}; String([v, o?.p?.q, o.z?.q, c ? .25 : 2])"###), r###"0.5,4,,0.25"###);
}

#[test]
fn dots_and_spread() {
    assert_eq!(run(r###"function s(...a){return a.length} String([s(...[1,2,3]), [...'ab'].length, 1..toString(), .5+.5, [1,2].map(function(v){return v*2}).length])"###), r###"3,2,1,1,2"###);
}

#[test]
fn arrows_and_compare() {
    assert_eq!(run(r###"var g = (a, b) => a => b; var h = x => x >= 2 ? 'big' : 'small'; String([g(1,2)(3), (x=>x*2)(4), h(2), h(1), (a=>a==1)(1)])"###), r###"2,8,big,small,true"###);
}

#[test]
fn shared_name_text() {
    assert_eq!(run(r###"var length = 3; var o = {length: 5, ['len'+'gth']: 6}; function length2(length) { return length; } String([length, o.length, 'abc'.length, length2('q'), Object.keys(o)])"###), r###"3,6,3,q,length"###);
}

#[test]
fn escaped_and_unicode_identifiers() {
    assert_eq!(run(r###"var \u0061bc = 1; var caf\u00e9 = 2; var π = 3; var \u{1d4d0}x = 4; String([abc + \u{61}bc, café * π, 𝓐x])"###), r###"2,6,4"###);
}

#[test]
fn same_name_many_scopes() {
    assert_eq!(run(r###"function f(x){ return function(x){ return function(x){ return x * 10; }(x + 1); }(x + 1); } let x = 'outer'; { let x = 'block'; } String([f(1), x])"###), r###"30,outer"###);
}

#[test]
fn duplicate_params() {
    assert_eq!(run(r###"function d(a, a) { return a; } var big = 'a0'; for (var i = 1; i < 20; i++) big += ',a' + i; var r = [d(1, 2)]; for (var src of ['"use strict"; function e(a, a) {}', '(a, a) => 1', 'function g(' + big + ', a7) { "use strict"; }', 'function k(' + big + ', a19) {}', '({ m(a, a) {} })']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"2,SyntaxError,SyntaxError,SyntaxError,ok,SyntaxError"###);
}

#[test]
fn redeclaration_errors() {
    assert_eq!(run(r###"var r = []; for (var src of ['let q; var q;', 'let w; let w;', 'function z(){} let z;', '{ function y(){} function y(){} }', '"use strict"; { function u(){} function u(){} }', 'const k = 1; { var k; }', 'var v1; var v1;']) { try { (0, eval)(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"SyntaxError,SyntaxError,SyntaxError,ok,SyntaxError,SyntaxError,ok"###);
}

#[test]
fn bad_characters() {
    assert_eq!(run(r###"var r = []; for (var src of ['a # b', 'a \u0000 b', 'x = 1 \\ 2', 'var \\u0030a = 1;', 'var a\\u0020b;']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"SyntaxError,SyntaxError,SyntaxError,SyntaxError,SyntaxError"###);
}

#[test]
fn regex_versus_division() {
    assert_eq!(run(r###"var a=10,g=2,i=1; var r = [a/g/i, /=/.test('='), 'x'.replace(/x/g,'y'), a /= 2, /[/]/.test('/'), (a)/2/1]; String(r)"###), r###"5,true,y,5,true,2.5"###);
}

#[test]
fn keywords_as_property_names() {
    assert_eq!(run(r###"var o={if:1,class:2,new:3,typeof:4,let:5,await:6,yield:7}; class C { static delete() { return 8; } in() { return 9; } } String([o.if,o.class,o.new,o.typeof,o.let,o.await,o.yield,C.delete(),new C().in()])"###), r###"1,2,3,4,5,6,7,8,9"###);
}

#[test]
fn labels_and_reserved() {
    assert_eq!(run(r###"outer: for (var i=0;i<3;i++){ for(;;){ continue outer; } } var r = [i]; for (var src of ['break;', 'foo: foo: ;', 'a: { break b; }', 'x: { break x; }']) { try { eval(src); r.push('ok'); } catch (e) { r.push(e.constructor.name); } } String(r)"###), r###"3,SyntaxError,SyntaxError,SyntaxError,ok"###);
}

#[test]
fn html_comments_and_arrows_in_script() {
    assert_eq!(run(r###"var x = 1;
<!-- this is a comment
x = 2;
--> also a comment
var y = x --> 0; String([x, y])"###), r###"1,true"###);
}

#[test]
fn getter_and_shorthand_names() {
    assert_eq!(run(r###"var a = 1, b = 2; var o = { a, b, get c() { return this.a + this.b; }, set d(v) { this.a = v; }, ['e' + 1]: 5 }; o.d = 10; String([o.c, o.e1, Object.keys(o).join('|')])"###), r###"12,5,a|b|c|d|e1"###);
}

#[test]
fn destructuring_names() {
    assert_eq!(run(r###"var { a, b: { c = 3 } = {}, ...rest } = { a: 1, x: 7, y: 8 }; var [p, , q = 9, ...more] = [1, 2, undefined, 4, 5]; String([a, c, Object.keys(rest), p, q, more])"###), r###"1,3,x,y,1,9,4,5"###);
}
