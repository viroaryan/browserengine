//! Brotli compression (RFC 7932), streaming.
//!
//! The encoder finds LZ77 matches with a hash chain over a sliding window, then writes
//! each meta-block with one block type per category, no context modelling and its own
//! canonical prefix codes (literals, insert-and-copy commands, distances). Repeated
//! distances use the ring-buffer short codes. A meta-block that would not shrink is
//! stored uncompressed instead, so the output is never much larger than the input.
//!
//! Every stream this module writes is decodable by [`crate::brotli::decompress`], and the
//! round-trip is checked in the tests below for text, binary, empty and streamed input.

use crate::brotli::{CELLS, CODE_LENGTH_ORDER, COPY_BASE, COPY_EXTRA, INSERT_BASE, INSERT_EXTRA};

/// `WBITS` written in the stream header: a 4 MiB - 16 window.
const WINDOW_BITS: u32 = 22;
/// How far back the match finder looks (a subset of the declared window keeps memory
/// and search time bounded).
const SEARCH_WINDOW: usize = 1 << 18;
/// Input bytes per meta-block.
const BLOCK_SIZE: usize = 1 << 17;
/// Hash table size (bits).
const HASH_BITS: u32 = 15;
/// Shortest match the encoder emits.
const MIN_MATCH: usize = 4;
/// Longest match the encoder emits.
const MAX_MATCH: usize = 1 << 16;
/// Hash-chain candidates examined per position.
const MAX_CHAIN: usize = 48;
/// A match this long is taken at once, without further search.
const GOOD_MATCH: usize = 128;
/// Literal alphabet size.
const LITERALS: usize = 256;
/// Insert-and-copy alphabet size.
const COMMANDS: usize = 704;
/// Distance alphabet size with `NPOSTFIX = 0`, `NDIRECT = 0`.
const DISTANCES: usize = 16 + 48;
/// Longest code the stream format allows for symbols.
const MAX_CODE_BITS: u8 = 15;
/// Longest code the format allows inside the code-length code.
const MAX_CL_BITS: u8 = 5;

/// LSB-first bit writer.
#[derive(Default, Clone)]
struct BitWriter {
    bytes: Vec<u8>,
    acc: u64,
    nacc: u32,
}

impl BitWriter {
    /// Writes the low `n` bits of `v` (n <= 32).
    fn put(&mut self, n: u32, v: u64) {
        debug_assert!(n <= 32);
        if n == 0 {
            return;
        }
        self.acc |= (v & ((1u64 << n) - 1)) << self.nacc;
        self.nacc += n;
        while self.nacc >= 8 {
            self.bytes.push(self.acc as u8);
            self.acc >>= 8;
            self.nacc -= 8;
        }
    }

    /// Pads the current byte with zero bits.
    fn align(&mut self) {
        if self.nacc > 0 {
            self.bytes.push(self.acc as u8);
            self.acc = 0;
            self.nacc = 0;
        }
    }

    /// Bits written so far.
    fn bit_len(&self) -> usize {
        self.bytes.len() * 8 + self.nacc as usize
    }

    /// Appends every bit of `other`.
    fn append(&mut self, other: &BitWriter) {
        if self.nacc == 0 {
            self.bytes.extend_from_slice(&other.bytes);
        } else {
            for &b in &other.bytes {
                self.put(8, u64::from(b));
            }
        }
        self.put(other.nacc, other.acc);
    }

    /// Moves every complete byte into `out`, keeping the partial one.
    fn drain_into(&mut self, out: &mut Vec<u8>) {
        out.append(&mut self.bytes);
    }
}

