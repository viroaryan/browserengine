//! Functions compiled code calls for the operations it does not inline. On x86-64 they
//! use the `sysv64` ABI so the same x86-64 machine code works identically on Linux and
//! Windows; on ARM64 they use the platform C ABI.

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn rem(a: f64, b: f64) -> f64 {
    crate::vm::js_rem(a, b)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn rem(a: f64, b: f64) -> f64 {
    crate::vm::js_rem(a, b)
}

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn pow(a: f64, b: f64) -> f64 {
    crate::vm::js_pow(a, b)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn pow(a: f64, b: f64) -> f64 {
    crate::vm::js_pow(a, b)
}

#[cfg(target_arch = "x86_64")]
pub extern "sysv64" fn to_int32(x: f64) -> i32 {
    crate::numconv::to_int32(x)
}

#[cfg(not(target_arch = "x86_64"))]
pub extern "C" fn to_int32(x: f64) -> i32 {
    crate::numconv::to_int32(x)
}

pub fn rem_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { rem as extern "sysv64" fn(f64, f64) -> f64 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { rem as extern "C" fn(f64, f64) -> f64 as usize }
}

pub fn pow_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { pow as extern "sysv64" fn(f64, f64) -> f64 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { pow as extern "C" fn(f64, f64) -> f64 as usize }
}

pub fn to_int32_addr() -> usize {
    #[cfg(target_arch = "x86_64")]
    { to_int32 as extern "sysv64" fn(f64) -> i32 as usize }
    #[cfg(not(target_arch = "x86_64"))]
    { to_int32 as extern "C" fn(f64) -> i32 as usize }
}

macro_rules! define_f1_helper {
    ($fn_name:ident, $addr_name:ident, $body:expr) => {
        #[cfg(target_arch = "x86_64")]
        pub extern "sysv64" fn $fn_name(x: f64) -> f64 {
            ($body)(x)
        }
        #[cfg(not(target_arch = "x86_64"))]
        pub extern "C" fn $fn_name(x: f64) -> f64 {
            ($body)(x)
        }
        pub fn $addr_name() -> usize {
            #[cfg(target_arch = "x86_64")]
            { $fn_name as extern "sysv64" fn(f64) -> f64 as usize }
            #[cfg(not(target_arch = "x86_64"))]
            { $fn_name as extern "C" fn(f64) -> f64 as usize }
        }
    };
}

macro_rules! define_f2_helper {
    ($fn_name:ident, $addr_name:ident, $body:expr) => {
        #[cfg(target_arch = "x86_64")]
        pub extern "sysv64" fn $fn_name(a: f64, b: f64) -> f64 {
            ($body)(a, b)
        }
        #[cfg(not(target_arch = "x86_64"))]
        pub extern "C" fn $fn_name(a: f64, b: f64) -> f64 {
            ($body)(a, b)
        }
        pub fn $addr_name() -> usize {
            #[cfg(target_arch = "x86_64")]
            { $fn_name as extern "sysv64" fn(f64, f64) -> f64 as usize }
            #[cfg(not(target_arch = "x86_64"))]
            { $fn_name as extern "C" fn(f64, f64) -> f64 as usize }
        }
    };
}

define_f1_helper!(math_floor, math_floor_addr, |x: f64| x.floor());
define_f1_helper!(math_ceil, math_ceil_addr, |x: f64| x.ceil());
define_f1_helper!(math_trunc, math_trunc_addr, |x: f64| x.trunc());
define_f1_helper!(math_round, math_round_addr, |x: f64| {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        x
    } else if (-0.5..-0.0).contains(&x) {
        -0.0
    } else {
        (x + 0.5).floor()
    }
});
define_f2_helper!(math_min, math_min_addr, |a: f64, b: f64| {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() || b.is_sign_negative() { -0.0 } else { 0.0 }
    } else if a < b {
        a
    } else {
        b
    }
});
define_f2_helper!(math_max, math_max_addr, |a: f64, b: f64| {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() || b.is_sign_positive() { 0.0 } else { -0.0 }
    } else if a > b {
        a
    } else {
        b
    }
});
