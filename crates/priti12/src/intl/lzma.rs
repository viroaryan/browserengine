//! LZMA decoding for the engine's packed data tables (`intl::packed`).
//!
//! The big CLDR text tables and word-break dictionaries are stored compressed in the
//! library and unpacked the first time `Intl` needs them. `tools/pack_intl_data.py`
//! writes the blobs with Python's LZMA encoder; this is the matching decoder (the LZMA1
//! format of the LZMA SDK and xz), written here so the engine needs no outside crate.
//!
//! A blob is a small header followed by a raw LZMA1 stream:
//!
//! | bytes | field |
//! |---|---|
//! | 4 | magic `PLZ1` |
//! | 1 | LZMA properties byte `(pb * 5 + lp) * 9 + lc` |
//! | 4 | length of the unpacked data, little endian |
//! | 8 | FNV-1a 64 hash of the unpacked data, little endian |
//! | .. | LZMA1 stream (ends at the length, or at an end marker) |

const MAGIC: &[u8; 4] = b"PLZ1";
const HEADER_LEN: usize = 17;

/// Why a blob could not be unpacked. Packed tables are built into the library, so any of
/// these means a build that went wrong, not bad input from a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LzmaError {
    /// Shorter than the header, or the magic is wrong.
    BadHeader,
    /// The properties byte is out of range (`lc + lp` above 12 or `pb` above 4).
    BadProperties,
    /// The stream ended, or a match reached back past the start, before the length.
    Corrupt,
    /// The unpacked data does not match the hash in the header.
    HashMismatch,
}

/// FNV-1a 64-bit hash, as the packer computes it.
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The unpacked length a blob's header announces, without unpacking it.
pub fn unpacked_len(blob: &[u8]) -> Option<usize> {
    if blob.len() < HEADER_LEN || &blob[..4] != MAGIC {
        return None;
    }
    Some(u32::from_le_bytes([blob[5], blob[6], blob[7], blob[8]]) as usize)
}

/// Unpacks a `PLZ1` blob. With `check`, also compares the result with the header's hash.
pub fn unpack(blob: &[u8], check: bool) -> Result<Vec<u8>, LzmaError> {
    if blob.len() < HEADER_LEN || &blob[..4] != MAGIC {
        return Err(LzmaError::BadHeader);
    }
    let props = blob[4];
    let len = u32::from_le_bytes([blob[5], blob[6], blob[7], blob[8]]) as usize;
    let mut hash = [0u8; 8];
    hash.copy_from_slice(&blob[9..17]);
    let out = decode_raw(props, &blob[HEADER_LEN..], len)?;
    if check && fnv1a64(&out) != u64::from_le_bytes(hash) {
        return Err(LzmaError::HashMismatch);
    }
    Ok(out)
}

// --- Range decoder --------------------------------------------------------------------------

const PROB_BITS: u32 = 11;
const PROB_INIT: u16 = 1 << (PROB_BITS - 1);
const MOVE_BITS: u32 = 5;
const TOP: u32 = 1 << 24;

struct RangeDecoder<'a> {
    input: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDecoder<'a> {
    fn new(input: &'a [u8]) -> Result<Self, LzmaError> {
        if input.len() < 5 || input[0] != 0 {
            return Err(LzmaError::Corrupt);
        }
        let code = u32::from_be_bytes([input[1], input[2], input[3], input[4]]);
        Ok(Self { input, pos: 5, range: u32::MAX, code })
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < TOP {
            self.range <<= 8;
            // Past the end the stream is padded with zeros; a well-formed stream stops
            // before it needs them, and the length check catches one that does not.
            let b = self.input.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.code = (self.code << 8) | u32::from(b);
        }
    }

    #[inline(always)]
    fn bit(&mut self, p: &mut u16) -> u32 {
        let bound = (self.range >> PROB_BITS) * u32::from(*p);
        let r = if self.code < bound {
            self.range = bound;
            *p += ((1u16 << PROB_BITS) - *p) >> MOVE_BITS;
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> MOVE_BITS;
            1
        };
        self.normalize();
        r
    }

    /// `n` bits with no model, most significant first.
    fn direct(&mut self, n: u32) -> u32 {
        let mut r = 0u32;
        for _ in 0..n {
            self.range >>= 1;
            let b = if self.code >= self.range {
                self.code -= self.range;
                1
            } else {
                0
            };
            r = (r << 1) | b;
            self.normalize();
        }
        r
    }

    /// A symbol of `n` bits coded with the binary tree `probs` (`probs.len() >= 1 << n`).
    #[inline]
    fn tree(&mut self, probs: &mut [u16], n: u32) -> u32 {
        let mut m = 1usize;
        for _ in 0..n {
            m = (m << 1) | self.bit(&mut probs[m]) as usize;
        }
        (m - (1 << n)) as u32
    }

    /// Like `tree`, least significant bit first.
    #[inline]
    fn tree_reverse(&mut self, probs: &mut [u16], n: u32) -> u32 {
        let mut m = 1usize;
        let mut sym = 0u32;
        for i in 0..n {
            let b = self.bit(&mut probs[m]);
            m = (m << 1) | b as usize;
            sym |= b << i;
        }
        sym
    }

    /// Whether the input is used up apart from at most the encoder's flush bytes.
    fn past_end(&self) -> bool {
        self.pos > self.input.len() + 4
    }
}