/// Code lengths of a length-limited prefix code for `freqs` (a zero frequency gets no
/// code). With one or no used symbol the single symbol, if any, gets length 1.
fn code_lengths(freqs: &[u32], max_bits: u8) -> Vec<u8> {
    let mut lengths = vec![0u8; freqs.len()];
    let used: Vec<usize> = (0..freqs.len()).filter(|&i| freqs[i] > 0).collect();
    match used.len() {
        0 => return lengths,
        1 => {
            lengths[used[0]] = 1;
            return lengths;
        }
        _ => {}
    }
    let mut scale = 0u32;
    loop {
        let weights: Vec<u64> = used
            .iter()
            .map(|&i| (u64::from(freqs[i]) >> scale).max(1))
            .collect();
        let depths = huffman_depths(&weights);
        if depths.iter().all(|&d| d <= max_bits) {
            for (k, &i) in used.iter().enumerate() {
                lengths[i] = depths[k];
            }
            return lengths;
        }
        // Flattening the weights shortens the deepest codes; repeat until they fit.
        scale += 1;
    }
}

/// Plain Huffman code depths for positive `weights` (at least two).
fn huffman_depths(weights: &[u64]) -> Vec<u8> {
    let n = weights.len();
    // Leaves sorted by weight, then merged with the classic two-queue method.
    let mut leaves: Vec<usize> = (0..n).collect();
    leaves.sort_by_key(|&i| (weights[i], i));
    let mut parent = vec![usize::MAX; 2 * n - 1];
    let mut weight = vec![0u64; 2 * n - 1];
    for (k, &i) in leaves.iter().enumerate() {
        weight[k] = weights[i];
    }
    let (mut lq, mut iq, mut next) = (0usize, n, n);
    let take = |lq: &mut usize, iq: &mut usize, next: usize, weight: &[u64]| -> usize {
        if *lq < n && (*iq >= next || weight[*lq] <= weight[*iq]) {
            *lq += 1;
            *lq - 1
        } else {
            *iq += 1;
            *iq - 1
        }
    };
    while next < 2 * n - 1 {
        let a = take(&mut lq, &mut iq, next, &weight);
        let b = take(&mut lq, &mut iq, next, &weight);
        weight[next] = weight[a] + weight[b];
        parent[a] = next;
        parent[b] = next;
        next += 1;
    }
    // Depth of each node: the root (last) has depth 0, parents come after children.
    let mut depth = vec![0u32; 2 * n - 1];
    for node in (0..2 * n - 2).rev() {
        depth[node] = depth[parent[node]] + 1;
    }
    let mut out = vec![0u8; n];
    for (k, &i) in leaves.iter().enumerate() {
        out[i] = depth[k].min(255) as u8;
    }
    out
}

/// Canonical codes for `lengths`, bit-reversed for LSB-first writing.
fn canonical_codes(lengths: &[u8]) -> Vec<u16> {
    let mut count = [0u32; 16];
    for &l in lengths {
        if l > 0 {
            count[l as usize] += 1;
        }
    }
    let mut next = [0u32; 16];
    let mut code = 0u32;
    for len in 1..16 {
        code = (code + count[len - 1]) << 1;
        next[len] = code;
    }
    lengths
        .iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            (c.reverse_bits() >> (32 - u32::from(l))) as u16
        })
        .collect()
}

/// A prefix code ready for writing symbols.
struct Code {
    lengths: Vec<u8>,
    codes: Vec<u16>,
    /// The only symbol of a one-symbol code (written with zero bits).
    single: bool,
}

impl Code {
    fn build(freqs: &[u32]) -> Self {
        let mut lengths = code_lengths(freqs, MAX_CODE_BITS);
        let used = lengths.iter().filter(|&&l| l > 0).count();
        if used == 0 {
            // An unused category still needs a valid code: symbol 0 alone.
            lengths[0] = 1;
        }
        let single = used <= 1;
        let codes = canonical_codes(&lengths);
        Self { lengths, codes, single }
    }

    #[inline]
    fn write(&self, w: &mut BitWriter, symbol: usize) {
        if !self.single {
            w.put(u32::from(self.lengths[symbol]), u64::from(self.codes[symbol]));
        }
    }

