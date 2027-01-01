//! Round 49: `Vm::new_host_object_with` builds a host object's own properties in one step
//! from a cached layout. Objects made from one template must behave exactly like objects
//! given the same properties one by one, and a template used with other properties must
//! not reuse the wrong layout.

use priti12::{HostProp, Value, Vm};

#[test]
fn template_objects_match_one_by_one_objects() {
    let mut vm = Vm::new();
    let getter = vm.new_host_fn("get", 0, |_, _, _, _| Ok(Value::Number(7.0)));
    for i in 0..3 {
        let o = vm.new_host_object_with(
            i,
            None,
            "test:node",
            vec![("id", HostProp::Hidden(Value::Number(i as f64))), ("seven", HostProp::Accessor(Some(getter), None))],
        );
        vm.define(vm.global, std::rc::Rc::from(format!("o{i}")), Value::Object(o));
    }
    // Same template name, different properties: must get its own layout.
    let other = vm.new_host_object_with(9, None, "test:node", vec![("seven", HostProp::Hidden(Value::Number(1.0)))]);
    vm.define(vm.global, std::rc::Rc::from("other"), Value::Object(other));
    let r = vm
        .eval(
            r#"
            var r = [];
            [o0, o1, o2].forEach(function (o) { r.push(o.id, o.seven, Object.keys(o).join('/'), Object.getOwnPropertyNames(o).join('/')); });
            var d = Object.getOwnPropertyDescriptor(o1, 'id');
            r.push(d.enumerable, d.writable, d.configurable);
            o1.id = 'changed'; o1.extra = true; delete o2.id;
            r.push(o0.id, o1.id, o1.extra, 'id' in o2, o2.seven, other.seven, Object.keys(other).length);
            r.join(',')
            "#,
        )
        .map(|v| vm.display(&v))
        .unwrap();
    assert_eq!(
        r,
        "0,7,seven,id/seven,1,7,seven,id/seven,2,7,seven,id/seven,false,true,true,0,changed,true,false,7,1,0"
    );
}
