#![no_main]
use libfuzzer_sys::fuzz_target;

// WebAssembly from a page: decode, validate, compile, print as text, instantiate and
// call every export with no arguments, under fuel and memory limits like a real tab.
fuzz_target!(|data: &[u8]| {
    use nirvana_wasm::{Imports, Module, Store};
    if data.len() > 65_536 {
        return;
    }
    if let Ok(raw) = nirvana_wasm::binary::decode_module(data) {
        let _ = nirvana_wasm::disassemble(&raw);
    }
    let Ok(module) = Module::from_bytes(data) else {
        return;
    };
    let mut store = Store::new();
    store.max_memory_pages = 256;
    store.fuel = Some(200_000);
    let Ok(inst) = store.instantiate(&module, &Imports::new()) else {
        return;
    };
    let names: Vec<String> = module
        .exports()
        .iter()
        .filter(|e| matches!(e.desc, nirvana_wasm::types::ExportDesc::Func(_)))
        .map(|e| e.name.clone())
        .take(8)
        .collect();
    for name in names {
        store.fuel = Some(200_000);
        let _ = store.call_export(inst, &name, &[]);
    }
});
