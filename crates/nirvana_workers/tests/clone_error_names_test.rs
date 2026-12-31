//! HTML §2.7.3 StructuredSerializeInternal, step for `Error` objects: only the seven
//! built-in error names survive a clone; any other name becomes "Error".

use nirvana_workers::{CloneNode, CloneVal, SerializedRecord, structured_deserialize, structured_serialize};
use priti12::Vm;

fn clone_into_fresh_realm(src: &str) -> (Vm, String) {
    let mut vm1 = Vm::new();
    let val = vm1.eval(src).expect("eval");
    let rec = structured_serialize(&mut vm1, &val, &[]).expect("serialize");
    let rec = SerializedRecord::from_bytes(&rec.to_bytes()).expect("wire");
    let mut vm2 = Vm::new();
    vm2.eval("globalThis.__ran = 0;").unwrap();
    let out = structured_deserialize(&mut vm2, &rec).expect("deserialize");
    let g = vm2.global;
    vm2.define(g, std::rc::Rc::from("c"), out);
    let summary = vm2
        .eval("JSON.stringify([typeof c, c instanceof Error, c.name, c.message, globalThis.__ran])")
        .unwrap();
    let s = vm2.to_string(&summary).unwrap().to_string();
    (vm2, s)
}

#[test]
fn built_in_error_names_round_trip() {
    for name in ["Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError"] {
        let (_, s) = clone_into_fresh_realm(&format!("new {name}('m')"));
        assert_eq!(s, format!(r#"["object",true,"{name}","m",0]"#));
    }
}

#[test]
fn an_error_named_after_another_global_does_not_construct_it() {
    // The receiving realm used to call `globalThis[name](message)`: a sender could name an
    // error "Function" (or "Worker", "WebSocket", "EventSource") and have the receiver
    // build that object from the message, in the receiver's origin.
    for name in ["Function", "Object", "Promise", "Proxy", "Date", "__proto__", "constructor"] {
        let (_, s) = clone_into_fresh_realm(&format!(
            "const e = new Error('globalThis.__ran = 1; 0'); e.name = '{name}'; e"
        ));
        assert_eq!(s, r#"["object",true,"Error","globalThis.__ran = 1; 0",0]"#, "name {name}");
    }
}

#[test]
fn a_stored_record_with_any_error_name_rebuilds_a_plain_error() {
    // Records also come back from IndexedDB on disk and over IPC, where nothing checked them.
    let rec = SerializedRecord {
        root: CloneVal::Node(0),
        nodes: vec![CloneNode::Error { name: "Function".into(), message: "return 1".into(), stack: None, dom_exception: false }],
        transferred_ports: Vec::new(),
    };
    let mut vm = Vm::new();
    let out = structured_deserialize(&mut vm, &rec).unwrap();
    let g = vm.global;
    vm.define(g, std::rc::Rc::from("c"), out);
    let s = vm.eval("JSON.stringify([typeof c, c instanceof Error, c.name])").unwrap();
    assert_eq!(vm.to_string(&s).unwrap().as_ref(), r#"["object",true,"Error"]"#);
}