    /// Writes the code's description (RFC 7932 section 3.4 / 3.5).
    fn write_description(&self, w: &mut BitWriter) {
        let alphabet = self.lengths.len();
        if self.single {
            let symbol = self.lengths.iter().position(|&l| l > 0).unwrap_or(0);
            let bits = usize::BITS - (alphabet - 1).leading_zeros();
            w.put(2, 1); // HSKIP = 1: simple code
            w.put(2, 0); // NSYM - 1
            w.put(bits, symbol as u64);
            return;
        }
        // The run-length coded code lengths, up to the last used symbol.
        let last = self.lengths.iter().rposition(|&l| l > 0).unwrap_or(0);
        let mut items: Vec<(u8, u8)> = Vec::new(); // (code-length symbol, extra bits value)
        let mut i = 0;
        while i <= last {
            let l = self.lengths[i];
            if l != 0 {
                items.push((l, 0));
                i += 1;
                continue;
            }
            let mut run = 0;
            while i + run <= last && self.lengths[i + run] == 0 {
                run += 1;
            }
            push_zero_run(&mut items, run);
            i += run;
        }
        let mut cl_freq = [0u32; 18];
        for &(s, _) in &items {
            cl_freq[s as usize] += 1;
        }
        let mut cl_len = code_lengths(&cl_freq, MAX_CL_BITS);
        let cl_used = cl_len.iter().filter(|&&l| l > 0).count();
        if cl_used == 1 {
            // A one-symbol code-length code: its symbol takes no bits per length.
            let s = cl_len.iter().position(|&l| l > 0).unwrap_or(0);
            cl_len[s] = 1;
        }
        let cl_codes = canonical_codes(&cl_len);
        w.put(2, 0); // HSKIP = 0
        let mut space: i32 = 32;
        let mut written_nonzero = 0;
        for &idx in CODE_LENGTH_ORDER.iter() {
            let v = cl_len[idx];
            write_cl_length(w, v);
            if v != 0 {
                written_nonzero += 1;
                space -= 32 >> v;
                if space <= 0 {
                    break;
                }
            }
        }
        debug_assert!(written_nonzero >= 1);
        for &(s, extra) in &items {
            if cl_used > 1 {
                w.put(u32::from(cl_len[s as usize]), u64::from(cl_codes[s as usize]));
            }
            match s {
                16 => w.put(2, u64::from(extra)),
                17 => w.put(3, u64::from(extra)),
                _ => {}
            }
        }
    }
}

/// Code-length code lengths (0..=5) use a fixed variable-length code (RFC 7932 3.5):
/// value -> (bits, pattern) read LSB-first by the decoder's 4-bit lookup.
fn write_cl_length(w: &mut BitWriter, v: u8) {
    let (bits, pattern) = match v {
        0 => (2, 0),
        1 => (4, 7),
        2 => (3, 3),
        3 => (2, 2),
        4 => (2, 1),
        _ => (4, 15),
    };
    w.put(bits, pattern);
}

/// Appends a run of `run` zero code lengths: explicit zeros for short runs, otherwise
/// stacked repeat codes (symbol 17) whose 3-bit extras form base-8 digits.
fn push_zero_run(items: &mut Vec<(u8, u8)>, run: usize) {
    if run < 3 {
        items.extend(std::iter::repeat_n((0u8, 0u8), run));
        return;
    }
    let mut digits = Vec::new();
    let mut n = run;
    loop {
        let e = (n - 3) & 7;
        let q = (n - 3) >> 3;
        digits.push(e as u8);
        if q == 0 {
            break;
        }
        n = q + 2;
    }
    for &e in digits.iter().rev() {
        items.push((17, e));
    }
}

/// Insert-length code and extra bits for `len`.
fn insert_code(len: usize) -> (usize, u32, u32) {
    let len = len as u32;
    let code = INSERT_BASE.iter().rposition(|&b| b <= len).unwrap_or(0);
    (code, u32::from(INSERT_EXTRA[code]), len - INSERT_BASE[code])
}

