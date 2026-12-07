//! Arbitrary-precision signed integers for JavaScript `BigInt`.
//!
//! Pure Rust (`#![forbid(unsafe_code)]`), sign-magnitude representation in little-endian
//! base 2^32 limbs. Zero is always canonical (`neg = false`, `digits = []`).

use std::cmp::Ordering;
use std::fmt;

/// Safety cap on BigInt bit-length to prevent OOM from expressions like `2n ** 1000000000n`.
pub const MAX_BIGINT_BITS: usize = 1 << 20; // 1 Mbit (~128 KB)

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigInt {
    neg: bool,
    digits: Vec<u32>,
}

impl Default for BigInt {
    fn default() -> Self {
        Self::zero()
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_radix_string(10))
    }
}

impl BigInt {
    pub fn zero() -> Self {
        Self { neg: false, digits: Vec::new() }
    }

    pub fn one() -> Self {
        Self { neg: false, digits: vec![1] }
    }

    pub fn from_u64(v: u64) -> Self {
        if v == 0 {
            return Self::zero();
        }
        let lo = v as u32;
        let hi = (v >> 32) as u32;
        let digits = if hi == 0 { vec![lo] } else { vec![lo, hi] };
        Self { neg: false, digits }
    }

    pub fn from_i64(v: i64) -> Self {
        if v == 0 {
            return Self::zero();
        }
        let neg = v < 0;
        let mag = v.unsigned_abs();
        let mut r = Self::from_u64(mag);
        r.neg = neg;
        r
    }

    pub fn from_u128(v: u128) -> Self {
        if v == 0 {
            return Self::zero();
        }
        let mut x = v;
        let mut digits = Vec::new();
        while x != 0 {
            digits.push(x as u32);
            x >>= 32;
        }
        Self { neg: false, digits }
    }

