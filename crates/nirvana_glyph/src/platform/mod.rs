//! Scalar float helpers and the four-lane vector the outline maths uses. These are the
//! portable versions fontdue uses on arm64 (Android), written without `unsafe`.

mod simd_core;

pub use simd_core::*;

#[inline(always)]
pub fn as_i32(value: f32) -> i32 {
    value as i32
}

#[inline(always)]
pub fn ceil(x: f32) -> f32 {
    x.ceil()
}

#[inline(always)]
pub fn floor(x: f32) -> f32 {
    x.floor()
}

#[inline(always)]
pub fn trunc(x: f32) -> f32 {
    x.trunc()
}

#[inline(always)]
pub fn fract(value: f32) -> f32 {
    value - trunc(value)
}

/// Clears the sign bit.
#[inline(always)]
pub fn abs(value: f32) -> f32 {
    f32::from_bits(value.to_bits() & 0x7fffffff)
}

/// Whether the sign bit is set (true for -0.0 too).
#[inline(always)]
pub fn is_negative(value: f32) -> bool {
    value.to_bits() >= 0x80000000
}

/// `value` with the sign bit of `sign`.
#[inline(always)]
pub fn copysign(value: f32, sign: f32) -> f32 {
    f32::from_bits((value.to_bits() & 0x7fffffff) | (sign.to_bits() & 0x80000000))
}

/// Turns the accumulated signed areas into 8-bit coverage, one running sum per row-major cell.
pub fn get_bitmap(a: &[f32], length: usize) -> Vec<u8> {
    let mut height = 0.0f32;
    a.iter()
        .take(length)
        .map(|&v| {
            height += v;
            (abs(height) * 255.9).clamp(0.0, 255.0) as u8
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fract_and_trunc_follow_the_sign() {
        assert_eq!(fract(-1.5), -0.5);
        assert_eq!(fract(1.5), 0.5);
        assert_eq!(trunc(-1.5), -1.0);
        assert!(is_negative(-0.0) && !is_negative(0.0));
        assert_eq!(copysign(2.0, -1.0), -2.0);
    }

    #[test]
    fn bitmap_accumulates_and_clamps() {
        assert_eq!(get_bitmap(&[0.5, 0.5, -1.0, 0.0], 4), vec![127, 255, 0, 0]);
        assert_eq!(get_bitmap(&[2.0], 1), vec![255]);
    }
}
