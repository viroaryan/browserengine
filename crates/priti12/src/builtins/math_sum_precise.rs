//! `Math.sumPrecise(items)` (ECMA-262 §21.3.2.34): the exact sum of an iterable of
//! Numbers, rounded once to the nearest double.
//!
//! Every finite double is an integer multiple of 2^-1074, so the sum is kept exactly as
//! a two's complement integer in units of 2^-1074. The largest double is below 2^1024,
//! i.e. below 2^2098 units, and at most 2^53 values are summed, so 2176 bits (34 limbs)
//! hold any reachable sum with room to spare. The integer is rounded to a double only
//! at the end (round half to even), which is the spec's 𝔽(sum).

use super::arg;
use crate::heap::*;
use crate::value::*;
use crate::vm::Vm;

type R = Result<Val, Val>;

const LIMBS: usize = 34;

/// An exact sum of doubles, as a signed integer in units of 2^-1074.
#[derive(Clone, Debug)]
pub(crate) struct ExactSum {
    limbs: [u64; LIMBS],
}

impl Default for ExactSum {
    fn default() -> Self {
        Self::new()
    }
}

impl ExactSum {
    pub(crate) fn new() -> Self {
        ExactSum { limbs: [0; LIMBS] }
    }

    /// Adds a finite double exactly.
    pub(crate) fn add(&mut self, x: f64) {
        debug_assert!(x.is_finite());
        let bits = x.to_bits();
        let neg = bits >> 63 == 1;
        let biased = ((bits >> 52) & 0x7ff) as u32;
        let frac = bits & ((1u64 << 52) - 1);
        let (m, shift) = if biased == 0 { (frac, 0) } else { (frac | (1u64 << 52), biased - 1) };
        if m == 0 {
            return;
        }
        // m * 2^shift as limbs: it spans at most two limbs.
        let limb = (shift / 64) as usize;
        let off = shift % 64;
        let lo = m << off;
        let hi = if off == 0 { 0 } else { m >> (64 - off) };
        if neg {
            self.sub_at(limb, lo, hi);
        } else {
            self.add_at(limb, lo, hi);
        }
    }

    fn add_at(&mut self, limb: usize, lo: u64, hi: u64) {
        let (r, c1) = self.limbs[limb].overflowing_add(lo);
        self.limbs[limb] = r;
        let mut carry = u64::from(c1);
        let mut i = limb + 1;
        let (r, c2) = self.limbs[i].overflowing_add(hi);
        let (r, c3) = r.overflowing_add(carry);
        self.limbs[i] = r;
        carry = u64::from(c2) + u64::from(c3);
        i += 1;
        while carry != 0 && i < LIMBS {
            let (r, c) = self.limbs[i].overflowing_add(carry);
            self.limbs[i] = r;
            carry = u64::from(c);
            i += 1;
        }
    }

    fn sub_at(&mut self, limb: usize, lo: u64, hi: u64) {
        let (r, b1) = self.limbs[limb].overflowing_sub(lo);
        self.limbs[limb] = r;
        let mut borrow = u64::from(b1);
        let mut i = limb + 1;
        let (r, b2) = self.limbs[i].overflowing_sub(hi);
        let (r, b3) = r.overflowing_sub(borrow);
        self.limbs[i] = r;
        borrow = u64::from(b2) + u64::from(b3);
        i += 1;
        while borrow != 0 && i < LIMBS {
            let (r, b) = self.limbs[i].overflowing_sub(borrow);
            self.limbs[i] = r;
            borrow = u64::from(b);
            i += 1;
        }
    }

    /// The sum rounded to the nearest double (ties to even); an exact zero is +0.
    pub(crate) fn to_f64(&self) -> f64 {
        let neg = self.limbs[LIMBS - 1] >> 63 == 1;
        let mag = if neg { negate(&self.limbs) } else { self.limbs };
        let Some(top) = (0..LIMBS).rev().find(|&i| mag[i] != 0) else { return 0.0 };
        let h = top as u32 * 64 + 63 - mag[top].leading_zeros();
        let v = if h <= 52 {
            // Below 2^53 units, subnormals and the smallest normals have the integer
            // itself as their bit pattern.
            f64::from_bits(mag[0])
        } else {
            let shift = h - 52;
            let mut m = bits_at(&mag, shift, 53);
            let round_bit = bits_at(&mag, shift - 1, 1) == 1;
            let sticky = any_below(&mag, shift - 1);
            if round_bit && (sticky || m & 1 == 1) {
                m += 1;
            }
            let mut biased = u64::from(h) - 51;
            if m == 1u64 << 53 {
                m >>= 1;
                biased += 1;
            }
            if biased >= 0x7ff {
                f64::INFINITY
            } else {
                f64::from_bits((biased << 52) | (m - (1u64 << 52)))
            }
        };
        if neg { -v } else { v }
    }
}

