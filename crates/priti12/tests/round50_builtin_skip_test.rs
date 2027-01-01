//! Round 50: built-in scripts can be compiled with function bodies left unparsed until
//! first called (`Vm::precompile_builtin_script`). Running such code must give exactly
//! what a normal compile gives, including bodies with regular expressions, templates and
//! nested braces, closures over outer variables, immediately called functions, functions
//! inside classes, and functions that are never called.

use priti12::{Value, Vm};

const SRC: &str = r#"
var log = [];
var counter = 0;
function bump(n) { counter += n; return counter; }
var helpers = {
  re: function (s) { return /a\/}{b/.test(s) + ':' + s.replace(/[{}]/g, '_'); },
  tpl: function (x) { var o = { k: 1 }; return `v=${x + `in${o.k}`}{}` + `${ { a: 2 }.a }`; },
  div: function (a, b) { var r = a / b; return r / 2; },
  nested: function () { function inner() { return { deep: function () { return '}' + "{"; } }; } return inner().deep(); },
  args: function () { return arguments.length + ':' + [].slice.call(arguments).join('-'); },
  never: function () { this is not even called; }
};
var viaIife = (function () { var hidden = 41; return function () { return hidden + 1; }; })();
class K { m() { return (function () { return 'in class'; })(); } }
function outer() { var secret = 'closed over'; return function () { return secret; }; }
log.push(bump(2), bump(3), helpers.re('a/}{b {x}'), helpers.tpl(5), helpers.div(9, 3), helpers.nested(),
         helpers.args(1, 2, 3), viaIife(), new K().m(), outer()(), typeof helpers.never, helpers.never.length);
log.join('|');
"#;

fn run(code: std::rc::Rc<priti12::bytecode::FunctionCode>) -> String {
    let mut vm = Vm::new();
    match vm.eval_code(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(v) => vm.display(&v),
        Err(e) => format!("threw {e}"),
    }
}

#[test]
fn skipped_bodies_run_like_parsed_ones() {
    // `never` holds a syntax error inside a body that never runs: fine for built-in code
    // only, and the normal compile rejects it, so compare against the same source with
    // that body made valid.
    let valid = SRC.replace("this is not even called;", "return 0;");
    let full = Vm::precompile_script(&valid, None).expect("full compile");
    let skipped = Vm::precompile_builtin_script(&valid, None).expect("builtin compile");
    // Expected value: what Node prints for the same source.
    let expect = "2|5|true:a/__b _x_|v=5in1{}2|1.5|}{|3:1-2-3|42|in class|closed over|function|0";
    assert_eq!(run(full), expect);
    assert_eq!(run(skipped), expect);
    // The body that never runs is not even parsed.
    assert!(priti12::parser::parse_script_skipping(SRC).is_ok());
    assert!(priti12::parse_script(SRC).is_err());
}
