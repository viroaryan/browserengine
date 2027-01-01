//! DEFLATE (RFC 1951) and zlib (RFC 1950) decompression, used by the PNG decoder and by
//! the HTTP client for `gzip` / `deflate` content encodings.
//!
//! Huffman codes are decoded through a 10-bit lookup table with a canonical bit-by-bit
//! fallback for longer codes. Output is capped by the caller so a malicious stream cannot
//! expand without bound.

/// Why a stream could not be inflated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InflateError(pub &'static str);

impl std::fmt::Display for InflateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "inflate: {}", self.0)
    }
}

type Result<T> = std::result::Result<T, InflateError>;

const FAST_BITS: u32 = 11;
const MAX_BITS: usize = 15;

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, buf: 0, nbits: 0 }
    }

    /// Loads whole bytes until at least 57 bits are buffered or the input ends.
    #[inline]
    fn refill(&mut self) {
        // Fast path: load eight bytes at once and keep the whole bytes that fit.
        if let Some(word) = self.data.get(self.pos..self.pos + 8) {
            let word = u64::from_le_bytes(word.try_into().unwrap_or([0; 8]));
            self.buf |= word << self.nbits;
            let take = (63 - self.nbits) / 8;
            self.pos += take as usize;
            self.nbits += take * 8;
            // Bits of the next, not yet consumed byte were OR-ed in above; drop them.
            self.buf &= (1u64 << self.nbits) - 1;
            return;
        }
        while self.nbits <= 56 {
            let Some(&b) = self.data.get(self.pos) else { break };
            self.buf |= u64::from(b) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
    }

    #[inline]
    fn bits(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if self.nbits < n {
            self.refill();
            if self.nbits < n {
                return Err(InflateError("unexpected end of data"));
            }
        }
        let v = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.nbits -= n;
        Ok(v)
    }

    fn align_to_byte(&mut self) {
        let r = self.nbits % 8;
        self.buf >>= r;
        self.nbits -= r;
    }

    /// Bytes consumed from the input, not counting whole bytes still buffered.
    fn consumed(&self) -> usize {
        self.pos - (self.nbits / 8) as usize
    }
}

