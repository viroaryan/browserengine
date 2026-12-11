//! Arbitrary-precision signed integers for JavaScript `BigInt`.
//!
//! Pure Rust (`#![forbid(unsafe_code)]`), hybrid representation: values in
//! `i64::MIN..=i64::MAX` are stored inline as `Small(i64)` with zero heap
//! allocations, and larger values use canonical little-endian base-2^32 limbs.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};

/// Safety cap on BigInt bit-length to prevent OOM from expressions like `2n ** 1000000000n`.
pub const MAX_BIGINT_BITS: usize = 1 << 20; // 1 Mbit (~128 KB)

#[derive(Clone, Debug)]
enum BigIntRepr {
    Small(i64),
    /// Canonical invariant: strictly outside `i64::MIN..=i64::MAX`, no trailing 0 limbs.
    Big { neg: bool, digits: Vec<u32> },
}

#[derive(Clone, Debug)]
pub struct BigInt {
    repr: BigIntRepr,
}

impl PartialEq for BigInt {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.repr, &other.repr) {
            (BigIntRepr::Small(a), BigIntRepr::Small(b)) => a == b,
            (BigIntRepr::Big { neg: na, digits: da }, BigIntRepr::Big { neg: nb, digits: db }) => {
                na == nb && da == db
            }
            _ => false,
        }
    }
}

impl Eq for BigInt {}

impl Hash for BigInt {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.repr {
            BigIntRepr::Small(v) => {
                0u8.hash(state);
                v.hash(state);
            }
            BigIntRepr::Big { neg, digits } => {
                1u8.hash(state);
                neg.hash(state);
                digits.hash(state);
            }
        }
    }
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

