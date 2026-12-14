//! `o["name"]` compiles to the same named-property access as `o.name` (obfuscated
//! scripts write nearly every access this way). These pin that the two spellings stay
//! equivalent in every position a member expression can take.

fn eval(src: &str) -> String {
    let mut vm = priti12::Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => format!("ERROR {e}"),
    }
}

#[test]
fn reads_writes_and_updates_match_dot_access() {
    assert_eq!(eval(r#"var o = {a: 1}; o["a"] += 2; o["b"] = 5; o["a"]++; [o.a, o.b, o["a"]].join()"#), "4,5,4");
    assert_eq!(eval(r#"var o = {}; o["x y"] = 1; o["x y"]"#), "1");
    assert_eq!(eval(r#"var o = {}; o["__proto__"] = {z: 9}; o.z"#), "9");
}

#[test]
fn getters_setters_this_and_calls_behave_the_same() {
    assert_eq!(
        eval(r#"var log = []; var o = { get v() { log.push('g'); return 7 }, set v(x) { log.push('s' + x) } };
                o["v"] = 3; var r = o["v"]; log.join() + ':' + r"#),
        "s3,g:7"
    );
    assert_eq!(eval(r#"var o = { n: 2, f() { return this.n } }; o["f"]()"#), "2");
    assert_eq!(eval(r#"function C() { this["jLZ"] = 1 } C.prototype["inc"] = function () { this["jLZ"]++ }; var c = new C(); c["inc"](); c.jLZ"#), "2");
}

#[test]
fn delete_in_and_optional_chaining_work() {
    assert_eq!(eval(r#"var o = {a: 1}; delete o["a"]; "a" in o"#), "false");
    assert_eq!(eval(r#"var o = null; String(o?.["a"])"#), "undefined");
    assert_eq!(eval(r#"var o = {a: {b: 3}}; o?.["a"]?.["b"]"#), "3");
}

#[test]
fn numeric_string_keys_still_reach_array_elements() {
    assert_eq!(eval(r#"var a = [10, 20, 30]; a["1"] = 99; a["2"] + a[1] + a.length"#), "132");
    assert_eq!(eval(r#"var a = [1, 2, 3]; a["length"] = 1; a.join()"#), "1");
    assert_eq!(eval(r#"var t = new Uint8Array(4); t["2"] = 300; t[2]"#), "44");
    assert_eq!(eval(r#"var s = "abc"; s["1"] + s["length"]"#), "b3");
}

#[test]
fn reading_a_missing_base_reports_the_property_name() {
    let msg = eval(r#"var u; u["foo"]"#);
    assert!(msg.starts_with("ERROR") && msg.contains("foo"), "{msg}");
}
