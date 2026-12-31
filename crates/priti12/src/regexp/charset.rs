//! Code point sets for the RegExp engine: sorted, non-overlapping inclusive ranges with
//! union / intersection / difference / complement, Unicode property lookup and
//! case-folding closure.

use crate::unicode_tables as ut;

pub const MAX_CP: u32 = 0x10_FFFF;

/// A set of code points (or UTF-16 code units in non-Unicode mode) as sorted,
/// non-overlapping, non-adjacent inclusive ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CharSet {
    ranges: Vec<(u32, u32)>,
}

impl CharSet {
    pub fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    pub fn from_ranges(ranges: &[(u32, u32)]) -> Self {
        let mut s = Self { ranges: ranges.to_vec() };
        s.normalize();
        s
    }

    pub fn single(c: u32) -> Self {
        Self { ranges: vec![(c, c)] }
    }

    pub fn range(lo: u32, hi: u32) -> Self {
        Self { ranges: vec![(lo, hi)] }
    }

    pub fn all(max: u32) -> Self {
        Self { ranges: vec![(0, max)] }
    }

    pub fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Number of code points in the set (saturating).
    pub fn len(&self) -> u64 {
        self.ranges.iter().map(|&(a, b)| u64::from(b - a) + 1).sum()
    }

    /// The single member, if the set has exactly one.
    pub fn as_single(&self) -> Option<u32> {
        match self.ranges.as_slice() {
            [(a, b)] if a == b => Some(*a),
            _ => None,
        }
    }

    pub fn add(&mut self, c: u32) {
        self.add_range(c, c);
    }

    pub fn add_range(&mut self, lo: u32, hi: u32) {
        debug_assert!(lo <= hi);
        // Fast path: appending in order.
        if let Some(last) = self.ranges.last_mut() {
            if lo > last.1.saturating_add(1) {
                self.ranges.push((lo, hi));
                return;
            }
            if lo >= last.0 {
                last.1 = last.1.max(hi);
                return;
            }
        } else {
            self.ranges.push((lo, hi));
            return;
        }
        self.ranges.push((lo, hi));
        self.normalize();
    }

    pub fn add_set(&mut self, other: &CharSet) {
        if other.ranges.is_empty() {
            return;
        }
        if self.ranges.is_empty() {
            self.ranges.clone_from(&other.ranges);
            return;
        }
        self.ranges.extend_from_slice(&other.ranges);
        self.normalize();
    }

    fn normalize(&mut self) {
        self.ranges.sort_unstable();
        let mut out: Vec<(u32, u32)> = Vec::with_capacity(self.ranges.len());
        for &(a, b) in &self.ranges {
            if let Some(last) = out.last_mut()
                && a <= last.1.saturating_add(1)
            {
                last.1 = last.1.max(b);
                continue;
            }
            out.push((a, b));
        }
        self.ranges = out;
    }