// --- Models ---------------------------------------------------------------------------------

const STATES: usize = 12;
const POS_STATES_MAX: usize = 1 << 4;
const LEN_TO_POS_STATES: usize = 4;
const ALIGN_BITS: u32 = 4;
const END_POS_MODEL: u32 = 14;
const FULL_DISTANCES: usize = 128;
const MATCH_MIN: usize = 2;

struct LenDecoder {
    choice: u16,
    choice2: u16,
    low: [[u16; 8]; POS_STATES_MAX],
    mid: [[u16; 8]; POS_STATES_MAX],
    high: [u16; 256],
}

impl LenDecoder {
    fn new() -> Self {
        Self {
            choice: PROB_INIT,
            choice2: PROB_INIT,
            low: [[PROB_INIT; 8]; POS_STATES_MAX],
            mid: [[PROB_INIT; 8]; POS_STATES_MAX],
            high: [PROB_INIT; 256],
        }
    }

    /// Match length minus `MATCH_MIN` (0..=271).
    fn decode(&mut self, rc: &mut RangeDecoder, pos_state: usize) -> usize {
        if rc.bit(&mut self.choice) == 0 {
            rc.tree(&mut self.low[pos_state], 3) as usize
        } else if rc.bit(&mut self.choice2) == 0 {
            8 + rc.tree(&mut self.mid[pos_state], 3) as usize
        } else {
            16 + rc.tree(&mut self.high, 8) as usize
        }
    }
}

