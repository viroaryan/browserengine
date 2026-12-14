//! `import(specifier, options)` argument checks and `import.source()`.

use priti12::{Value, Vm};

/// Runs `code`, which calls `report(x)` from a promise handler, and returns what it reported.
fn reported(code: &str) -> String {
    let mut vm = Vm::new();
    let setup = "var out = 'nothing'; function report(x) { out = String(x); }\n\
                 function name(e) { report(e.constructor.name); }";
    vm.eval_script(setup).expect("setup");
    if let Err(e) = vm.eval_script(code) {
        return format!("threw {}", vm.describe_error(&e));
    }
    vm.run_jobs().expect("jobs");
    match vm.eval_script("out") {
        Ok(Value::String(s)) => s.to_string(),
        other => format!("{other:?}"),
    }
}

#[test]
fn options_must_be_an_object_or_undefined() {
    for bad in ["1", "null", "'x'", "true"] {
        assert_eq!(reported(&format!("import('m', {bad}).catch(name)")), "TypeError", "{bad}");
    }
}

#[test]
fn with_must_be_an_object_of_strings() {
    assert_eq!(reported("import('m', { with: 1 }).catch(name)"), "TypeError");
    assert_eq!(reported("import('m', { with: { type: 1 } }).catch(name)"), "TypeError");
    assert_eq!(reported("import('m', { with: { other: 'x' } }).catch(name)"), "TypeError");
}

#[test]
fn a_throwing_getter_rejects_with_its_error() {
    let code = "import('m', { get with() { throw new RangeError('no'); } }).catch(name)";
    assert_eq!(reported(code), "RangeError");
}

#[test]
fn options_are_evaluated_even_when_unused() {
    let code = "var n = 0; import('m', (n++, undefined)).catch(function () {}); report(n)";
    assert_eq!(reported(code), "1");
}

#[test]
fn an_abrupt_options_expression_throws_synchronously() {
    let code = "function boom() { throw new Error('early'); } import('m', boom())";
    assert!(reported(code).starts_with("threw"));
}

#[test]
fn source_phase_import_rejects_with_a_syntax_error() {
    assert_eq!(reported("import.source('m').catch(name)"), "SyntaxError");
}

#[test]
fn import_source_keeps_argument_checks() {
    assert_eq!(reported("import.source('m', 5).catch(name)"), "TypeError");
}