/// Converts a slice of `u32` magnitude limbs into a `Small(i64)` if within range.
#[inline]
fn try_i64_from_mag(neg: bool, digits: &[u32]) -> Option<i64> {
    match digits.len() {
        0 => Some(0),
        1 => {
            let v = digits[0] as i64;
            Some(if neg { -v } else { v })
        }
        2 => {
            let mag = (digits[0] as u64) | ((digits[1] as u64) << 32);
            if !neg {
                (mag <= i64::MAX as u64).then_some(mag as i64)
            } else if mag == (i64::MAX as u64) + 1 {
                Some(i64::MIN)
            } else if mag <= i64::MAX as u64 {
                Some(-(mag as i64))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Converts `(neg, digits)` to canonical `BigInt`.
fn from_parts(neg: bool, mut digits: Vec<u32>) -> BigInt {
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if let Some(v) = try_i64_from_mag(neg, &digits) {
        return BigInt { repr: BigIntRepr::Small(v) };
    }
    BigInt { repr: BigIntRepr::Big { neg, digits } }
}

#[inline]
fn i64_to_mag_limbs(v: i64, out: &mut [u32; 2]) -> (bool, usize) {
    if v == 0 {
        return (false, 0);
    }
    let neg = v < 0;
    let mag = v.unsigned_abs();
    let lo = mag as u32;
    let hi = (mag >> 32) as u32;
    out[0] = lo;
    if hi == 0 {
        (neg, 1)
    } else {
        out[1] = hi;
        (neg, 2)
    }
}

#[inline]
fn u64_to_digits(v: u64) -> Vec<u32> {
    if v == 0 {
        return Vec::new();
    }
    let lo = v as u32;
    let hi = (v >> 32) as u32;
    if hi == 0 { vec![lo] } else { vec![lo, hi] }
}

impl BigInt {
    #[inline]
    pub fn zero() -> Self {
        Self { repr: BigIntRepr::Small(0) }
    }

    #[inline]
    pub fn one() -> Self {
        Self { repr: BigIntRepr::Small(1) }
    }

    #[inline]
    pub fn from_i64(v: i64) -> Self {
        Self { repr: BigIntRepr::Small(v) }
    }

    #[inline]
    pub fn from_u64(v: u64) -> Self {
        if v <= i64::MAX as u64 {
            Self { repr: BigIntRepr::Small(v as i64) }
        } else {
            Self { repr: BigIntRepr::Big { neg: false, digits: u64_to_digits(v) } }
        }
    }

    #[inline]
    pub fn from_i128(v: i128) -> Self {
        if let Ok(s) = i64::try_from(v) {
            return Self::from_i64(s);
        }
        let neg = v < 0;
        let mag = v.unsigned_abs();
        let mut x = mag;
        let mut digits = Vec::with_capacity(4);
        while x != 0 {
            digits.push(x as u32);
            x >>= 32;
        }
        from_parts(neg, digits)
    }

    pub fn from_u128(v: u128) -> Self {
        if v <= i64::MAX as u128 {
            return Self::from_i64(v as i64);
        }
        let mut x = v;
        let mut digits = Vec::with_capacity(4);
        while x != 0 {
            digits.push(x as u32);
            x >>= 32;
        }
        from_parts(false, digits)
    }

    #[inline]
    pub fn as_i64(&self) -> Option<i64> {
        match self.repr {
            BigIntRepr::Small(v) => Some(v),
            BigIntRepr::Big { .. } => None,
        }
    }

    #[inline]
    fn with_limbs<R>(&self, f: impl FnOnce(bool, &[u32]) -> R) -> R {
        match &self.repr {
            BigIntRepr::Small(v) => {
                let mut buf = [0u32; 2];
                let (neg, len) = i64_to_mag_limbs(*v, &mut buf);
                f(neg, &buf[..len])
            }
            BigIntRepr::Big { neg, digits } => f(*neg, digits),
        }
    }

    /// Exact conversion from an integral finite `f64` (used by `BigInt(number)`).
    pub fn from_f64_exact(n: f64) -> Result<Self, &'static str> {
        if !n.is_finite() || n.fract() != 0.0 {
            return Err("Cannot convert non-integer number to a BigInt");
        }
        if n == 0.0 {
            return Ok(Self::zero());
        }
        if n >= i64::MIN as f64 && n < 9223372036854775808.0 {
            return Ok(Self::from_i64(n as i64));
        }
        let neg = n < 0.0;
        let bits = n.abs().to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32 - 1023;
        let mantissa = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
        let shift = exp - 52;
        let mag = Self::from_u64(mantissa);
        let res = if shift > 0 {
            mag.shl_usize(shift as usize).map_err(|_| "BigInt overflow")?
        } else if shift < 0 {
            mag.shr_mag_usize((-shift) as usize)
        } else {
            mag
        };
        Ok(if neg && !res.is_zero() { res.neg() } else { res })
    }

    /// Parses a JS BigInt literal (stripping optional trailing `n` and `_` separators).
    pub fn parse_literal(raw: &str) -> Result<Self, &'static str> {
        let s = raw.strip_suffix('n').unwrap_or(raw);
        if !s.contains('_') {
            return Self::parse_js_string(s);
        }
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
        // Fast path when all digits fit in `u64` without overflow.
        let max_fast_len = match radix {
            10 => 18,
            16 => 15,
            8 => 20,
            2 => 62,
            _ => 0,
        };
        if digits_str.len() <= max_fast_len {
            let mut val = 0u64;
            let mut ok = true;
            for b in digits_str.bytes() {
                let d = match b {
                    b'0'..=b'9' => (b - b'0') as u64,
                    b'a'..=b'f' => (b - b'a' + 10) as u64,
                    b'A'..=b'F' => (b - b'A' + 10) as u64,
                    _ => {
                        ok = false;
                        break;
                    }
                };
                if d >= radix as u64 {
                    ok = false;
                    break;
                }
                val = val * (radix as u64) + d;
            }
            if ok {
                if val == 0 {
                    return Ok(Self::zero());
                }
                if val <= i64::MAX as u64 {
                    return Ok(Self::from_i64(if neg { -(val as i64) } else { val as i64 }));
                }
            }
        }
        let mut digits: Vec<u32> = Vec::new();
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
            mul_add_small_vec(&mut digits, radix, d);
        }
        Ok(from_parts(neg, digits))
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        match &self.repr {
            BigIntRepr::Small(v) => *v == 0,
            BigIntRepr::Big { digits, .. } => digits.is_empty(),
        }
    }

    #[inline]
    pub fn is_neg(&self) -> bool {
        match &self.repr {
            BigIntRepr::Small(v) => *v < 0,
            BigIntRepr::Big { neg, digits } => *neg && !digits.is_empty(),
        }
    }

    #[inline]
    pub fn bit_len(&self) -> usize {
        match &self.repr {
            BigIntRepr::Small(v) => {
                if *v == 0 {
                    0
                } else {
                    64 - v.unsigned_abs().leading_zeros() as usize
                }
            }
            BigIntRepr::Big { digits, .. } => {
                let Some(&top) = digits.last() else {
                    return 0;
                };
                (digits.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
            }
        }
    }

    pub fn to_radix_string(&self, radix: u32) -> String {
        debug_assert!((2..=36).contains(&radix));
        if let BigIntRepr::Small(v) = self.repr {
            if radix == 10 {
                return v.to_string();
            }
            if v == 0 {
                return "0".to_string();
            }
            let mut mag = v.unsigned_abs();
            let mut buf = [0u8; 66];
            let mut pos = buf.len();
            let r = radix as u64;
            while mag > 0 {
                let d = (mag % r) as u8;
                mag /= r;
                pos -= 1;
                buf[pos] = if d < 10 { b'0' + d } else { b'a' + (d - 10) };
            }
            if v < 0 {
                pos -= 1;
                buf[pos] = b'-';
            }
            return std::str::from_utf8(&buf[pos..]).expect("ascii").to_string();
        }
        let BigIntRepr::Big { neg, digits } = &self.repr else { unreachable!() };
        if digits.is_empty() {
            return "0".to_string();
        }
        // Largest power of `radix` fitting in `u32` so we extract multiple digits per pass in-place.
        let (chunk_base, chunk_digits) = radix_chunk(radix);
        let mut cur = digits.clone();
        let mut chunks: Vec<u32> = Vec::with_capacity(cur.len() * 2 + 1);
        while !cur.is_empty() {
            chunks.push(div_rem_small_in_place(&mut cur, chunk_base));
        }
        let mut out = String::with_capacity(chunks.len() * chunk_digits + usize::from(*neg));
        if *neg {
            out.push('-');
        }
        let top = *chunks.last().expect("non-empty");
        push_radix_u32(&mut out, top, radix, 0);
        for &c in chunks[..chunks.len() - 1].iter().rev() {
            push_radix_u32(&mut out, c, radix, chunk_digits);
        }
        out
    }

    pub fn to_f64(&self) -> f64 {
        match &self.repr {
            BigIntRepr::Small(v) => *v as f64,
            BigIntRepr::Big { neg, digits } => {
                if digits.is_empty() {
                    return 0.0;
                }
                let bits = self.bit_len();
                if bits > 1024 {
                    return if *neg { f64::NEG_INFINITY } else { f64::INFINITY };
                }
                let mut val = 0.0f64;
                for &d in digits.iter().rev() {
                    val = val * 4294967296.0 + (d as f64);
                }
                if *neg { -val } else { val }
            }
        }
    }

    #[inline]
    pub fn to_u64_wrapping(&self) -> u64 {
        match &self.repr {
            BigIntRepr::Small(v) => *v as u64,
            BigIntRepr::Big { neg, digits } => {
                let lo = digits.first().copied().unwrap_or(0) as u64;
                let hi = digits.get(1).copied().unwrap_or(0) as u64;
                let mag = lo | (hi << 32);
                if *neg { mag.wrapping_neg() } else { mag }
            }
        }
    }

    #[inline]
    pub fn to_i64_wrapping(&self) -> i64 {
        self.to_u64_wrapping() as i64
    }

    pub fn abs(&self) -> Self {
        match &self.repr {
            BigIntRepr::Small(v) => match v.checked_abs() {
                Some(a) => Self::from_i64(a),
                None => Self::from_u64(v.unsigned_abs()),
            },
            BigIntRepr::Big { digits, .. } => Self { repr: BigIntRepr::Big { neg: false, digits: digits.clone() } },
        }
    }

    pub fn neg(&self) -> Self {
        match &self.repr {
            BigIntRepr::Small(v) => match v.checked_neg() {
                Some(n) => Self::from_i64(n),
                None => Self::from_u64(v.unsigned_abs()),
            },
            BigIntRepr::Big { neg, digits } => from_parts(!*neg, digits.clone()),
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
        for (i, &av_u32) in a.iter().enumerate() {
            let av = av_u32 as i64;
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
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            if let Some(s) = a.checked_add(*b) {
                return Self::from_i64(s);
            }
            return Self::from_i128((*a as i128) + (*b as i128));
        }
        self.with_limbs(|na, da| {
            other.with_limbs(|nb, db| {
                if na == nb {
                    from_parts(na, Self::add_mag(da, db))
                } else {
                    match Self::cmp_mag(da, db) {
                        Ordering::Equal => Self::zero(),
                        Ordering::Greater => from_parts(na, Self::sub_mag(da, db)),
                        Ordering::Less => from_parts(nb, Self::sub_mag(db, da)),
                    }
                }
            })
        })
    }

    pub fn sub(&self, other: &Self) -> Self {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            if let Some(d) = a.checked_sub(*b) {
                return Self::from_i64(d);
            }
            return Self::from_i128((*a as i128) - (*b as i128));
        }
        self.add(&other.neg())
    }

    pub fn mul(&self, other: &Self) -> Result<Self, &'static str> {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            if let Some(p) = a.checked_mul(*b) {
                return Ok(Self::from_i64(p));
            }
            return Ok(Self::from_i128((*a as i128) * (*b as i128)));
        }
        if self.is_zero() || other.is_zero() {
            return Ok(Self::zero());
        }
        if self.bit_len() + other.bit_len() > MAX_BIGINT_BITS {
            return Err("Maximum BigInt size exceeded");
        }
        Ok(self.with_limbs(|na, da| {
            other.with_limbs(|nb, db| {
                let mut out = vec![0u32; da.len() + db.len()];
                for (i, &a) in da.iter().enumerate() {
                    let mut carry = 0u64;
                    for (j, &b) in db.iter().enumerate() {
                        let prod = (a as u64) * (b as u64) + (out[i + j] as u64) + carry;
                        out[i + j] = prod as u32;
                        carry = prod >> 32;
                    }
                    out[i + db.len()] = carry as u32;
                }
                from_parts(na ^ nb, out)
            })
        }))
    }

    /// Fast remainder `%` without allocating a quotient when divisor is a single `u32` limb.
    pub fn rem(&self, other: &Self) -> Result<Self, &'static str> {
        if other.is_zero() {
            return Err("Division by zero");
        }
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            if *b == -1 {
                return Ok(Self::zero());
            }
            return Ok(Self::from_i64(*a % *b));
        }
        if let BigIntRepr::Small(b) = other.repr
            && b.unsigned_abs() <= u32::MAX as u64
        {
            let d = b.unsigned_abs();
            return Ok(self.with_limbs(|na, da| {
                let mut rem = 0u64;
                for &limb in da.iter().rev() {
                    rem = ((rem << 32) | (limb as u64)) % d;
                }
                let r = rem as i64;
                Self::from_i64(if na && r != 0 { -r } else { r })
            }));
        }
        Ok(self.div_rem(other)?.1)
    }

    /// Fast `%` against an inline `i64` divisor.
    pub fn rem_i64(&self, b: i64) -> Result<Self, &'static str> {
        if b == 0 {
            return Err("Division by zero");
        }
        if let BigIntRepr::Small(a) = self.repr {
            return Ok(Self::from_i64(if b == -1 { 0 } else { a % b }));
        }
        let mag = b.unsigned_abs();
        if mag <= u32::MAX as u64 {
            return Ok(self.with_limbs(|na, da| {
                let mut rem = 0u64;
                for &limb in da.iter().rev() {
                    rem = ((rem << 32) | (limb as u64)) % mag;
                }
                let r = rem as i64;
                Self::from_i64(if na && r != 0 { -r } else { r })
            }));
        }
        Ok(self.div_rem(&Self::from_i64(b))?.1)
    }

    /// Truncated division `(quotient, remainder)` matching JavaScript `/` and `%`.
    pub fn div_rem(&self, other: &Self) -> Result<(Self, Self), &'static str> {
        if other.is_zero() {
            return Err("Division by zero");
        }
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            if *b == -1 && *a == i64::MIN {
                return Ok((Self::from_u64(i64::MIN.unsigned_abs()), Self::zero()));
            }
            return Ok((Self::from_i64(*a / *b), Self::from_i64(*a % *b)));
        }
        if self.is_zero() {
            return Ok((Self::zero(), Self::zero()));
        }
        self.with_limbs(|na, da| {
            other.with_limbs(|nb, db| {
                match Self::cmp_mag(da, db) {
                    Ordering::Less => return Ok((Self::zero(), self.clone())),
                    Ordering::Equal => {
                        let q = if na ^ nb { Self::from_i64(-1) } else { Self::one() };
                        return Ok((q, Self::zero()));
                    }
                    Ordering::Greater => {}
                }
                // Fast path for single-limb divisor.
                if db.len() == 1 {
                    let (q_digits, r_small) = div_rem_small_slice(da, db[0]);
                    let q = from_parts(na ^ nb, q_digits);
                    let r_val = r_small as i64;
                    let r = Self::from_i64(if na && r_val != 0 { -r_val } else { r_val });
                    return Ok((q, r));
                }
                // Knuth's Algorithm D on 32-bit limbs.
                let (q_digits, rem_digits) = knuth_div_rem(da, db);
                Ok((from_parts(na ^ nb, q_digits), from_parts(na, rem_digits)))
            })
        })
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
        if let BigIntRepr::Small(1) = self.repr {
            return Ok(Self::one());
        }
        if let BigIntRepr::Small(-1) = self.repr {
            let odd = exp.with_limbs(|_, d| d.first().is_some_and(|x| x & 1 != 0));
            return Ok(Self::from_i64(if odd { -1 } else { 1 }));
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
        if let BigIntRepr::Small(v) = self.repr
            && bits < 64
            && let Some(shifted) = (v as i128).checked_shl(bits as u32)
            && let Ok(s) = i64::try_from(shifted)
        {
            return Ok(Self::from_i64(s));
        }
        if self.bit_len() + bits > MAX_BIGINT_BITS {
            return Err("Maximum BigInt size exceeded");
        }
        Ok(self.with_limbs(|neg, digits| {
            let word_shift = bits / 32;
            let bit_shift = bits % 32;
            let mut out = vec![0u32; word_shift + digits.len() + 1];
            if bit_shift == 0 {
                out[word_shift..word_shift + digits.len()].copy_from_slice(digits);
            } else {
                let mut carry = 0u32;
                for (i, &d) in digits.iter().enumerate() {
                    out[word_shift + i] = (d << bit_shift) | carry;
                    carry = d >> (32 - bit_shift);
                }
                out[word_shift + digits.len()] = carry;
            }
            from_parts(neg, out)
        }))
    }

    fn shr_mag_usize(&self, bits: usize) -> Self {
        self.with_limbs(|_, digits| {
            let word_shift = bits / 32;
            let bit_shift = bits % 32;
            if word_shift >= digits.len() {
                return Self::zero();
            }
            let mut out = Vec::with_capacity(digits.len() - word_shift);
            if bit_shift == 0 {
                out.extend_from_slice(&digits[word_shift..]);
            } else {
                for i in word_shift..digits.len() {
                    let lo = digits[i] >> bit_shift;
                    let hi = digits.get(i + 1).copied().unwrap_or(0) << (32 - bit_shift);
                    out.push(lo | hi);
                }
            }
            from_parts(false, out)
        })
    }

    fn shr_arith_usize(&self, bits: usize) -> Self {
        if self.is_zero() || bits == 0 {
            return self.clone();
        }
        if let BigIntRepr::Small(v) = self.repr {
            if bits >= 64 {
                return Self::from_i64(if v < 0 { -1 } else { 0 });
            }
            return Self::from_i64(v >> bits);
        }
        if !self.is_neg() {
            return self.shr_mag_usize(bits);
        }
        // Arithmetic right shift for negative numbers = floor(x / 2^bits) = -ceil(|x| / 2^bits).
        let lost_any = self.with_limbs(|_, digits| {
            let word_shift = bits / 32;
            let bit_shift = bits % 32;
            if digits.iter().take(word_shift.min(digits.len())).any(|&d| d != 0) {
                return true;
            }
            if bit_shift > 0 && word_shift < digits.len() {
                let mask = (1u32 << bit_shift) - 1;
                if digits[word_shift] & mask != 0 {
                    return true;
                }
            }
            false
        });
        let mut mag = self.shr_mag_usize(bits);
        if lost_any {
            mag = mag.add(&Self::one());
        }
        if mag.is_zero() {
            Self::zero()
        } else {
            mag.neg()
        }
    }

    pub fn shl(&self, shift: &Self) -> Result<Self, &'static str> {
        if let (BigIntRepr::Small(x), BigIntRepr::Small(s)) = (&self.repr, &shift.repr) {
            return shl_i64_inner(*x, *s).map_or_else(|| self.shl_slow(shift), Ok);
        }
        self.shl_slow(shift)
    }

    fn shl_slow(&self, shift: &Self) -> Result<Self, &'static str> {
        if shift.is_neg() {
            let pos = shift.abs();
            if pos.bit_len() > 32 {
                return Ok(if self.is_neg() { Self::from_i64(-1) } else { Self::zero() });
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
        if let (BigIntRepr::Small(x), BigIntRepr::Small(s)) = (&self.repr, &shift.repr) {
            return shr_i64_inner(*x, *s).map_or_else(|| self.shr_slow(shift), Ok);
        }
        self.shr_slow(shift)
    }

    fn shr_slow(&self, shift: &Self) -> Result<Self, &'static str> {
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
                return Ok(if self.is_neg() { Self::from_i64(-1) } else { Self::zero() });
            }
            Ok(self.shr_arith_usize(shift.to_u64_wrapping() as usize))
        }
    }

    /// `~x === -(x + 1)` in infinite two's complement.
    #[inline]
    pub fn bit_not(&self) -> Self {
        match self.repr {
            BigIntRepr::Small(v) => Self::from_i64(!v),
            BigIntRepr::Big { .. } => self.add(&Self::one()).neg(),
        }
    }

    fn to_twos_complement(&self, len: usize) -> Vec<u32> {
        self.with_limbs(|neg, digits| {
            let mut out = vec![0u32; len];
            let n = len.min(digits.len());
            out[..n].copy_from_slice(&digits[..n]);
            if neg {
                let mut carry = 1u64;
                for d in &mut out {
                    let v = (!*d as u64) + carry;
                    *d = v as u32;
                    carry = v >> 32;
                }
            }
            out
        })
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
        from_parts(neg, limbs)
    }

    pub fn bit_and(&self, other: &Self) -> Self {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            return Self::from_i64(*a & *b);
        }
        let len = self.limb_len().max(other.limb_len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() && other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x & y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    pub fn bit_or(&self, other: &Self) -> Self {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            return Self::from_i64(*a | *b);
        }
        let len = self.limb_len().max(other.limb_len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() || other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x | y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    pub fn bit_xor(&self, other: &Self) -> Self {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            return Self::from_i64(*a ^ *b);
        }
        let len = self.limb_len().max(other.limb_len()) + 1;
        let a = self.to_twos_complement(len);
        let b = other.to_twos_complement(len);
        let res_neg = self.is_neg() ^ other.is_neg();
        let limbs: Vec<u32> = a.iter().zip(&b).map(|(x, y)| x ^ y).collect();
        Self::from_twos_complement(limbs, res_neg)
    }

    fn limb_len(&self) -> usize {
        match &self.repr {
            BigIntRepr::Small(0) => 0,
            BigIntRepr::Small(v) => if v.unsigned_abs() > u32::MAX as u64 { 2 } else { 1 },
            BigIntRepr::Big { digits, .. } => digits.len(),
        }
    }

    /// `BigInt.asUintN(bits, x)`
    pub fn as_uint_n(&self, bits: usize) -> Self {
        if bits == 0 || self.is_zero() {
            return Self::zero();
        }
        if let BigIntRepr::Small(v) = self.repr
            && bits <= 64
        {
            let u = v as u64;
            let masked = if bits == 64 { u } else { u & ((1u64 << bits) - 1) };
            return Self::from_u64(masked);
        }
        let words = bits.div_ceil(32);
        let mut limbs = self.to_twos_complement(words);
        let rem = bits % 32;
        if rem != 0 {
            let mask = (1u32 << rem) - 1;
            limbs[words - 1] &= mask;
        }
        from_parts(false, limbs)
    }

    /// `BigInt.asIntN(bits, x)`
    pub fn as_int_n(&self, bits: usize) -> Self {
        if bits == 0 || self.is_zero() {
            return Self::zero();
        }
        if let BigIntRepr::Small(v) = self.repr
            && bits <= 64
        {
            if bits == 64 {
                return Self::from_i64(v);
            }
            let shift = 64 - bits;
            return Self::from_i64((v << shift) >> shift);
        }
        let u = self.as_uint_n(bits);
        let has_sign = u.with_limbs(|_, d| get_bit_slice(d, bits - 1));
        if has_sign {
            let mut pow2 = Vec::new();
            set_bit_vec(&mut pow2, bits);
            u.sub(&from_parts(false, pow2))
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
            } else if self.is_neg() {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        let n_neg = n < 0.0;
        if self.is_zero() {
            return Some(if n_neg { Ordering::Greater } else { Ordering::Less });
        }
        let self_neg = self.is_neg();
        if self_neg != n_neg {
            return Some(if self_neg { Ordering::Less } else { Ordering::Greater });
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

/// Fast `i64` left-shift returning `None` if overflow/out-of-range requires `Big`.
#[inline]
pub(crate) fn shl_i64_inner(x: i64, s: i64) -> Option<BigInt> {
    if s < 0 {
        let mag = s.unsigned_abs();
        if mag >= 64 {
            return Some(BigInt::from_i64(if x < 0 { -1 } else { 0 }));
        }
        return Some(BigInt::from_i64(x >> (mag as u32)));
    }
    if x == 0 {
        return Some(BigInt::zero());
    }
    if s < 64
        && let Some(shifted) = (x as i128).checked_shl(s as u32)
        && let Ok(small) = i64::try_from(shifted)
    {
        return Some(BigInt::from_i64(small));
    }
    None
}

/// Fast `i64` right-shift returning `None` if negative shift overflows `i64`.
#[inline]
pub(crate) fn shr_i64_inner(x: i64, s: i64) -> Option<BigInt> {
    if s >= 0 {
        if s >= 64 {
            return Some(BigInt::from_i64(if x < 0 { -1 } else { 0 }));
        }
        return Some(BigInt::from_i64(x >> (s as u32)));
    }
    if x == 0 {
        return Some(BigInt::zero());
    }
    let mag = s.unsigned_abs();
    if mag < 64
        && let Some(shifted) = (x as i128).checked_shl(mag as u32)
        && let Ok(small) = i64::try_from(shifted)
    {
        return Some(BigInt::from_i64(small));
    }
    None
}

impl Ord for BigInt {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        if let (BigIntRepr::Small(a), BigIntRepr::Small(b)) = (&self.repr, &other.repr) {
            return a.cmp(b);
        }
        match (self.is_neg(), other.is_neg()) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.with_limbs(|_, da| other.with_limbs(|_, db| Self::cmp_mag(da, db))),
            (true, true) => self.with_limbs(|_, da| other.with_limbs(|_, db| Self::cmp_mag(db, da))),
        }
    }
}

impl PartialOrd for BigInt {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ---------------------------------------------------------------------------
// Limb helpers

fn mul_add_small_vec(digits: &mut Vec<u32>, mul: u32, add: u32) {
    let mut carry = add as u64;
    for d in digits.iter_mut() {
        let prod = (*d as u64) * (mul as u64) + carry;
        *d = prod as u32;
        carry = prod >> 32;
    }
    if carry != 0 {
        digits.push(carry as u32);
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
}

fn div_rem_small_slice(digits: &[u32], divisor: u32) -> (Vec<u32>, u32) {
    let mut q = vec![0u32; digits.len()];
    let mut rem = 0u64;
    let d = divisor as u64;
    for i in (0..digits.len()).rev() {
        let cur = (rem << 32) | (digits[i] as u64);
        q[i] = (cur / d) as u32;
        rem = cur % d;
    }
    while q.last() == Some(&0) {
        q.pop();
    }
    (q, rem as u32)
}

fn div_rem_small_in_place(digits: &mut Vec<u32>, divisor: u32) -> u32 {
    let mut rem = 0u64;
    let d = divisor as u64;
    for slot in digits.iter_mut().rev() {
        let cur = (rem << 32) | (*slot as u64);
        *slot = (cur / d) as u32;
        rem = cur % d;
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    rem as u32
}

fn radix_chunk(radix: u32) -> (u32, usize) {
    if radix == 10 {
        return (1_000_000_000, 9);
    }
    let mut base = radix as u64;
    let mut digits = 1usize;
    while let Some(next) = base.checked_mul(radix as u64) {
        if next > u32::MAX as u64 {
            break;
        }
        base = next;
        digits += 1;
    }
    (base as u32, digits)
}

fn push_radix_u32(out: &mut String, mut v: u32, radix: u32, pad: usize) {
    let mut buf = [0u8; 32];
    let mut pos = buf.len();
    while v > 0 || (buf.len() - pos) < pad.max(1) {
        let d = (v % radix) as u8;
        v /= radix;
        pos -= 1;
        buf[pos] = if d < 10 { b'0' + d } else { b'a' + (d - 10) };
    }
    out.push_str(std::str::from_utf8(&buf[pos..]).expect("ascii"));
}

/// Knuth, TAOCP vol. 2, 4.3.1 Algorithm D: `(u / v, u % v)` on little-endian magnitudes.
/// Requires `v.len() >= 2`, `v` normalised (no trailing zero limb) and `u >= v`.
fn knuth_div_rem(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let n = v.len();
    let m = u.len() - n;
    // D1: normalise so the divisor's top limb has its high bit set.
    let s = v[n - 1].leading_zeros();
    let mut vn = vec![0u32; n];
    let mut un = vec![0u32; u.len() + 1];
    if s == 0 {
        vn.copy_from_slice(v);
        un[..u.len()].copy_from_slice(u);
    } else {
        for i in (1..n).rev() {
            vn[i] = (v[i] << s) | (v[i - 1] >> (32 - s));
        }
        vn[0] = v[0] << s;
        un[u.len()] = u[u.len() - 1] >> (32 - s);
        for i in (1..u.len()).rev() {
            un[i] = (u[i] << s) | (u[i - 1] >> (32 - s));
        }
        un[0] = u[0] << s;
    }
    let b: u64 = 1 << 32;
    let vtop = vn[n - 1] as u64;
    let vnext = vn[n - 2] as u64;
    let mut q = vec![0u32; m + 1];
    for j in (0..=m).rev() {
        // D3: estimate q̂ from the top two limbs, then correct it at most twice.
        let num = ((un[j + n] as u64) << 32) | un[j + n - 1] as u64;
        let mut qhat = num / vtop;
        let mut rhat = num % vtop;
        while qhat >= b || qhat * vnext > ((rhat << 32) | un[j + n - 2] as u64) {
            qhat -= 1;
            rhat += vtop;
            if rhat >= b {
                break;
            }
        }
        // D4: multiply and subtract.
        let mut borrow: i64 = 0;
        let mut carry: u64 = 0;
        for i in 0..n {
            let p = qhat * vn[i] as u64 + carry;
            carry = p >> 32;
            let t = un[i + j] as i64 - borrow - (p & 0xFFFF_FFFF) as i64;
            un[i + j] = t as u32;
            borrow = if t < 0 { 1 } else { 0 };
        }
        let t = un[j + n] as i64 - borrow - carry as i64;
        un[j + n] = t as u32;
        if t < 0 {
            // D6: q̂ was one too large; add the divisor back.
            qhat -= 1;
            let mut c: u64 = 0;
            for i in 0..n {
                let sum = un[i + j] as u64 + vn[i] as u64 + c;
                un[i + j] = sum as u32;
                c = sum >> 32;
            }
            un[j + n] = un[j + n].wrapping_add(c as u32);
        }
        q[j] = qhat as u32;
    }
    // D8: unnormalise the remainder.
    let mut r = vec![0u32; n];
    if s == 0 {
        r.copy_from_slice(&un[..n]);
    } else {
        for i in 0..n {
            r[i] = (un[i] >> s) | (un[i + 1] << (32 - s));
        }
    }
    while q.last() == Some(&0) {
        q.pop();
    }
    while r.last() == Some(&0) {
        r.pop();
    }
    (q, r)
}

#[cfg(test)]
fn shl_one_in_place(digits: &mut Vec<u32>) {
    let mut carry = 0u32;
    for d in digits.iter_mut() {
        let next_carry = *d >> 31;
        *d = (*d << 1) | carry;
        carry = next_carry;
    }
    if carry != 0 {
        digits.push(carry);
    }
}

fn get_bit_slice(digits: &[u32], bit: usize) -> bool {
    let limb = bit / 32;
    let off = bit % 32;
    digits.get(limb).is_some_and(|&d| ((d >> off) & 1) != 0)
}

fn set_bit_vec(digits: &mut Vec<u32>, bit: usize) {
    let limb = bit / 32;
    let off = bit % 32;
    if limb >= digits.len() {
        digits.resize(limb + 1, 0);
    }
    digits[limb] |= 1u32 << off;
}

#[cfg(test)]
mod div_tests {
    use super::*;

    /// The binary long division this replaced, kept as the reference.
    fn slow_div_rem(u: &[u32], v: &[u32]) -> (Vec<u32>, Vec<u32>) {
        let n_bits = u.len() * 32;
        let mut q: Vec<u32> = Vec::new();
        let mut r: Vec<u32> = Vec::new();
        for bit in (0..n_bits).rev() {
            shl_one_in_place(&mut r);
            if get_bit_slice(u, bit) {
                if r.is_empty() { r.push(1) } else { r[0] |= 1 }
            }
            if BigInt::cmp_mag(&r, v) != Ordering::Less {
                r = BigInt::sub_mag(&r, v);
                set_bit_vec(&mut q, bit);
            }
        }
        while q.last() == Some(&0) { q.pop(); }
        while r.last() == Some(&0) { r.pop(); }
        (q, r)
    }

    #[test]
    fn knuth_matches_long_division() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
        let mut checked = 0;
        for round in 0..4000 {
            let vl = 2 + (next() % 8) as usize;
            let ul = vl + (next() % 8) as usize;
            let pick = |x: u64, round: usize| -> u32 {
                // Mix in edge limbs (0, max, high bit) that stress q̂ correction.
                match (x >> 40) % 6 { 0 => 0, 1 => u32::MAX, 2 => 0x8000_0000, 3 => (round as u32) | 1, _ => x as u32 }
            };
            let mut u: Vec<u32> = (0..ul).map(|_| pick(next(), round)).collect();
            let mut v: Vec<u32> = (0..vl).map(|_| pick(next(), round)).collect();
            if u.last() == Some(&0) { *u.last_mut().unwrap() = 1; }
            if v.last() == Some(&0) { *v.last_mut().unwrap() = 1; }
            if BigInt::cmp_mag(&u, &v) == Ordering::Less { continue; }
            assert_eq!(knuth_div_rem(&u, &v), slow_div_rem(&u, &v), "u={u:?} v={v:?}");
            checked += 1;
        }
        assert!(checked > 1000);
        // A case where q̂ needs the add-back step (Knuth's classic example shape).
        let u = [0, 0, 0x8000_0000, 0x7FFF_FFFF];
        let v = [1, 0, 0x8000_0000];
        assert_eq!(knuth_div_rem(&u, &v), slow_div_rem(&u, &v));
    }

    #[test]
    fn signed_division_results() {
        let a = BigInt::parse_literal("123456789012345678901234567890123456789").unwrap();
        let b = BigInt::parse_literal("98765432109876543210987").unwrap();
        let (q, r) = a.div_rem(&b).unwrap();
        assert_eq!(q.to_radix_string(10), "1249999988609375");
        assert_eq!(r.to_radix_string(10), "14063317902772253664");
        let (q, r) = a.neg().div_rem(&b).unwrap();
        assert_eq!((q.to_radix_string(10), r.to_radix_string(10)), ("-1249999988609375".into(), "-14063317902772253664".into()));
    }
}