fn negate(l: &[u64; LIMBS]) -> [u64; LIMBS] {
    let mut out = [0u64; LIMBS];
    let mut carry = 1u64;
    for i in 0..LIMBS {
        let (r, c) = (!l[i]).overflowing_add(carry);
        out[i] = r;
        carry = u64::from(c);
    }
    out
}

/// `n` (≤ 64) bits of `l` starting at bit `pos`.
fn bits_at(l: &[u64; LIMBS], pos: u32, n: u32) -> u64 {
    let i = (pos / 64) as usize;
    let off = pos % 64;
    let mut v = l[i] >> off;
    if off != 0 && i + 1 < LIMBS {
        v |= l[i + 1] << (64 - off);
    }
    if n == 64 { v } else { v & ((1u64 << n) - 1) }
}

/// Whether any bit below `pos` is set.
fn any_below(l: &[u64; LIMBS], pos: u32) -> bool {
    let i = (pos / 64) as usize;
    let off = pos % 64;
    l[..i].iter().any(|&x| x != 0) || (off != 0 && l[i] & ((1u64 << off) - 1) != 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    MinusZero,
    Finite,
    PlusInf,
    MinusInf,
    NaN,
}

pub(crate) fn sum_precise(vm: &mut Vm, _this: Val, args: &[Val], _nt: Option<ObjRef>) -> R {
    let items = arg(args, 0);
    if items.is_nullish() {
        return Err(vm.type_error_v("Math.sumPrecise called on null or undefined"));
    }
    let it = vm.get_iterator_v(&items)?;
    let mut state = State::MinusZero;
    let mut sum = ExactSum::new();
    let mut count = 0f64;
    while let Some(v) = vm.iter_next_v(&it)? {
        vm.native_tick()?;
        count += 1.0;
        if count >= 9007199254740992.0 {
            let e = vm.range_error_v("Math.sumPrecise: too many values");
            vm.iter_close_on_throw_v(&it);
            return Err(e);
        }
        let Val::Number(n) = v else {
            let e = vm.type_error_v("Math.sumPrecise: every value must be a Number");
            vm.iter_close_on_throw_v(&it);
            return Err(e);
        };
        if state == State::NaN {
            continue;
        }
        state = if n.is_nan() {
            State::NaN
        } else if n == f64::INFINITY {
            if state == State::MinusInf { State::NaN } else { State::PlusInf }
        } else if n == f64::NEG_INFINITY {
            if state == State::PlusInf { State::NaN } else { State::MinusInf }
        } else if !(n == 0.0 && n.is_sign_negative()) && matches!(state, State::MinusZero | State::Finite) {
            sum.add(n);
            State::Finite
        } else {
            state
        };
    }
    Ok(Val::Number(match state {
        State::NaN => f64::NAN,
        State::PlusInf => f64::INFINITY,
        State::MinusInf => f64::NEG_INFINITY,
        State::MinusZero => -0.0,
        State::Finite => sum.to_f64(),
    }))
}

#[cfg(test)]
mod tests {
    use super::ExactSum;

    fn sum(xs: &[f64]) -> f64 {
        let mut s = ExactSum::new();
        for &x in xs {
            s.add(x);
        }
        s.to_f64()
    }

    #[test]
    fn exact_cancellation() {
        assert_eq!(sum(&[1e20, 0.1, -1e20]), 0.1);
        assert_eq!(sum(&[0.1, 0.2]), 0.30000000000000004);
        assert_eq!(sum(&[1.0, 1e-300, -1.0]), 1e-300);
        assert_eq!(sum(&[2f64.powi(53), 1.0, 1.0]), 2f64.powi(53) + 2.0);
        assert_eq!(sum(&[1.0, -1.0]).to_bits(), 0.0f64.to_bits());
    }

    #[test]
    fn extremes() {
        assert_eq!(sum(&[f64::MAX, f64::MAX]), f64::INFINITY);
        assert_eq!(sum(&[-f64::MAX, -f64::MAX]), f64::NEG_INFINITY);
        assert_eq!(sum(&[f64::MAX, f64::MAX, -f64::MAX]), f64::MAX);
        let tiny = f64::from_bits(1);
        assert_eq!(sum(&[tiny, tiny, tiny]), f64::from_bits(3));
        assert_eq!(sum(&[-tiny]), -tiny);
        assert_eq!(sum(&[f64::MIN_POSITIVE, -tiny]), f64::from_bits(f64::MIN_POSITIVE.to_bits() - 1));
    }

    #[test]
    fn ties_to_even() {
        // 2^53 + 1 is halfway between 2^53 and 2^53 + 2: rounds to the even 2^53.
        assert_eq!(sum(&[2f64.powi(53), 1.0]), 2f64.powi(53));
        // 2^53 + 3 rounds to 2^53 + 4.
        assert_eq!(sum(&[2f64.powi(53), 3.0]), 2f64.powi(53) + 4.0);
        // Just above the halfway point rounds up.
        assert_eq!(sum(&[2f64.powi(53), 1.0, 2f64.powi(-60)]), 2f64.powi(53) + 2.0);
    }
}
