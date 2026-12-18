//! A module namespace object (`import * as ns`, `import()`) is an exotic object: its
//! exports read as writable, enumerable, non-configurable data properties in code unit
//! order, and it can never be changed. Expected values are what Node prints.

use priti12::{Value, Vm};

fn summary(entry: &str) -> String {
    let mut vm = Vm::new();
    vm.register_module(
        "/m/lib.js",
        r#"
        export var local1 = 'Test262';
        var local2 = 'TC39';
        export { local2 as renamed };
        export let π = 1, $ = 2, a = 3, Z = 4;
        export default 42;
        "#,
    );
    vm.register_module(
        "/m/outer.js",
        "export * as inner from './lib.js'; export const late = 1;",
    );
    let ns = vm.eval_module("/m/main.js", entry).unwrap();
    let v = vm.get(&Value::Object(ns), "out").unwrap();
    vm.display(&v)
}

#[test]
fn exports_read_as_non_configurable_writable_data_properties() {
    let r = summary(
        "import * as ns from './lib.js';
        var d = Object.getOwnPropertyDescriptor(ns, 'default');
        export const out = [d.value, d.writable, d.enumerable, d.configurable, 'get' in d,
            Object.getOwnPropertyDescriptor(ns, 'renamed').value].join();",
    );
    assert_eq!(r, "42,true,true,false,false,TC39");
}

#[test]
fn the_namespace_cannot_be_written_extended_or_given_a_prototype() {
    let r = summary(
        "import * as ns from './lib.js';
        var t = [];
        try { ns.local1 = 1 } catch (e) { t.push(e.name) }
        try { ns.local2 = 1 } catch (e) { t.push(e.name) }
        try { delete ns.default } catch (e) { t.push(e.name) }
        t.push(Reflect.set(ns, 'local2', 1), Reflect.deleteProperty(ns, 'nope'),
            Object.isExtensible(ns), Reflect.setPrototypeOf(ns, null), Reflect.setPrototypeOf(ns, {}),
            Object.getPrototypeOf(ns), ns.local1, Object.prototype.toString.call(ns));
        export const out = t.join();",
    );
    assert_eq!(
        r,
        "TypeError,TypeError,TypeError,false,true,false,true,false,,Test262,[object Module]"
    );
}

#[test]
fn define_property_only_succeeds_for_the_export_as_it_is() {
    let r = summary(
        "import * as ns from './lib.js';
        export const out = [
            Reflect.defineProperty(ns, 'local1', { value: 'Test262' }),
            Reflect.defineProperty(ns, 'local1', { value: 'other' }),
            Reflect.defineProperty(ns, 'local1', { configurable: true }),
            Reflect.defineProperty(ns, 'local1', { enumerable: false }),
            Reflect.defineProperty(ns, 'local1', { writable: false }),
            Reflect.defineProperty(ns, 'local1', { get() {} }),
            Reflect.defineProperty(ns, 'local1', {}),
            Reflect.defineProperty(ns, 'local2', { value: 1 })].join();",
    );
    assert_eq!(r, "true,false,false,false,false,false,true,false");
}

#[test]
fn keys_are_sorted_by_code_unit() {
    let r = summary("import * as ns from './lib.js'; export const out = Object.keys(ns).join();");
    assert_eq!(r, "$,Z,a,default,local1,renamed,π");
}

#[test]
fn a_star_as_export_is_a_non_configurable_binding() {
    let r = summary(
        "import * as outer from './outer.js';
        var d = Object.getOwnPropertyDescriptor(outer, 'inner');
        export const out = [d.configurable, d.writable, d.value.local1, Object.keys(outer).join('|')].join();",
    );
    assert_eq!(r, "false,true,Test262,inner|late");
}
