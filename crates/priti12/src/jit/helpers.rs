//! Functions compiled code calls for the operations it does not inline. They follow
//! the C ABI so the code generator can call them by address, and share their
//! semantics with the interpreter by calling the same Rust functions.

pub extern "C" fn rem(a: f64, b: f64) -> f64 {
    crate::vm::js_rem(a, b)
}

pub extern "C" fn pow(a: f64, b: f64) -> f64 {
    crate::vm::js_pow(a, b)
}

pub extern "C" fn to_int32(x: f64) -> i32 {
    crate::numconv::to_int32(x)
}

pub fn rem_addr() -> usize {
    rem as extern "C" fn(f64, f64) -> f64 as usize
}

pub fn pow_addr() -> usize {
    pow as extern "C" fn(f64, f64) -> f64 as usize
}

pub fn to_int32_addr() -> usize {
    to_int32 as extern "C" fn(f64) -> i32 as usize
}
