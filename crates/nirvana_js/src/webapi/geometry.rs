//! Geometry Interfaces Module Level 1 bindings: `DOMPoint`, `DOMRect`,
//! `DOMQuad`, `DOMRectList` and `DOMMatrix` (plus their read-only bases).
//!
//! The matrix math lives in [`crate::streams_bitmap`] (`DomMatrix`) and the
//! transform-list grammar in [`super::transform_list`]; this module exposes
//! them to script through two natives that the geometry prelude builds the
//! WebIDL interfaces on:
//!
//! * `__nirvanaGeomParse(string)` → `[is2D, m11, m12, … m44]`, or the error
//!   message (a string) when the string is not a valid transform list;
//! * `__nirvanaGeomOp(op, is2D, elements, args)` → `[is2D, m11, … m44]`, one
//!   of the spec's `…Self` operations applied to a copy of the matrix.
//!
//! Script keeps each matrix as 16 doubles plus the "is 2D" flag, exactly the
//! state the spec defines, so attribute reads never cross into Rust.

use priti12::{Value, Vm};

use crate::host::{arg, global_set, host_fn};
use crate::streams_bitmap::{DomMatrix, DomMatrixReadOnly};

use super::transform_list::parse_transform_list;

const GEOMETRY_PRELUDE: &str = include_str!("geometry_prelude.js");

/// Reads 16 numbers from a JS array-like (missing entries read as NaN).
fn read_elements(vm: &mut Vm, v: &Value) -> Result<[f64; 16], Value> {
    let mut m = [f64::NAN; 16];
    for (i, slot) in m.iter_mut().enumerate() {
        let item = vm.get(v, &i.to_string())?;
        *slot = vm.to_number(&item)?;
    }
    Ok(m)
}

/// Reads argument `i` of a JS array of numbers, `fallback` when absent.
fn read_arg(vm: &mut Vm, list: &Value, i: usize, fallback: f64) -> Result<f64, Value> {
    if !matches!(list, Value::Object(_)) {
        return Ok(fallback);
    }
    let item = vm.get(list, &i.to_string())?;
    if item.is_undefined() {
        return Ok(fallback);
    }
    vm.to_number(&item)
}

/// `[is2D, m11 … m44]` as a fresh JS array.
fn matrix_value(vm: &mut Vm, m: &[f64; 16], is_2d: bool) -> Value {
    let mut items = Vec::with_capacity(17);
    items.push(Value::Bool(is_2d));
    items.extend(m.iter().map(|v| Value::Number(*v)));
    vm.new_array(items)
}

/// One spec operation applied to `matrix`.  Unknown operations return
/// `None` so the binding can throw instead of silently doing nothing.
pub fn apply_op(matrix: &mut DomMatrix, op: &str, a: &[f64], other: Option<(&[f64; 16], bool)>) -> Option<()> {
    let x = |i: usize| a.get(i).copied().unwrap_or(0.0);
    match op {
        "translate" => {
            matrix.translate_self(x(0), x(1), x(2));
        }
        "scale" => {
            matrix.scale_self(x(0), x(1), x(2), x(3), x(4), x(5));
        }
        "scale3d" => {
            matrix.scale_3d_self(x(0), x(1), x(2), x(3));
        }
        "rotate" => {
            matrix.rotate_self(x(0), x(1), x(2));
        }
        "rotateFromVector" => {
            matrix.rotate_from_vector_self(x(0), x(1));
        }
        "rotateAxisAngle" => {
            matrix.rotate_axis_angle_self(x(0), x(1), x(2), x(3));
        }
        "skewX" => {
            matrix.skew_x_self(x(0));
        }
        "skewY" => {
            matrix.skew_y_self(x(0));
        }
        "flipX" => {
            matrix.multiply_self(&DomMatrixReadOnly::from_2d(-1.0, 0.0, 0.0, 1.0, 0.0, 0.0));
        }
        "flipY" => {
            matrix.multiply_self(&DomMatrixReadOnly::from_2d(1.0, 0.0, 0.0, -1.0, 0.0, 0.0));
        }
        "invert" => {
            matrix.invert_self();
        }
        "multiply" | "preMultiply" => {
            let (m, is_2d) = other?;
            let rhs = DomMatrixReadOnly::from_parts(*m, is_2d);
            if op == "multiply" {
                matrix.multiply_self(&rhs);
            } else {
                matrix.pre_multiply_self(&rhs);
            }
        }
        _ => return None,
    }
    Some(())
}