    pub fn contains(&self, c: u32) -> bool {
        // Binary search over ranges.
        let r = &self.ranges;
        if r.len() <= 4 {
            return r.iter().any(|&(a, b)| c >= a && c <= b);
        }
        r.binary_search_by(|&(a, b)| {
            if c < a {
                std::cmp::Ordering::Greater
            } else if c > b {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        }).is_ok()
    }

    /// Complement within `0..=max`.
    pub fn complement(&self, max: u32) -> CharSet {
        let mut out = Vec::with_capacity(self.ranges.len() + 1);
        let mut next = 0u32;
        for &(a, b) in &self.ranges {
            if a > max {
                break;
            }
            if a > next {
                out.push((next, a - 1));
            }
            if b >= max {
                return CharSet { ranges: out };
            }
            next = b + 1;
        }
        if next <= max {
            out.push((next, max));
        }
        CharSet { ranges: out }
    }

    pub fn intersect(&self, other: &CharSet) -> CharSet {
        let (mut i, mut j) = (0, 0);
        let mut out = Vec::new();
        while i < self.ranges.len() && j < other.ranges.len() {
            let (a1, b1) = self.ranges[i];
            let (a2, b2) = other.ranges[j];
            let lo = a1.max(a2);
            let hi = b1.min(b2);
            if lo <= hi {
                out.push((lo, hi));
            }
            if b1 < b2 {
                i += 1;
            } else {
                j += 1;
            }
        }
        CharSet { ranges: out }
    }

    pub fn subtract(&self, other: &CharSet) -> CharSet {
        if other.ranges.is_empty() {
            return self.clone();
        }
        self.intersect(&other.complement(u32::MAX - 1))
    }

    /// Smallest member, if any.
    pub fn min(&self) -> Option<u32> {
        self.ranges.first().map(|r| r.0)
    }

    /// Restricts the set to `0..=max`.
    pub fn clamp(&mut self, max: u32) {
        self.ranges.retain(|r| r.0 <= max);
        if let Some(last) = self.ranges.last_mut() {
            last.1 = last.1.min(max);
        }
    }

    /// 128-bit mask of the ASCII members.
    pub fn ascii_mask(&self) -> u128 {
        let mut m = 0u128;
        for &(a, b) in &self.ranges {
            if a >= 128 {
                break;
            }
            for c in a..=b.min(127) {
                m |= 1u128 << c;
            }
        }
        m
    }

    /// Adds every case-insensitive equivalent of every member, using the orbit table
    /// for the active mode. The result is closed under case equivalence.
    pub fn close_over_case(&mut self, unicode: bool) {
        // A few members (a literal character, a short class): follow each one's orbit with
        // binary searches instead of a pass over the whole table per character.
        if self.len() <= 32 {
            let members: Vec<u32> = self.ranges.iter().flat_map(|&(a, b)| a..=b).collect();
            for c in members {
                let mut x = fold_next(c, unicode);
                let mut steps = 0;
                while x != c && steps < 8 {
                    self.add(x);
                    x = fold_next(x, unicode);
                    steps += 1;
                }
                if x != c {
                    // Not a short cycle: fall back to the full closure for this set.
                    self.close_over_case_full(unicode);
                    return;
                }
            }
            return;
        }
        self.close_over_case_full(unicode);
    }

    fn close_over_case_full(&mut self, unicode: bool) {
        let table = fold_table(unicode);
        let mut extra = CharSet::new();
        for &(a, b) in table {
            if self.contains(a) && !self.contains(b) {
                extra.add(b);
            }
        }
        if extra.is_empty() {
            return;
        }
        // Orbits are at most a few members long; a couple of extra passes close them.
        loop {
            self.add_set(&extra);
            let mut more = CharSet::new();
            for &(a, b) in table {
                if extra.contains(a) && !self.contains(b) {
                    more.add(b);
                }
            }
            if more.is_empty() {
                break;
            }
            extra = more;
        }
    }
}

/// The case-equivalence orbit table: pairs `(c, next)` sorted by `c`.
pub fn fold_table(unicode: bool) -> &'static [(u32, u32)] {
    if unicode { ut::FOLD_U } else { ut::FOLD_LEGACY }
}

/// Next member of `c`'s case-equivalence orbit (or `c` itself).
#[inline]
pub fn fold_next(c: u32, unicode: bool) -> u32 {
    let t = fold_table(unicode);
    match t.binary_search_by_key(&c, |p| p.0) {
        Ok(i) => t[i].1,
        Err(_) => c,
    }
}

/// A canonical representative of `c`'s case-equivalence class (its smallest member).
#[inline]
pub fn canonical(c: u32, unicode: bool) -> u32 {
    if c < 128 {
        if (b'A' as u32..=b'Z' as u32).contains(&c) {
            return c;
        }
        if (b'a' as u32..=b'z' as u32).contains(&c) {
            // 'k' and 's' have non-ASCII partners in Unicode mode, but the smallest
            // member of their orbit is still the uppercase ASCII letter.
            return c - 32;
        }
        return c;
    }
    let mut best = c;
    let mut cur = fold_next(c, unicode);
    let mut guard = 0;
    while cur != c && guard < 8 {
        best = best.min(cur);
        cur = fold_next(cur, unicode);
        guard += 1;
    }
    best
}

fn lookup<T: Copy>(table: &[(&'static str, T)], name: &str) -> Option<T> {
    table.binary_search_by(|e| e.0.cmp(name)).ok().map(|i| table[i].1)
}

/// The result of resolving `\p{...}`.
pub enum PropertySet {
    Chars(CharSet),
    /// A property of strings (v flag only): every member string.
    Strings(&'static [&'static str]),
}

/// Resolves the contents of `\p{...}` per ECMA-262 UnicodeMatchProperty /
/// UnicodeMatchPropertyValue. Names are case-sensitive and loose matching is not allowed.
pub fn resolve_property(body: &str, unicode_sets: bool) -> Option<PropertySet> {
    if let Some((name, value)) = body.split_once('=') {
        if value.is_empty() || value.contains('=') {
            return None;
        }
        let ranges = match name {
            "General_Category" | "gc" => {
                let i = lookup(ut::GC_VALUES, value)?;
                ut::GC[i as usize].1
            }
            "Script" | "sc" => {
                let i = lookup(ut::SCRIPT_VALUES, value)?;
                ut::SC[i as usize].1
            }
            "Script_Extensions" | "scx" => {
                let i = lookup(ut::SCRIPT_VALUES, value)?;
                ut::SCX[i as usize].1
            }
            _ => return None,
        };
        return Some(PropertySet::Chars(CharSet { ranges: ranges.to_vec() }));
    }
    if let Ok(i) = ut::LONE.binary_search_by(|e| e.0.cmp(body)) {
        let (_, kind, idx) = ut::LONE[i];
        let ranges = if kind == 0 { ut::BINARY[idx as usize].1 } else { ut::GC[idx as usize].1 };
        return Some(PropertySet::Chars(CharSet { ranges: ranges.to_vec() }));
    }
    if unicode_sets && let Some(list) = lookup(ut::STRING_PROPS, body) {
        return Some(PropertySet::Strings(list));
    }
    None
}

fn binary_property(name: &str) -> &'static [(u32, u32)] {
    lookup(ut::BINARY, name).unwrap_or(&[])
}