    /// Exact conversion from an integral finite `f64` (used by `BigInt(number)`).
    pub fn from_f64_exact(n: f64) -> Result<Self, &'static str> {
        if !n.is_finite() || n.fract() != 0.0 {
            return Err("Cannot convert non-integer number to a BigInt");
        }
        if n == 0.0 {
            return Ok(Self::zero());
        }
        let neg = n < 0.0;
        let bits = n.abs().to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
        let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
        let shift = exp - 52;
        let mut mag = Self::from_u64(mantissa);
        if shift > 0 {
            mag = mag.shl_usize(shift as usize).map_err(|_| "BigInt overflow")?;
        } else if shift < 0 {
            mag = mag.shr_mag_usize((-shift) as usize);
        }
        if !mag.is_zero() {
            mag.neg = neg;
        }
        Ok(mag)
    }

    /// Parses a JS BigInt literal (stripping optional trailing `n` and `_` separators).
    pub fn parse_literal(raw: &str) -> Result<Self, &'static str> {
        let s = raw.strip_suffix('n').unwrap_or(raw);
        let clean: String = s.chars().filter(|&c| c != '_').collect();
        Self::parse_js_string(&clean)
    }

    /// Parses a JS string for `BigInt(str)` (`StringToBigInt`).
    pub fn parse_js_string(raw: &str) -> Result<Self, &'static str> {
        let s = raw.trim();
        if s.is_empty() {
            return Ok(Self::zero());
        }
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let (radix, digits_str) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            if neg || s.starts_with('+') {
                return Err("Cannot convert string to a BigInt");
            }
            (16u32, r)
        } else if let Some(r) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
            if neg || s.starts_with('+') {
                return Err("Cannot convert string to a BigInt");
            }
            (8u32, r)
        } else if let Some(r) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
            if neg || s.starts_with('+') {
                return Err("Cannot convert string to a BigInt");
            }
            (2u32, r)
        } else {
            (10u32, rest)
        };
        if digits_str.is_empty() {
            return Err("Cannot convert string to a BigInt");
        }
        let mut acc = Self::zero();
        for b in digits_str.bytes() {
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return Err("Cannot convert string to a BigInt"),
            };
            if d >= radix {
                return Err("Cannot convert string to a BigInt");
            }
            acc.mul_add_small(radix, d);
        }
        if !acc.is_zero() {
            acc.neg = neg;
        }
        Ok(acc)
    }

    pub fn is_zero(&self) -> bool {
        self.digits.is_empty()
    }

    pub fn is_neg(&self) -> bool {
        self.neg && !self.digits.is_empty()
    }

    pub fn bit_len(&self) -> usize {
        let Some(&top) = self.digits.last() else {
            return 0;
        };
        (self.digits.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    fn normalize(&mut self) {
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        if self.digits.is_empty() {
            self.neg = false;
        }
    }

    fn mul_add_small(&mut self, mul: u32, add: u32) {
        let mut carry = add as u64;
        for d in &mut self.digits {
            let prod = (*d as u64) * (mul as u64) + carry;
            *d = prod as u32;
            carry = prod >> 32;
        }
        if carry != 0 {
            self.digits.push(carry as u32);
        }
        self.normalize();
    }

    fn div_rem_small(&self, divisor: u32) -> (Self, u32) {
        let mut q = vec![0u32; self.digits.len()];
        let mut rem = 0u64;
        let d = divisor as u64;
        for i in (0..self.digits.len()).rev() {
            let cur = (rem << 32) | (self.digits[i] as u64);
            q[i] = (cur / d) as u32;
            rem = cur % d;
        }
        let mut res = Self { neg: false, digits: q };
        res.normalize();
        (res, rem as u32)
    }

    pub fn to_radix_string(&self, radix: u32) -> String {
        debug_assert!((2..=36).contains(&radix));
        if self.is_zero() {
            return "0".to_string();
        }
        let mut cur = Self { neg: false, digits: self.digits.clone() };
        let mut chars: Vec<char> = Vec::new();
        while !cur.is_zero() {
            let (q, r) = cur.div_rem_small(radix);
            let ch = if r < 10 { (b'0' + r as u8) as char } else { (b'a' + (r - 10) as u8) as char };
            chars.push(ch);
            cur = q;
        }
        if self.neg {
            chars.push('-');
        }
        chars.reverse();
        chars.into_iter().collect()
    }

    pub fn to_f64(&self) -> f64 {
        if self.is_zero() {
            return 0.0;
        }
        let bits = self.bit_len();
        if bits > 1024 {
            return if self.neg { f64::NEG_INFINITY } else { f64::INFINITY };
        }
        let mut val = 0.0f64;
        for &d in self.digits.iter().rev() {
            val = val * 4294967296.0 + (d as f64);
        }
        if self.neg { -val } else { val }
    }

    pub fn to_u64_wrapping(&self) -> u64 {
        let lo = self.digits.first().copied().unwrap_or(0) as u64;
        let hi = self.digits.get(1).copied().unwrap_or(0) as u64;
        let mag = lo | (hi << 32);
        if self.neg { mag.wrapping_neg() } else { mag }
    }

    pub fn to_i64_wrapping(&self) -> i64 {
        self.to_u64_wrapping() as i64
    }

    pub fn abs(&self) -> Self {
        Self { neg: false, digits: self.digits.clone() }
    }

    pub fn neg(&self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self { neg: !self.neg, digits: self.digits.clone() }
        }
    }

    fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
        match a.len().cmp(&b.len()) {
            Ordering::Equal => {
                for i in (0..a.len()).rev() {
                    match a[i].cmp(&b[i]) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                }
                Ordering::Equal
            }
            ord => ord,
        }
    }

    fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let n = a.len().max(b.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u64;
        for i in 0..n {
            let av = a.get(i).copied().unwrap_or(0) as u64;
            let bv = b.get(i).copied().unwrap_or(0) as u64;
            let sum = av + bv + carry;
            out.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        out
    }

    /// Requires `a >= b`.
    fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut borrow = 0i64;
        for i in 0..a.len() {
            let av = a[i] as i64;
            let bv = b.get(i).copied().unwrap_or(0) as i64;
            let mut diff = av - bv - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u32);
        }
        while out.last() == Some(&0) {
            out.pop();
        }
        out
    }

    pub fn add(&self, other: &Self) -> Self {
        if self.neg == other.neg {
            let mut r = Self { neg: self.neg, digits: Self::add_mag(&self.digits, &other.digits) };
            r.normalize();
            r
        } else {
            match Self::cmp_mag(&self.digits, &other.digits) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => {
                    let mut r = Self { neg: self.neg, digits: Self::sub_mag(&self.digits, &other.digits) };
                    r.normalize();
                    r
                }
                Ordering::Less => {
                    let mut r = Self { neg: other.neg, digits: Self::sub_mag(&other.digits, &self.digits) };
                    r.normalize();
                    r
                }
            }
        }
    }

    pub fn sub(&self, other: &Self) -> Self {
        self.add(&other.neg())
    }

    pub fn mul(&self, other: &Self) -> Result<Self, &'static str> {
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        if self.bit_len() + other.bit_len() > MAX_BIGINT_BITS {
            return Err("Maximum BigInt size exceeded");
        }
        let mut out = vec![0u32; self.digits.len() + other.digits.len()];
        for (i, &a) in self.digits.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.digits.iter().enumerate() {
                let prod = (a as u64) * (b as u64) + (out[i + j] as u64) + carry;
                out[i + j] = prod as u32;
                carry = prod >> 32;
            }
            out[i + other.digits.len()] = carry as u32;
        }
        let mut r = Self { neg: self.neg ^ other.neg, digits: out };
        r.normalize();
        Ok(r)
    }

    fn get_bit(&self, bit: usize) -> bool {
        let limb = bit / 32;
        let off = bit % 32;
        self.digits.get(limb).is_some_and(|&d| ((d >> off) & 1) != 0)
    }

    fn set_bit(&mut self, bit: usize) {
        let limb = bit / 32;
        let off = bit % 32;
        if limb >= self.digits.len() {
            self.digits.resize(limb + 1, 0);
        }
        self.digits[limb] |= 1u32 << off;
    }

    /// Truncated division `(quotient, remainder)` matching JavaScript `/` and `%`.
    pub fn div_rem(&self, other: &Self) -> Result<(Self, Self), &'static str> {
        if other.is_zero() {
            return Err("Division by zero");
        }
        if self.is_zero() {
            return Ok((Self::zero(), Self::zero()));
        }
        match Self::cmp_mag(&self.digits, &other.digits) {
            Ordering::Less => return Ok((Self::zero(), self.clone())),
            Ordering::Equal => {
                let mut q = Self::one();
                q.neg = self.neg ^ other.neg;
                return Ok((q, Self::zero()));
            }
            Ordering::Greater => {}
        }
        // Fast path for single-limb divisor.
        if other.digits.len() == 1 {
            let (mut q, r_small) = self.div_rem_small(other.digits[0]);
            if !q.is_zero() {
                q.neg = self.neg ^ other.neg;
            }
            let mut r = Self::from_u64(r_small as u64);
            if !r.is_zero() {
                r.neg = self.neg;
            }
            return Ok((q, r));
        }
        // Binary long division on magnitudes.
        let n_bits = self.bit_len();
        let divisor_abs = other.abs();
        let mut q = Self::zero();
        let mut rem = Self::zero();
        for bit in (0..n_bits).rev() {
            rem.shl_one_in_place();
            if self.get_bit(bit) {
                if rem.digits.is_empty() {
                    rem.digits.push(1);
                } else {
                    rem.digits[0] |= 1;
                }
            }
            if Self::cmp_mag(&rem.digits, &divisor_abs.digits) != Ordering::Less {
                rem.digits = Self::sub_mag(&rem.digits, &divisor_abs.digits);
                rem.normalize();
                q.set_bit(bit);
            }
        }
        q.normalize();
        if !q.is_zero() {
            q.neg = self.neg ^ other.neg;
        }
        if !rem.is_zero() {
            rem.neg = self.neg;
        }
        Ok((q, rem))
    }

    fn shl_one_in_place(&mut self) {
        let mut carry = 0u32;
        for d in &mut self.digits {
            let next_carry = *d >> 31;
            *d = (*d << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.digits.push(carry);
        }
    }

    pub fn pow(&self, exp: &Self) -> Result<Self, &'static str> {
        if exp.is_neg() {
            return Err("Exponent must be positive");
        }
        if exp.is_zero() {
            return Ok(Self::one());
        }
        if self.is_zero() {
            return Ok(Self::zero());
        }
        if self.digits.len() == 1 && self.digits[0] == 1 {
            return Ok(if self.neg && exp.get_bit(0) { Self::one().neg() } else { Self::one() });
        }
        let exp_bits = exp.bit_len();
        if exp_bits > 32 {
            return Err("Maximum BigInt size exceeded");
        }
        let mut e = exp.to_u64_wrapping();
        if (self.bit_len() as u64).saturating_mul(e) > MAX_BIGINT_BITS as u64 {
            return Err("Maximum BigInt size exceeded");
        }
        let mut base = self.clone();
        let mut acc = Self::one();
        while e > 0 {
            if e & 1 != 0 {
                acc = acc.mul(&base)?;
            }
            e >>= 1;
            if e > 0 {
                base = base.mul(&base)?;
            }
        }
        Ok(acc)
    }

    fn shl_usize(&self, bits: usize) -> Result<Self, &'static str> {
        if self.is_zero() || bits == 0 {
            return Ok(self.clone());
        }
        if self.bit_len() + bits > MAX_BIGINT_BITS {
            return Err("Maximum BigInt size exceeded");
        }
        let word_shift = bits / 32;
        let bit_shift = bits % 32;
        let mut out = vec![0u32; word_shift + self.digits.len() + 1];
        if bit_shift == 0 {
            out[word_shift..word_shift + self.digits.len()].copy_from_slice(&self.digits);
        } else {
            let mut carry = 0u32;
            for (i, &d) in self.digits.iter().enumerate() {
                out[word_shift + i] = (d << bit_shift) | carry;
                carry = d >> (32 - bit_shift);
            }
            out[word_shift + self.digits.len()] = carry;
        }
        let mut r = Self { neg: self.neg, digits: out };
        r.normalize();
        Ok(r)
    }

    fn shr_mag_usize(&self, bits: usize) -> Self {
        let word_shift = bits / 32;
        let bit_shift = bits % 32;
        if word_shift >= self.digits.len() {
            return Self::zero();
        }
        let mut out = Vec::with_capacity(self.digits.len() - word_shift);
        if bit_shift == 0 {
            out.extend_from_slice(&self.digits[word_shift..]);
        } else {
            for i in word_shift..self.digits.len() {
                let lo = self.digits[i] >> bit_shift;
                let hi = self.digits.get(i + 1).copied().unwrap_or(0) << (32 - bit_shift);
                out.push(lo | hi);
            }
        }
        let mut r = Self { neg: false, digits: out };
        r.normalize();
        r
    }

    fn shr_arith_usize(&self, bits: usize) -> Self {
        if self.is_zero() || bits == 0 {
            return self.clone();
        }
        if !self.neg {
            return self.shr_mag_usize(bits);
        }
        // Arithmetic right shift for negative numbers = floor(x / 2^bits) = -ceil(|x| / 2^bits).
        let word_shift = bits / 32;
        let bit_shift = bits % 32;
        let mut lost_any = false;
        for i in 0..word_shift.min(self.digits.len()) {
            if self.digits[i] != 0 {
                lost_any = true;
                break;
            }
        }
        if !lost_any && bit_shift > 0 && word_shift < self.digits.len() {
            let mask = (1u32 << bit_shift) - 1;
            if self.digits[word_shift] & mask != 0 {
                lost_any = true;
            }
        }
        let mut mag = self.shr_mag_usize(bits);
        if lost_any {
            mag = mag.add(&Self::one());
        }
        if mag.is_zero() {
            Self::zero()
        } else {
            mag.neg = true;
            mag
        }
    }

    pub fn shl(&self, shift: &Self) -> Result<Self, &'static str> {
        if shift.is_neg() {
            let pos = shift.abs();
            if pos.bit_len() > 32 {
                return Ok(if self.is_neg() { Self::one().neg() } else { Self::zero() });
            }
            Ok(self.shr_arith_usize(pos.to_u64_wrapping() as usize))
        } else {
            if self.is_zero() {
                return Ok(Self::zero());
            }
            if shift.bit_len() > 32 {
                return Err("Maximum BigInt size exceeded");
            }
            self.shl_usize(shift.to_u64_wrapping() as usize)
        }
    }

    pub fn shr(&self, shift: &Self) -> Result<Self, &'static str> {
        if shift.is_neg() {
            let pos = shift.abs();
            if self.is_zero() {
                return Ok(Self::zero());
            }
            if pos.bit_len() > 32 {
                return Err("Maximum BigInt size exceeded");
            }
            self.shl_usize(pos.to_u64_wrapping() as usize)
        } else {
            if shift.bit_len() > 32 {
                return Ok(if self.is_neg() { Self::one().neg() } else { Self::zero() });
            }
            Ok(self.shr_arith_usize(shift.to_u64_wrapping() as usize))
        }
    }

    /// `~x === -(x + 1)` in infinite two's complement.
    pub fn bit_not(&self) -> Self {
        self.add(&Self::one()).neg()
    }

    /// Converts magnitude to `len` little-endian two's complement limbs.
    fn to_twos_complement(&self, len: usize) -> Vec<u32> {
        let mut out = vec![0u32; len];
        for i in 0..len.min(self.digits.len()) {
            out[i] = self.digits[i];
        }
        if self.neg {
            let mut carry = 1u64;
            for d in &mut out {
                let v = (!*d as u64) + carry;
                *d = v as u32;
                carry = v >> 32;
            }
        }
        out
    }

    fn from_twos_complement(mut limbs: Vec<u32>, neg: bool) -> Self {
        if neg {
            let mut carry = 1u64;
            for d in &mut limbs {
                let v = (!*d as u64) + carry;
                *d = v as u32;
                carry = v >> 32;
            }
        }
        let mut r = Self { neg, digits: limbs };
        r.normalize();
        r
    }

    pub fn bit_and(&self, other: &Self) -> Self {
        let len = self.digits.len().max(other.digits.len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() && other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x & y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    pub fn bit_or(&self, other: &Self) -> Self {
        let len = self.digits.len().max(other.digits.len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() || other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x | y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    pub fn bit_xor(&self, other: &Self) -> Self {
        let len = self.digits.len().max(other.digits.len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() ^ other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x ^ y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    /// `BigInt.asUintN(bits, x)`
    pub fn as_uint_n(&self, bits: usize) -> Self {
        if bits == 0 || self.is_zero() {
            return Self::zero();
        }
        let words = bits.div_ceil(32);
        let mut limbs = self.to_twos_complement(words);
        let rem = bits % 32;
        if rem != 0 {
            let mask = (1u32 << rem) - 1;
            limbs[words - 1] &= mask;
        }
        let mut r = Self { neg: false, digits: limbs };
        r.normalize();
        r
    }

    /// `BigInt.asIntN(bits, x)`
    pub fn as_int_n(&self, bits: usize) -> Self {
        if bits == 0 || self.is_zero() {
            return Self::zero();
        }
        let u = self.as_uint_n(bits);
        if u.get_bit(bits - 1) {
            // Subtract 2^bits
            let mut pow2 = Self::zero();
            pow2.set_bit(bits);
            u.sub(&pow2)
        } else {
            u
        }
    }

    /// Exact mathematical comparison between a `BigInt` and an IEEE-754 `f64` (per ES spec).
    pub fn cmp_f64(&self, n: f64) -> Option<Ordering> {
        if n.is_nan() {
            return None;
        }
        if n.is_infinite() {
            return Some(if n.is_sign_positive() { Ordering::Less } else { Ordering::Greater });
        }
        if n == 0.0 {
            return Some(if self.is_zero() {
                Ordering::Equal
            } else if self.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let n_neg = n < 0.0;
        if self.is_zero() {
            return Some(if n_neg { Ordering::Greater } else { Ordering::Less });
        }
        if self.neg != n_neg {
            return Some(if self.neg { Ordering::Less } else { Ordering::Greater });
        }
        let floor_n = n.trunc();
        let int_part = Self::from_f64_exact(floor_n).ok()?;
        match self.cmp(&int_part) {
            Ordering::Equal => {
                let frac = n.fract();
                if frac == 0.0 {
                    Some(Ordering::Equal)
                } else if frac > 0.0 {
                    Some(Ordering::Less)
                } else {
                    Some(Ordering::Greater)
                }
            }
            ord => Some(ord),
        }
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_neg(), other.is_neg()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => Self::cmp_mag(&self.digits, &other.digits),
            (true, true) => Self::cmp_mag(&other.digits, &self.digits),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