/// Decodes a raw LZMA1 stream with properties byte `props` into exactly `len` bytes.
pub fn decode_raw(props: u8, input: &[u8], len: usize) -> Result<Vec<u8>, LzmaError> {
    let mut d = u32::from(props);
    if d >= 9 * 5 * 5 {
        return Err(LzmaError::BadProperties);
    }
    let lc = d % 9;
    d /= 9;
    let lp = d % 5;
    let pb = d / 5;
    if lc + lp > 12 {
        return Err(LzmaError::BadProperties);
    }
    let mut out: Vec<u8> = Vec::with_capacity(len);
    if len == 0 {
        return Ok(out);
    }
    let mut rc = RangeDecoder::new(input)?;

    let pb_mask = (1usize << pb) - 1;
    let lp_mask = (1usize << lp) - 1;
    let mut literal = vec![PROB_INIT; 0x300 << (lc + lp)];
    let mut is_match = [[PROB_INIT; POS_STATES_MAX]; STATES];
    let mut is_rep = [PROB_INIT; STATES];
    let mut is_rep_g0 = [PROB_INIT; STATES];
    let mut is_rep_g1 = [PROB_INIT; STATES];
    let mut is_rep_g2 = [PROB_INIT; STATES];
    let mut is_rep0_long = [[PROB_INIT; POS_STATES_MAX]; STATES];
    let mut dist_slot = [[PROB_INIT; 64]; LEN_TO_POS_STATES];
    let mut dist_special = [PROB_INIT; FULL_DISTANCES - END_POS_MODEL as usize + 1];
    let mut align = [PROB_INIT; 1 << ALIGN_BITS];
    let mut match_len = LenDecoder::new();
    let mut rep_len = LenDecoder::new();

    let mut state = 0usize;
    let (mut rep0, mut rep1, mut rep2, mut rep3) = (0usize, 0usize, 0usize, 0usize);

    while out.len() < len {
        if rc.past_end() {
            return Err(LzmaError::Corrupt);
        }
        let pos = out.len();
        let pos_state = pos & pb_mask;
        if rc.bit(&mut is_match[state][pos_state]) == 0 {
            // Literal.
            let prev = out.last().copied().unwrap_or(0);
            let lit_state = ((pos & lp_mask) << lc) + (usize::from(prev) >> (8 - lc));
            let probs = &mut literal[0x300 * lit_state..0x300 * (lit_state + 1)];
            let mut sym = 1usize;
            if state >= 7 {
                if rep0 >= pos {
                    return Err(LzmaError::Corrupt);
                }
                let mut match_byte = usize::from(out[pos - rep0 - 1]);
                while sym < 0x100 {
                    let match_bit = (match_byte >> 7) & 1;
                    match_byte <<= 1;
                    let b = rc.bit(&mut probs[((1 + match_bit) << 8) + sym]) as usize;
                    sym = (sym << 1) | b;
                    if match_bit != b {
                        break;
                    }
                }
            }
            while sym < 0x100 {
                sym = (sym << 1) | rc.bit(&mut probs[sym]) as usize;
            }
            out.push((sym - 0x100) as u8);
            state = if state < 4 {
                0
            } else if state < 10 {
                state - 3
            } else {
                state - 6
            };
            continue;
        }
        let l;
        if rc.bit(&mut is_rep[state]) == 0 {
            // A match with a new distance.
            rep3 = rep2;
            rep2 = rep1;
            rep1 = rep0;
            l = match_len.decode(&mut rc, pos_state);
            state = if state < 7 { 7 } else { 10 };
            let ls = l.min(LEN_TO_POS_STATES - 1);
            let slot = rc.tree(&mut dist_slot[ls], 6);
            let dist = if slot < 4 {
                slot
            } else {
                let direct = (slot >> 1) - 1;
                let mut dist = (2 | (slot & 1)) << direct;
                if slot < END_POS_MODEL {
                    let base = (dist - slot) as usize;
                    dist += rc.tree_reverse(&mut dist_special[base..], direct);
                } else {
                    dist += rc.direct(direct - ALIGN_BITS) << ALIGN_BITS;
                    dist += rc.tree_reverse(&mut align, ALIGN_BITS);
                    if dist == u32::MAX {
                        // End marker.
                        break;
                    }
                }
                dist
            };
            rep0 = dist as usize;
        } else {
            if rc.bit(&mut is_rep_g0[state]) == 0 {
                if rc.bit(&mut is_rep0_long[state][pos_state]) == 0 {
                    // One byte from `rep0`.
                    state = if state < 7 { 9 } else { 11 };
                    if rep0 >= pos {
                        return Err(LzmaError::Corrupt);
                    }
                    let b = out[pos - rep0 - 1];
                    out.push(b);
                    continue;
                }
            } else {
                let dist;
                if rc.bit(&mut is_rep_g1[state]) == 0 {
                    dist = rep1;
                } else {
                    if rc.bit(&mut is_rep_g2[state]) == 0 {
                        dist = rep2;
                    } else {
                        dist = rep3;
                        rep3 = rep2;
                    }
                    rep2 = rep1;
                }
                rep1 = rep0;
                rep0 = dist;
            }
            l = rep_len.decode(&mut rc, pos_state);
            state = if state < 7 { 8 } else { 11 };
        }
        if rep0 >= pos {
            return Err(LzmaError::Corrupt);
        }
        let n = (l + MATCH_MIN).min(len - pos);
        let from = pos - rep0 - 1;
        if rep0 + 1 >= n {
            // The source does not overlap what is being written.
            out.extend_from_within(from..from + n);
        } else {
            for i in 0..n {
                let b = out[from + i];
                out.push(b);
            }
        }
    }
    if out.len() != len {
        return Err(LzmaError::Corrupt);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `printf 'hello hello hello lzma\n' | python3 -c` with the packer's settings.
    #[test]
    fn rejects_bad_headers() {
        assert_eq!(unpack(b"PLZ", true), Err(LzmaError::BadHeader));
        assert_eq!(unpack(b"XXXX\x5d\0\0\0\0\0\0\0\0\0\0\0\0", true), Err(LzmaError::BadHeader));
        let mut bad = b"PLZ1".to_vec();
        bad.push(225);
        bad.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(unpack(&bad, true), Err(LzmaError::BadProperties));
    }

    #[test]
    fn fnv_matches_reference_values() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a64(b"foobar"), 0x8594_4171_f739_67e8);
    }
}