/// Copy-length code and extra bits for `len` (>= 2).
fn copy_code(len: usize) -> (usize, u32, u32) {
    let len = len.max(2) as u32;
    let code = COPY_BASE.iter().rposition(|&b| b <= len).unwrap_or(0);
    (code, u32::from(COPY_EXTRA[code]), len - COPY_BASE[code])
}

/// Insert-and-copy symbol with an explicit distance for the two length codes.
fn command_symbol(ic: usize, cc: usize) -> usize {
    let ib = (ic as u32) & !7;
    let cb = (cc as u32) & !7;
    let cell = CELLS
        .iter()
        .enumerate()
        .skip(2)
        .find(|&(_, &(i, c))| i == ib && c == cb)
        .map_or(2, |(k, _)| k);
    cell * 64 + (((ic as u32 - ib) << 3) | (cc as u32 - cb)) as usize
}

/// Distance code (>= 16) and extra bits for an explicit distance with no postfix bits.
fn distance_code(distance: usize) -> (usize, u32, u32) {
    let dd = distance + 3;
    let h = usize::BITS - 1 - dd.leading_zeros(); // floor(log2(dd)), >= 2
    let nbits = h - 1;
    let prefix = (dd >> nbits) & 1;
    let code = 16 + 2 * (nbits as usize - 1) + prefix;
    let extra = dd - ((2 + prefix) << nbits);
    (code, nbits, extra as u32)
}

/// One command of a meta-block.
#[derive(Clone, Copy)]
struct Command {
    /// Literal run start (absolute position) and length.
    lit_start: usize,
    lit_len: usize,
    /// Copy length (0 for the meta-block's last literal run).
    copy_len: usize,
    /// Distance symbol and its extra bits.
    dist_symbol: usize,
    dist_nbits: u32,
    dist_extra: u32,
}

/// Streaming Brotli compressor.
pub struct BrotliEncoder {
    /// Retained input: the search window plus not yet encoded bytes.
    hist: Vec<u8>,
    /// Absolute position of `hist[0]`.
    base: usize,
    /// Absolute position up to which input has been encoded.
    encoded: usize,
    /// Absolute position up to which positions are in the hash chains.
    hashed: usize,
    head: Vec<usize>,
    prev: Vec<usize>,
    /// Distance ring buffer, mirrored from the decoder (oldest .. newest).
    ring: [usize; 4],
    ring_idx: usize,
    writer: BitWriter,
    header_written: bool,
    finished: bool,
}

impl Default for BrotliEncoder {
    fn default() -> Self {
        Self::new()
    }
}

const NONE: usize = usize::MAX;

impl BrotliEncoder {
    /// A new encoder.
    pub fn new() -> Self {
        Self {
            hist: Vec::new(),
            base: 0,
            encoded: 0,
            hashed: 0,
            head: vec![NONE; 1 << HASH_BITS],
            prev: vec![NONE; SEARCH_WINDOW],
            ring: [16, 15, 11, 4],
            ring_idx: 3,
            writer: BitWriter::default(),
            header_written: false,
            finished: false,
        }
    }

    /// Compresses a whole buffer.
    pub fn compress(data: &[u8]) -> Vec<u8> {
        let mut enc = Self::new();
        let mut out = Vec::new();
        enc.push(data, &mut out);
        enc.finish(&mut out);
        out
    }