/// Installs the geometry natives and the prelude that defines the
/// interfaces.  Runs in every realm (window and workers); the window-only
/// parts (string constructor, stringifier, `setMatrixValue`,
/// `WebKitCSSMatrix`) are switched on by the DOM prelude.
pub fn install(vm: &mut Vm) {
    let parse = host_fn(vm, "__nirvanaGeomParse", 1, |vm, _this, args, _| {
        let text = vm.to_string(&arg(args, 0))?.to_string();
        Ok(match parse_transform_list(&text) {
            Ok(p) => matrix_value(vm, &p.m, p.is_2d),
            Err(e) => Value::str(&e.0),
        })
    });
    global_set(vm, "__nirvanaGeomParse", Value::Object(parse));

    let op_fn = host_fn(vm, "__nirvanaGeomOp", 4, |vm, _this, args, _| {
        let op = vm.to_string(&arg(args, 0))?.to_string();
        let is_2d = arg(args, 1).truthy();
        let elements = read_elements(vm, &arg(args, 2))?;
        let list = arg(args, 3);
        let mut matrix = DomMatrixReadOnly::from_parts(elements, is_2d).to_mutable();
        let other = if op == "multiply" || op == "preMultiply" {
            let m = read_elements(vm, &list)?;
            let flag = vm.get(&list, "16")?;
            Some((m, flag.truthy()))
        } else {
            None
        };
        let mut nums = [0.0; 6];
        if other.is_none() {
            for (i, slot) in nums.iter_mut().enumerate() {
                *slot = read_arg(vm, &list, i, 0.0)?;
            }
        }
        if apply_op(&mut matrix, &op, &nums, other.as_ref().map(|(m, f)| (m, *f))).is_none() {
            return Err(vm.type_error(&format!("unknown matrix operation '{op}'")));
        }
        let out = matrix.to_float64_array();
        Ok(matrix_value(vm, &out, matrix.is_2d()))
    });
    global_set(vm, "__nirvanaGeomOp", Value::Object(op_fn));

    if let Err(e) = crate::host::eval_cached_prelude!(vm, GEOMETRY_PRELUDE, "nirvana:geometry") {
        eprintln!("nirvana_js: geometry prelude failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(start: DomMatrixReadOnly, op: &str, a: &[f64]) -> DomMatrix {
        let mut m = start.to_mutable();
        apply_op(&mut m, op, a, None).expect("known op");
        m
    }

    #[test]
    fn translate_and_scale_follow_the_spec_order() {
        let m = run(DomMatrixReadOnly::identity(), "translate", &[10.0, -20.5, 0.0]);
        assert_eq!((m.e(), m.f()), (10.0, -20.5));
        assert!(m.is_2d());
        let m3 = run(DomMatrixReadOnly::identity(), "translate", &[0.0, 0.0, 1.0]);
        assert!(!m3.is_2d());
        // scale(2, 5, 3) around (11, 7, 13) == translate · scale · translate⁻¹
        let s = run(DomMatrixReadOnly::identity(), "scale", &[2.0, 5.0, 3.0, 11.0, 7.0, 13.0]);
        let e = s.to_float64_array();
        assert_eq!((e[0], e[5], e[10]), (2.0, 5.0, 3.0));
        assert_eq!((e[12], e[13], e[14]), (11.0 - 22.0, 7.0 - 35.0, 13.0 - 39.0));
    }

    #[test]
    fn identity_scale_with_origin_z_is_3d() {
        let m = run(DomMatrixReadOnly::from_2d(1.0, 2.0, 3.0, 4.0, 5.0, 6.0), "scale", &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
        assert!(!m.is_2d());
        assert_eq!(m.to_float64_array(), [1.0, 2.0, 0.0, 0.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 5.0, 6.0, 0.0, 1.0]);
    }

    #[test]
    fn rotations_track_the_2d_flag() {
        let m = run(DomMatrixReadOnly::from_2d(1.0, 1.0, 1.0, 1.0, 1.0, 1.0), "rotateAxisAngle", &[0.0, 0.0, 3.0, 90.0]);
        assert!(m.is_2d());
        let e = m.to_float64_array();
        for (got, want) in [e[0], e[1], e[4], e[5]].iter().zip([1.0, 1.0, -1.0, -1.0]) {
            assert!((got - want).abs() < 1e-12);
        }
        assert!(!run(DomMatrixReadOnly::identity(), "rotate", &[1.0, 0.0, 0.0]).is_2d());
        assert!(run(DomMatrixReadOnly::identity(), "rotate", &[0.0, 0.0, 30.0]).is_2d());
        let v = run(DomMatrixReadOnly::identity(), "rotateFromVector", &[0.0, 1.0]);
        assert!((v.b() - 1.0).abs() < 1e-15 && (v.c() + 1.0).abs() < 1e-15);
    }

    #[test]
    fn inverse_is_exact_for_translations_and_nan_when_singular() {
        let m = run(DomMatrixReadOnly::from_2d(1.0, 0.0, 0.0, 1.0, 10.0, -20.5), "invert", &[]);
        assert_eq!((m.e(), m.f()), (-10.0, 20.5));
        assert!(m.is_2d());
        let s = run(DomMatrixReadOnly::from_2d(0.0, 0.0, 0.0, 1.0, 0.0, 0.0), "invert", &[]);
        assert!(s.to_float64_array().iter().all(|v| v.is_nan()));
        assert!(!s.is_2d());
        let mut t = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 10.0, -20.5, 30.5, 1.0];
        let inv = run(DomMatrixReadOnly::from_parts(t, false), "invert", &[]).to_float64_array();
        t[12] = -10.0;
        t[13] = 20.5;
        t[14] = -30.5;
        assert_eq!(inv, t);
    }

    #[test]
    fn multiply_clears_2d_only_for_3d_operands() {
        let mut m = DomMatrixReadOnly::identity().to_mutable();
        let other = DomMatrixReadOnly::from_2d(2.0, 0.0, 0.0, 2.0, 0.0, 0.0).to_float64_array();
        apply_op(&mut m, "multiply", &[], Some((&other, true))).unwrap();
        assert!(m.is_2d());
        assert_eq!(m.a(), 2.0);
        apply_op(&mut m, "preMultiply", &[], Some((&other, false))).unwrap();
        assert!(!m.is_2d());
        assert_eq!(m.a(), 4.0);
        assert!(apply_op(&mut m, "nope", &[], None).is_none());
    }

    #[test]
    fn stringifier_uses_ecmascript_number_formatting() {
        let m = DomMatrixReadOnly::from_2d(1.0, 0.0, 0.0, 1.0, 0.0, 1.0 / 3.0);
        assert_eq!(m.to_css_string(), "matrix(1, 0, 0, 1, 0, 0.3333333333333333)");
        let big = DomMatrixReadOnly::from_2d(1.0, 0.0, 0.0, 1.0, 0.0, f64::MAX);
        assert_eq!(big.to_css_string(), "matrix(1, 0, 0, 1, 0, 1.7976931348623157e+308)");
    }
}