fn in_ranges(r: &[(u32, u32)], c: u32) -> bool {
    r.binary_search_by(|&(a, b)| {
        if c < a {
            std::cmp::Ordering::Greater
        } else if c > b {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

/// `ID_Start` (Unicode 17), used for identifiers and RegExp group names.
pub fn is_id_start(c: u32) -> bool {
    if c < 128 {
        return (c as u8).is_ascii_alphabetic();
    }
    in_ranges(binary_property("ID_Start"), c)
}

/// `ID_Continue` (Unicode 17), used for identifiers and RegExp group names.
pub fn is_id_continue(c: u32) -> bool {
    if c < 128 {
        return (c as u8).is_ascii_alphanumeric() || c == u32::from(b'_');
    }
    in_ranges(binary_property("ID_Continue"), c)
}

pub fn digit_set() -> CharSet {
    CharSet::range(0x30, 0x39)
}

pub fn word_set() -> CharSet {
    CharSet::from_ranges(&[(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)])
}

/// WhiteSpace and LineTerminator code points (`\s`).
pub fn space_set() -> CharSet {
    CharSet::from_ranges(&[
        (0x09, 0x0D),
        (0x20, 0x20),
        (0xA0, 0xA0),
        (0x1680, 0x1680),
        (0x2000, 0x200A),
        (0x2028, 0x2029),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
        (0xFEFF, 0xFEFF),
    ])
}

pub fn line_terminators() -> CharSet {
    CharSet::from_ranges(&[(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_algebra() {
        let a = CharSet::from_ranges(&[(10, 20), (30, 40)]);
        let b = CharSet::from_ranges(&[(15, 35)]);
        assert_eq!(a.intersect(&b).ranges(), &[(15, 20), (30, 35)]);
        assert_eq!(a.subtract(&b).ranges(), &[(10, 14), (36, 40)]);
        assert_eq!(a.complement(50).ranges(), &[(0, 9), (21, 29), (41, 50)]);
        let mut c = a.clone();
        c.add_set(&b);
        assert_eq!(c.ranges(), &[(10, 40)]);
        assert!(c.contains(25) && !c.contains(41));
    }

    #[test]
    fn properties_resolve() {
        let Some(PropertySet::Chars(greek)) = resolve_property("Script=Greek", false) else { panic!() };
        assert!(greek.contains(0x3B1) && !greek.contains(0x61));
        let Some(PropertySet::Chars(l)) = resolve_property("L", false) else { panic!() };
        assert!(l.contains(0x4E00) && l.contains(0x61) && !l.contains(0x30));
        assert!(resolve_property("Script=NotAScript", false).is_none());
        assert!(resolve_property("RGI_Emoji", false).is_none());
        assert!(matches!(resolve_property("RGI_Emoji", true), Some(PropertySet::Strings(_))));
        assert!(resolve_property("ascii", false).is_none(), "names are case-sensitive");
    }

    #[test]
    fn case_closure() {
        let mut s = CharSet::single(u32::from(b'k'));
        s.close_over_case(true);
        assert!(s.contains(u32::from(b'K')) && s.contains(0x212A));
        let mut s = CharSet::single(u32::from(b'k'));
        s.close_over_case(false);
        assert!(s.contains(u32::from(b'K')) && !s.contains(0x212A));
        assert_eq!(canonical(0x17F, true), canonical(u32::from(b's'), true));
        assert_ne!(canonical(0x17F, false), canonical(u32::from(b's'), false));
    }
}

#[cfg(test)]
mod close_tests {
    use super::*;

    /// The orbit walk for small sets gives the same closure as the whole-table pass.
    #[test]
    fn small_set_closure_matches_full_pass() {
        for unicode in [false, true] {
            for c in 0..0x1_F000u32 {
                let mut a = CharSet::single(c);
                a.close_over_case(unicode);
                let mut b = CharSet::single(c);
                b.close_over_case_full(unicode);
                assert_eq!(a.ranges(), b.ranges(), "code point {c:#x}, unicode {unicode}");
            }
            let mut a = CharSet::range(0x41, 0x5a);
            a.close_over_case(unicode);
            let mut b = CharSet::range(0x41, 0x5a);
            b.close_over_case_full(unicode);
            assert_eq!(a.ranges(), b.ranges());
        }
    }
}