    /// Adds input; whole meta-blocks that are ready are appended to `out`.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if self.finished || data.is_empty() {
            return;
        }
        self.write_header();
        self.hist.extend_from_slice(data);
        while self.end() - self.encoded >= BLOCK_SIZE {
            let end = self.encoded + BLOCK_SIZE;
            self.encode_block(end);
            self.trim();
        }
        self.writer.drain_into(out);
    }

    /// Encodes the rest and the stream end; appends everything to `out`.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.finished {
            return;
        }
        self.write_header();
        while self.encoded < self.end() {
            let end = (self.encoded + BLOCK_SIZE).min(self.end());
            self.encode_block(end);
        }
        // ISLAST = 1, ISLASTEMPTY = 1.
        self.writer.put(1, 1);
        self.writer.put(1, 1);
        self.writer.align();
        self.writer.drain_into(out);
        self.finished = true;
        self.hist = Vec::new();
    }

    fn end(&self) -> usize {
        self.base + self.hist.len()
    }

    fn write_header(&mut self) {
        if !self.header_written {
            // WBITS: '1' then 3 bits n with WBITS = 17 + n.
            self.writer.put(1, 1);
            self.writer.put(3, u64::from(WINDOW_BITS - 17));
            self.header_written = true;
        }
    }

    /// Drops history the match finder can no longer reach.
    fn trim(&mut self) {
        let keep_from = self.encoded.saturating_sub(SEARCH_WINDOW);
        if keep_from > self.base + SEARCH_WINDOW {
            let cut = keep_from - self.base;
            self.hist.drain(..cut);
            self.base = keep_from;
        }
    }

    #[inline]
    fn byte(&self, abs: usize) -> u8 {
        self.hist[abs - self.base]
    }

    #[inline]
    fn hash_at(&self, abs: usize) -> usize {
        let i = abs - self.base;
        let v = u32::from_le_bytes([self.hist[i], self.hist[i + 1], self.hist[i + 2], self.hist[i + 3]]);
        (v.wrapping_mul(0x1E35_A7BD) >> (32 - HASH_BITS)) as usize
    }

    /// Adds positions up to `upto` (exclusive) to the hash chains.
    fn insert_upto(&mut self, upto: usize) {
        let limit = upto.min(self.end().saturating_sub(MIN_MATCH - 1));
        while self.hashed < limit {
            let p = self.hashed;
            let h = self.hash_at(p);
            self.prev[p % SEARCH_WINDOW] = self.head[h];
            self.head[h] = p;
            self.hashed += 1;
        }
        if self.hashed < upto {
            self.hashed = upto;
        }
    }

    /// Longest earlier match for `pos`, not reaching past `limit`.
    fn find_match(&self, pos: usize, limit: usize) -> Option<(usize, usize)> {
        let max_len = (limit - pos).min(MAX_MATCH);
        if max_len < MIN_MATCH || pos + MIN_MATCH > self.end() {
            return None;
        }
        let lowest = pos.saturating_sub(SEARCH_WINDOW - 1).max(self.base);
        let mut cand = self.head[self.hash_at(pos)];
        let mut best_len = MIN_MATCH - 1;
        let mut best_dist = 0;
        let mut chain = 0;
        let cur = &self.hist[pos - self.base..pos - self.base + max_len];
        while cand != NONE && cand < pos && cand >= lowest && chain < MAX_CHAIN {
            let c = &self.hist[cand - self.base..];
            if c.len() > best_len && c[best_len] == cur[best_len] {
                let len = cur.iter().zip(c.iter()).take_while(|(a, b)| a == b).count();
                if len > best_len {
                    best_len = len;
                    best_dist = pos - cand;
                    if len >= max_len || len >= GOOD_MATCH {
                        break;
                    }
                }
            }
            let next = self.prev[cand % SEARCH_WINDOW];
            if next == NONE || next >= cand {
                break;
            }
            cand = next;
            chain += 1;
        }
        (best_len >= MIN_MATCH).then_some((best_len, best_dist))
    }

    /// Distance symbol for `distance`, updating the ring like the decoder does.
    fn distance_symbol(&mut self, distance: usize) -> (usize, u32, u32) {
        let last = |k: usize, ring: &[usize; 4], idx: usize| ring[(idx + 4 - k) % 4];
        if distance == last(0, &self.ring, self.ring_idx) {
            return (0, 0, 0);
        }
        let short = (1..4).find(|&k| distance == last(k, &self.ring, self.ring_idx));
        let sym = match short {
            Some(k) => (k, 0, 0),
            None => distance_code(distance),
        };
        self.ring_idx = (self.ring_idx + 1) % 4;
        self.ring[self.ring_idx] = distance;
        sym
    }

    /// Encodes input `[self.encoded, end)` as one meta-block.
    fn encode_block(&mut self, end: usize) {
        let start = self.encoded;
        let mlen = end - start;
        if mlen == 0 {
            return;
        }
        let saved_ring = (self.ring, self.ring_idx);
        // 1. Commands.
        let mut commands = Vec::new();
        let mut lit_start = start;
        let mut pos = start;
        while pos < end {
            self.insert_upto(pos);
            let found = self.find_match(pos, end);
            // One step of lazy matching: prefer a longer match starting one byte later.
            let found = match found {
                Some((len, dist)) if len < GOOD_MATCH && pos + 1 < end => {
                    self.insert_upto(pos + 1);
                    match self.find_match(pos + 1, end) {
                        Some((len2, _)) if len2 > len + 1 => None,
                        _ => Some((len, dist)),
                    }
                }
                other => other,
            };
            match found {
                Some((len, dist)) => {
                    let (dist_symbol, dist_nbits, dist_extra) = self.distance_symbol(dist);
                    commands.push(Command { lit_start, lit_len: pos - lit_start, copy_len: len, dist_symbol, dist_nbits, dist_extra });
                    pos += len;
                    lit_start = pos;
                }
                None => pos += 1,
            }
        }
        self.insert_upto(end);
        if lit_start < end {
            commands.push(Command { lit_start, lit_len: end - lit_start, copy_len: 0, dist_symbol: 0, dist_nbits: 0, dist_extra: 0 });
        }

        // 2. Histograms and codes.
        let mut lit_freq = vec![0u32; LITERALS];
        let mut cmd_freq = vec![0u32; COMMANDS];
        let mut dist_freq = vec![0u32; DISTANCES];
        let mut symbols = Vec::with_capacity(commands.len());
        for c in &commands {
            for p in c.lit_start..c.lit_start + c.lit_len {
                lit_freq[self.byte(p) as usize] += 1;
            }
            let (ic, _, _) = insert_code(c.lit_len);
            let (cc, _, _) = copy_code(c.copy_len);
            let sym = command_symbol(ic, cc);
            cmd_freq[sym] += 1;
            if c.copy_len > 0 {
                dist_freq[c.dist_symbol] += 1;
            }
            symbols.push(sym);
        }
        let lit_code = Code::build(&lit_freq);
        let cmd_code = Code::build(&cmd_freq);
        let dist_code = Code::build(&dist_freq);

        // 3. The compressed meta-block.
        let mut w = BitWriter::default();
        write_meta_header(&mut w, mlen, false);
        w.put(1, 0); // NBLTYPESL = 1
        w.put(1, 0); // NBLTYPESI = 1
        w.put(1, 0); // NBLTYPESD = 1
        w.put(2, 0); // NPOSTFIX
        w.put(4, 0); // NDIRECT
        w.put(2, 0); // context mode of the one literal block type
        w.put(1, 0); // NTREESL = 1
        w.put(1, 0); // NTREESD = 1
        lit_code.write_description(&mut w);
        cmd_code.write_description(&mut w);
        dist_code.write_description(&mut w);
        for (c, &sym) in commands.iter().zip(&symbols) {
            let (_, ibits, iextra) = insert_code(c.lit_len);
            let (_, cbits, cextra) = copy_code(c.copy_len);
            cmd_code.write(&mut w, sym);
            w.put(ibits, u64::from(iextra));
            w.put(cbits, u64::from(cextra));
            for p in c.lit_start..c.lit_start + c.lit_len {
                lit_code.write(&mut w, self.byte(p) as usize);
            }
            if c.copy_len > 0 {
                dist_code.write(&mut w, c.dist_symbol);
                w.put(c.dist_nbits, u64::from(c.dist_extra));
            }
        }

        // 4. Stored instead when compression does not pay.
        let stored_bits = 8 * (mlen + 8);
        if w.bit_len() >= stored_bits {
            (self.ring, self.ring_idx) = saved_ring;
            let mut s = BitWriter::default();
            write_meta_header(&mut s, mlen, true);
            self.writer.append(&s);
            self.writer.align();
            let from = start - self.base;
            self.writer.bytes.extend_from_slice(&self.hist[from..from + mlen]);
        } else {
            self.writer.append(&w);
        }
        self.encoded = end;
    }
}