struct Huffman {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
    /// `symbol | (length << 9)` indexed by the next `FAST_BITS` input bits; 0 = slow path.
    fast: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &l in lengths {
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        let mut left: i32 = 1;
        for &c in &counts[1..] {
            left <<= 1;
            left -= i32::from(c);
            if left < 0 {
                return Err(InflateError("over-subscribed Huffman code"));
            }
        }
        let mut offs = [0u16; MAX_BITS + 2];
        for len in 1..=MAX_BITS {
            offs[len + 1] = offs[len] + counts[len];
        }
        let mut symbols = vec![0u16; offs[MAX_BITS + 1] as usize];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        // Canonical codes, then a reversed-bit lookup table for the short ones.
        let mut next_code = [0u32; MAX_BITS + 1];
        let mut code = 0u32;
        for len in 1..=MAX_BITS {
            code = (code + u32::from(counts[len - 1])) << 1;
            next_code[len] = code;
        }
        let mut fast = vec![0u16; 1 << FAST_BITS];
        for (sym, &l) in lengths.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let len = u32::from(l);
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            if len <= FAST_BITS {
                let rev = c.reverse_bits() >> (32 - len);
                let entry = sym as u16 | ((len as u16) << 9);
                let mut i = rev as usize;
                while i < fast.len() {
                    fast[i] = entry;
                    i += 1 << len;
                }
            }
        }
        Ok(Self { counts, symbols, fast })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader) -> Result<u16> {
        // Refilling in bulk keeps the buffer topped up for several symbols.
        if br.nbits < 32 {
            br.refill();
        }
        let e = self.fast[(br.buf & ((1 << FAST_BITS) - 1)) as usize];
        if e != 0 {
            let len = u32::from(e >> 9);
            if len <= br.nbits {
                br.buf >>= len;
                br.nbits -= len;
                return Ok(e & 0x1FF);
            }
        }
        // Canonical decode, one bit at a time.
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..=MAX_BITS {
            code |= br.bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(InflateError("invalid Huffman code"))
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049,
    3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];
const CL_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

fn codes(br: &mut BitReader, out: &mut Vec<u8>, lit: &Huffman, dist: &Huffman, limit: usize) -> Result<()> {
    const MASK: u64 = (1 << FAST_BITS) - 1;
    loop {
        if br.nbits < 32 {
            br.refill();
        }
        // Fast path: up to two literals straight from the lookup table.
        let e = lit.fast[(br.buf & MASK) as usize];
        let len = u32::from(e >> 9);
        let sym = if e != 0 && len <= br.nbits {
            br.buf >>= len;
            br.nbits -= len;
            let sym = e & 0x1FF;
            if sym < 256 {
                if out.len() >= limit {
                    return Err(InflateError("output limit exceeded"));
                }
                out.push(sym as u8);
                let e2 = lit.fast[(br.buf & MASK) as usize];
                let len2 = u32::from(e2 >> 9);
                if e2 == 0 || len2 > br.nbits || e2 & 0x1FF >= 256 {
                    continue;
                }
                br.buf >>= len2;
                br.nbits -= len2;
                e2 & 0x1FF
            } else {
                sym
            }
        } else {
            lit.decode(br)?
        };
        if sym < 256 {
            if out.len() >= limit {
                return Err(InflateError("output limit exceeded"));
            }
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        let li = usize::from(sym - 257);
        if li >= 29 {
            return Err(InflateError("bad length symbol"));
        }
        let len = usize::from(LEN_BASE[li]) + br.bits(u32::from(LEN_EXTRA[li]))? as usize;
        let di = usize::from(dist.decode(br)?);
        if di >= 30 {
            return Err(InflateError("bad distance symbol"));
        }
        let d = usize::from(DIST_BASE[di]) + br.bits(u32::from(DIST_EXTRA[di]))? as usize;
        if d > out.len() {
            return Err(InflateError("distance too far back"));
        }
        if out.len() + len > limit {
            return Err(InflateError("output limit exceeded"));
        }
        let start = out.len() - d;
        if d >= len {
            out.extend_from_within(start..start + len);
        } else if d == 1 {
            let b = out[start];
            out.resize(out.len() + len, b);
        } else {
            // Overlapping copy: the copied run repeats with period `d`.
            let mut left = len;
            while left > 0 {
                let n = left.min(out.len() - start);
                out.extend_from_within(start..start + n);
                left -= n;
            }
        }
    }
}

fn fixed_tables() -> Result<(Huffman, Huffman)> {
    let mut l = [0u8; 288];
    l[..144].fill(8);
    l[144..256].fill(9);
    l[256..280].fill(7);
    l[280..].fill(8);
    Ok((Huffman::new(&l)?, Huffman::new(&[5u8; 30])?))
}

fn dynamic_tables(br: &mut BitReader) -> Result<(Huffman, Huffman)> {
    let hlit = br.bits(5)? as usize + 257;
    let hdist = br.bits(5)? as usize + 1;
    let hclen = br.bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(InflateError("bad dynamic table sizes"));
    }
    let mut cl = [0u8; 19];
    for &i in CL_ORDER.iter().take(hclen) {
        cl[i] = br.bits(3)? as u8;
    }
    let clh = Huffman::new(&cl)?;
    let mut lengths = vec![0u8; hlit + hdist];
    let mut i = 0;
    while i < lengths.len() {
        let sym = clh.decode(br)?;
        let (val, rep) = match sym {
            0..=15 => (sym as u8, 1),
            16 => {
                if i == 0 {
                    return Err(InflateError("repeat with no previous length"));
                }
                (lengths[i - 1], 3 + br.bits(2)? as usize)
            }
            17 => (0, 3 + br.bits(3)? as usize),
            18 => (0, 11 + br.bits(7)? as usize),
            _ => return Err(InflateError("bad code-length symbol")),
        };
        if i + rep > lengths.len() {
            return Err(InflateError("code lengths overflow"));
        }
        lengths[i..i + rep].fill(val);
        i += rep;
    }
    if lengths[256] == 0 {
        return Err(InflateError("no end-of-block code"));
    }
    Ok((Huffman::new(&lengths[..hlit])?, Huffman::new(&lengths[hlit..])?))
}

/// Inflates a raw DEFLATE stream into `out`, stopping with an error past `limit` bytes.
/// Returns the number of input bytes consumed.
pub fn inflate_into(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<usize> {
    let mut br = BitReader::new(data);
    let mut fixed: Option<(Huffman, Huffman)> = None;
    loop {
        let last = br.bits(1)? == 1;
        match br.bits(2)? {
            0 => {
                br.align_to_byte();
                let len = br.bits(16)? as usize;
                let nlen = br.bits(16)? as usize;
                if len != (!nlen & 0xFFFF) {
                    return Err(InflateError("stored block length mismatch"));
                }
                if out.len() + len > limit {
                    return Err(InflateError("output limit exceeded"));
                }
                let mut left = len;
                while left > 0 && br.nbits >= 8 {
                    out.push(br.bits(8)? as u8);
                    left -= 1;
                }
                let end = br.pos + left;
                let Some(src) = data.get(br.pos..end) else {
                    return Err(InflateError("unexpected end of stored block"));
                };
                out.extend_from_slice(src);
                br.pos = end;
            }
            1 => {
                if fixed.is_none() {
                    fixed = Some(fixed_tables()?);
                }
                let (lit, dist) = fixed.as_ref().expect("fixed tables built above");
                codes(&mut br, out, lit, dist, limit)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                codes(&mut br, out, &lit, &dist, limit)?;
            }
            _ => return Err(InflateError("reserved block type")),
        }
        if last {
            return Ok(br.consumed());
        }
    }
}

/// Checks the 2-byte zlib header (RFC 1950): DEFLATE, a valid check value, no preset
/// dictionary.
fn zlib_header_ok(data: &[u8]) -> Result<()> {
    if data.len() < 2 {
        return Err(InflateError("zlib header missing"));
    }
    let (cmf, flg) = (data[0], data[1]);
    if cmf & 0x0F != 8 || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err(InflateError("bad zlib header"));
    }
    if flg & 0x20 != 0 {
        return Err(InflateError("zlib preset dictionary not supported"));
    }
    Ok(())
}

/// Inflates a zlib stream into `out`, stopping with an error past `limit` bytes in `out`.
/// On error, everything decoded before the fault stays in `out`, so a truncated download
/// can still show its first part.
///
/// zlib streams (PNG, WOFF, HTTP `deflate`) go through `fdeflate`, about twice as fast as
/// [`inflate_into`] on image data. As in browsers, the Adler-32 trailer is not checked.
pub fn zlib_decompress_into(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<()> {
    zlib_header_ok(data)?;
    let mut dec = fdeflate::Decompressor::new();
    dec.ignore_adler32();
    let mut used = 0;
    let mut filled = out.len();
    // Grow the output in steps. Input is first fed as "more may follow", so a stream cut
    // short (a partial download, a missing trailer) still yields everything it decodes;
    // only then is it fed as complete, for the final verdict.
    let step = 64 * 1024;
    let mut end_of_input = false;
    loop {
        if filled >= limit {
            out.truncate(filled);
            return Err(InflateError("output limit exceeded"));
        }
        let want = filled.saturating_add(step.max(data.len() - used)).min(limit);
        if out.len() < want {
            out.resize(want, 0);
        }
        match dec.read(&data[used..], out, filled, end_of_input) {
            Ok((consumed, produced)) => {
                used += consumed;
                filled += produced;
                if dec.is_done() {
                    out.truncate(filled);
                    return Ok(());
                }
                if consumed == 0 && produced == 0 && filled < out.len() {
                    if end_of_input {
                        out.truncate(filled);
                        return Err(InflateError("unexpected end of data"));
                    }
                    end_of_input = true;
                }
            }
            Err(e) => {
                out.truncate(filled);
                return Err(InflateError(match e {
                    fdeflate::DecompressionError::InsufficientInput => "unexpected end of data",
                    _ => "invalid deflate data",
                }));
            }
        }
    }
}

/// Inflates a zlib stream (2-byte header, DEFLATE data, Adler-32 trailer).
pub fn zlib_decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(data.len().saturating_mul(4)));
    zlib_decompress_into(data, &mut out, limit)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_fixed_blocks() {
        // "hello" as a stored block.
        let stored = [0x01, 0x05, 0x00, 0xFA, 0xFF, b'h', b'e', b'l', b'l', b'o'];
        let mut out = Vec::new();
        inflate_into(&stored, &mut out, 100).unwrap();
        assert_eq!(out, b"hello");
        // zlib.compress(b"aaaaaaaaaa") (fixed Huffman with a back-reference).
        let z = [0x78, 0x9C, 0x4B, 0x4C, 0x84, 0x01, 0x00, 0x14, 0xE1, 0x03, 0xCB];
        assert_eq!(zlib_decompress(&z, 100).unwrap(), b"aaaaaaaaaa");
    }

    #[test]
    fn output_limit_is_enforced() {
        let z = [0x78, 0x9C, 0x4B, 0x4C, 0x84, 0x01, 0x00, 0x14, 0xE1, 0x03, 0xCB];
        assert!(zlib_decompress(&z, 5).is_err());
    }
}
