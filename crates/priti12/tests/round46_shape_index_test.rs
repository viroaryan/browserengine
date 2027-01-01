//! Round 46: a shape hands its key index on to the next shape when a property is added,
//! instead of copying it (building a big object was quadratic). Objects that share the
//! earlier shapes must still find every key afterwards. Expected values are what Node prints.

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
fn objects_sharing_shapes_find_every_key() {
    // a builds the chain k0..k39; b stops at k19 (a shape whose index a took over) and
    // then branches; c repeats a's chain. Every lookup must still land on the right slot.
    let code = r#"
        var a = {}, b = {}, c = {};
        for (var i = 0; i < 40; i++) a['k' + i] = i;
        for (var j = 0; j < 20; j++) b['k' + j] = j * 2;
        b.other = 'x';
        for (var m = 0; m < 40; m++) c['k' + m] = -m;
        var ok = true;
        for (var t = 0; t < 40; t++) {
            if (a['k' + t] !== t || c['k' + t] !== -t) ok = false;
            if (t < 20 && b['k' + t] !== t * 2) ok = false;
        }
        String([ok, Object.keys(b).length, b.other, 'k20' in b, a.k39, c.k0, Object.keys(a).join('').length])
    "#;
    assert_eq!(run(code), "true,21,x,false,39,0,110");
}

#[test]
fn big_prototype_built_with_define_property() {
    let code = r#"
        var P = {};
        for (var i = 0; i < 300; i++) Object.defineProperty(P, 'm' + i, { value: i, writable: true, configurable: true });
        var o = Object.create(P), sum = 0;
        for (var j = 0; j < 300; j++) sum += o['m' + j];
        delete P.m5; P.m299 = 'last';
        String([sum, o.m5, o.m299, Object.getOwnPropertyNames(P).length])
    "#;
    assert_eq!(run(code), "44850,,last,299");
}