/// Meta-block header of a non-final meta-block of `mlen` bytes.
fn write_meta_header(w: &mut BitWriter, mlen: usize, uncompressed: bool) {
    let m = mlen - 1;
    let nibbles = if m < 1 << 16 {
        4
    } else if m < 1 << 20 {
        5
    } else {
        6
    };
    w.put(1, 0); // ISLAST
    w.put(2, nibbles - 4);
    w.put(nibbles as u32 * 4, m as u64);
    w.put(1, u64::from(uncompressed)); // ISUNCOMPRESSED
}

/// Compresses `data` in one call.
pub fn compress(data: &[u8]) -> Vec<u8> {
    BrotliEncoder::compress(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brotli::decompress;

    fn round_trip(data: &[u8]) -> Vec<u8> {
        let c = compress(data);
        let d = decompress(&c, usize::MAX).expect("decodes");
        assert_eq!(d, data);
        c
    }

    #[test]
    fn empty_input_is_one_byte() {
        let c = round_trip(b"");
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn short_and_single_symbol_inputs() {
        round_trip(b"a");
        round_trip(b"ab");
        round_trip(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        round_trip(b"expected output");
    }

    #[test]
    fn text_shrinks() {
        let text = "the quick brown fox jumps over the lazy dog. ".repeat(400);
        let c = round_trip(text.as_bytes());
        assert!(c.len() * 20 < text.len(), "{} vs {}", c.len(), text.len());
    }

    #[test]
    fn random_bytes_are_stored_not_inflated() {
        let mut x = 0x1234_5678u32;
        let data: Vec<u8> = (0..100_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        let c = round_trip(&data);
        assert!(c.len() < data.len() + 64);
    }

    #[test]
    fn multi_block_and_streamed_input() {
        let mut data = Vec::new();
        for i in 0..60_000u32 {
            data.extend_from_slice(format!("line {} value {}\n", i % 977, i * 7 % 13).as_bytes());
        }
        assert!(data.len() > 2 * BLOCK_SIZE);
        let whole = round_trip(&data);
        let mut enc = BrotliEncoder::new();
        let mut out = Vec::new();
        for chunk in data.chunks(7_777) {
            enc.push(chunk, &mut out);
        }
        enc.finish(&mut out);
        assert_eq!(decompress(&out, usize::MAX).unwrap(), data);
        assert!(whole.len() < data.len() / 4);
    }

    #[test]
    fn distance_codes_round_trip_the_decoder_formula() {
        for d in 1..5000usize {
            let (code, nbits, extra) = distance_code(d);
            let x = code - 16;
            let ndistbits = 1 + (x >> 1) as u32;
            assert_eq!(ndistbits, nbits);
            let offset = ((2 + (x & 1)) << ndistbits) - 4;
            assert_eq!(offset + extra as usize + 1, d);
        }
    }

    #[test]
    fn zero_runs_stack_like_the_decoder() {
        for run in 3..5000usize {
            let mut items = Vec::new();
            push_zero_run(&mut items, run);
            let mut repeat = 0usize;
            for &(s, e) in &items {
                assert_eq!(s, 17);
                if repeat > 0 {
                    repeat = (repeat - 2) << 3;
                }
                repeat += e as usize + 3;
            }
            assert_eq!(repeat, run);
        }
    }

    #[test]
    fn length_limited_codes_fit() {
        let freqs: Vec<u32> = (0..300).map(|i| 1u32 << (i % 30)).collect();
        let l = code_lengths(&freqs, 15);
        assert!(l.iter().all(|&x| x <= 15 && x > 0));
        let kraft: f64 = l.iter().map(|&x| 0.5f64.powi(i32::from(x))).sum();
        assert!((kraft - 1.0).abs() < 1e-9);
    }
}
