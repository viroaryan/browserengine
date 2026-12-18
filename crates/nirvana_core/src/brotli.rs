//! Brotli decompression (RFC 7932): meta-blocks, prefix codes, block switching,
//! context modelling, the distance ring buffer and the static dictionary with its 121
//! word transforms. Used for `Content-Encoding: br`.

use crate::brotli_tables::{CONTEXT_LOOKUP, TRANSFORMS};

static DICTIONARY: &[u8; 122_784] = include_bytes!("brotli_dictionary.bin");

const DICT_OFFSETS: [u32; 25] = [
    0, 0, 0, 0, 0, 4096, 9216, 21504, 35840, 44032, 53248, 63488, 74752, 87040, 93696, 100_864, 104_704, 106_752, 108_928, 113_536,
    115_968, 118_528, 119_872, 121_280, 122_016,
];
const DICT_SIZE_BITS: [u8; 25] = [0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5];

const BLOCK_LEN_BASE: [u32; 26] = [
    1, 5, 9, 13, 17, 25, 33, 41, 49, 65, 81, 97, 113, 145, 177, 209, 241, 305, 369, 497, 753, 1265, 2289, 4337, 8433, 16625,
];
const BLOCK_LEN_EXTRA: [u8; 26] = [2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 7, 8, 9, 10, 11, 12, 13, 24];
pub(crate) const INSERT_BASE: [u32; 24] = [0, 1, 2, 3, 4, 5, 6, 8, 10, 14, 18, 26, 34, 50, 66, 98, 130, 194, 322, 578, 1090, 2114, 6210, 22594];
pub(crate) const INSERT_EXTRA: [u8; 24] = [0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 12, 14, 24];
pub(crate) const COPY_BASE: [u32; 24] = [2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 14, 18, 22, 30, 38, 54, 70, 102, 134, 198, 326, 582, 1094, 2118];
pub(crate) const COPY_EXTRA: [u8; 24] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 7, 8, 9, 10, 24];
/// (insert code base, copy code base) of each 64-symbol cell of the command alphabet.
pub(crate) const CELLS: [(u32, u32); 11] = [(0, 0), (0, 8), (0, 0), (0, 8), (8, 0), (8, 8), (0, 16), (16, 0), (8, 16), (16, 8), (16, 16)];
pub(crate) const CODE_LENGTH_ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const CL_PREFIX_LEN: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 4, 2, 2, 2, 3, 2, 2, 2, 4];
const CL_PREFIX_VALUE: [u8; 16] = [0, 4, 3, 2, 0, 4, 3, 1, 0, 4, 3, 2, 0, 4, 3, 5];

/// Why a Brotli stream could not be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrotliError(pub &'static str);

impl std::fmt::Display for BrotliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for BrotliError {}

type Result<T> = std::result::Result<T, BrotliError>;

fn bad(msg: &'static str) -> BrotliError {
    BrotliError(msg)
}

/// The output limit was reached.
pub const LIMIT_EXCEEDED: BrotliError = BrotliError("output limit exceeded");

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, buf: 0, count: 0 }
    }

    #[inline]
    fn refill(&mut self) {
        while self.count <= 56 && self.pos < self.data.len() {
            self.buf |= u64::from(self.data[self.pos]) << self.count;
            self.pos += 1;
            self.count += 8;
        }
    }

    /// Up to 24 bits without consuming; missing bits past the end read as zero.
    #[inline]
    fn peek(&mut self, n: u32) -> u32 {
        if self.count < n {
            self.refill();
        }
        (self.buf & ((1u64 << n) - 1)) as u32
    }

    #[inline]
    fn consume(&mut self, n: u32) -> Result<()> {
        if self.count < n {
            self.refill();
            if self.count < n {
                return Err(bad("truncated stream"));
            }
        }
        self.buf >>= n;
        self.count -= n;
        Ok(())
    }

    #[inline]
    fn read(&mut self, n: u32) -> Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        let v = self.peek(n);
        self.consume(n)?;
        Ok(v)
    }

    /// Bytes of input used so far (a partly read byte counts as used).
    fn consumed(&self) -> usize {
        self.pos - (self.count / 8) as usize
    }

    fn align(&mut self) {
        let r = self.count % 8;
        self.buf >>= r;
        self.count -= r;
    }

    /// Copies `n` whole bytes (after `align`).
    fn bytes(&mut self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut left = n;
        while left > 0 && self.count >= 8 {
            out.push(self.buf as u8);
            self.buf >>= 8;
            self.count -= 8;
            left -= 1;
        }
        let end = self.pos.checked_add(left).ok_or_else(|| bad("bad length"))?;
        let chunk = self.data.get(self.pos..end).ok_or_else(|| bad("truncated uncompressed block"))?;
        out.extend_from_slice(chunk);
        self.pos = end;
        Ok(())
    }

    fn skip_bytes(&mut self, n: usize) -> Result<()> {
        let mut left = n;
        while left > 0 && self.count >= 8 {
            self.buf >>= 8;
            self.count -= 8;
            left -= 1;
        }
        self.pos = self.pos.checked_add(left).filter(|&p| p <= self.data.len()).ok_or_else(|| bad("truncated metadata"))?;
        Ok(())
    }
}

const PRIMARY: u32 = 10;

/// Canonical prefix code, read most-significant code bit first from the LSB-first stream.
struct Code {
    table: Vec<(u16, u8)>,
    sorted: Vec<u16>,
    first_code: [u32; 16],
    first_index: [u32; 16],
    count: [u16; 16],
    single: Option<u16>,
}

impl Code {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut count = [0u16; 16];
        let mut used = 0usize;
        let mut last = 0u16;
        for (s, &l) in lengths.iter().enumerate() {
            if l > 0 {
                count[l as usize] += 1;
                used += 1;
                last = s as u16;
            }
        }
        let mut c = Self { table: Vec::new(), sorted: Vec::new(), first_code: [0; 16], first_index: [0; 16], count, single: None };
        if used == 0 {
            return Err(bad("empty prefix code"));
        }
        if used == 1 {
            c.single = Some(last);
            return Ok(c);
        }
        let mut code = 0u32;
        let mut index = 0u32;
        for len in 1..16 {
            code = (code + u32::from(count[len - 1])) << 1;
            c.first_code[len] = code;
            c.first_index[len] = index;
            index += u32::from(count[len]);
        }
        let mut offs = c.first_index;
        c.sorted = vec![0; used];
        for (s, &l) in lengths.iter().enumerate() {
            if l > 0 {
                c.sorted[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        c.table = vec![(0, 0); 1 << PRIMARY];
        let mut next = c.first_code;
        for &s in &c.sorted {
            let l = u32::from(lengths[s as usize]);
            let v = next[l as usize];
            next[l as usize] += 1;
            if l <= PRIMARY {
                let rev = v.reverse_bits() >> (32 - l);
                let mut i = rev;
                while i < (1 << PRIMARY) {
                    c.table[i as usize] = (s, l as u8);
                    i += 1 << l;
                }
            }
        }
        Ok(c)
    }

    #[inline]
    fn read(&self, br: &mut Bits) -> Result<u16> {
        if let Some(s) = self.single {
            return Ok(s);
        }
        let peek = br.peek(15);
        let (s, l) = self.table[(peek & ((1 << PRIMARY) - 1)) as usize];
        if l > 0 {
            br.consume(u32::from(l))?;
            return Ok(s);
        }
        let mut code = 0u32;
        for len in 1..16u32 {
            code = (code << 1) | ((peek >> (len - 1)) & 1);
            let first = self.first_code[len as usize];
            if code >= first && code < first + u32::from(self.count[len as usize]) {
                br.consume(len)?;
                return Ok(self.sorted[(self.first_index[len as usize] + code - first) as usize]);
            }
        }
        Err(bad("invalid prefix code"))
    }
}

/// Reads a prefix code over `alphabet` symbols (RFC 7932 section 3.4 / 3.5).
fn read_code(br: &mut Bits, alphabet: usize) -> Result<Code> {
    let mut lengths = vec![0u8; alphabet];
    let hskip = br.read(2)?;
    if hskip == 1 {
        let bits = usize::BITS - (alphabet - 1).leading_zeros();
        let n = br.read(2)? as usize + 1;
        let mut syms = [0usize; 4];
        for s in syms.iter_mut().take(n) {
            *s = br.read(bits)? as usize;
            if *s >= alphabet {
                return Err(bad("simple code symbol out of range"));
            }
        }
        for i in 0..n {
            if syms[..i].contains(&syms[i]) {
                return Err(bad("duplicate simple code symbol"));
            }
        }
        let lens: &[u8] = match n {
            1 => &[1],
            2 => &[1, 1],
            3 => &[1, 2, 2],
            _ => {
                if br.read(1)? == 1 {
                    &[1, 2, 3, 3]
                } else {
                    &[2, 2, 2, 2]
                }
            }
        };
        for i in 0..n {
            lengths[syms[i]] = lens[i];
        }
        return Code::new(&lengths);
    }
    // Complex code: code-length code lengths first.
    let mut cl = [0u8; 18];
    let mut space: i32 = 32;
    let mut num = 0;
    for &idx in CODE_LENGTH_ORDER.iter().skip(hskip as usize) {
        let p = br.peek(4) as usize;
        br.consume(u32::from(CL_PREFIX_LEN[p]))?;
        let v = CL_PREFIX_VALUE[p];
        cl[idx] = v;
        if v != 0 {
            space -= 32 >> v;
            num += 1;
            if space <= 0 {
                break;
            }
        }
    }
    if !(num == 1 || space == 0) {
        return Err(bad("invalid code length code"));
    }
    let cl_code = Code::new(&cl)?;
    let mut symbol = 0;
    let mut prev = 8u8;
    let mut repeat = 0usize;
    let mut repeat_len = 0u8;
    let mut space: i32 = 32768;
    while symbol < alphabet && space > 0 {
        let c = cl_code.read(br)? as u8;
        if c < 16 {
            repeat = 0;
            if c != 0 {
                lengths[symbol] = c;
                prev = c;
                space -= 32768 >> c;
            }
            symbol += 1;
        } else {
            let extra = if c == 16 { 2 } else { 3 };
            let new_len = if c == 16 { prev } else { 0 };
            if repeat_len != new_len {
                repeat = 0;
                repeat_len = new_len;
            }
            let old = repeat;
            if repeat > 0 {
                repeat = (repeat - 2) << extra;
            }
            repeat += br.read(extra)? as usize + 3;
            let delta = repeat - old;
            if symbol + delta > alphabet {
                return Err(bad("code length repeat overflows"));
            }
            if repeat_len != 0 {
                lengths[symbol..symbol + delta].fill(repeat_len);
                space -= (delta as i32) * (32768 >> repeat_len);
            }
            symbol += delta;
        }
    }
    if space != 0 {
        return Err(bad("incomplete prefix code"));
    }
    Code::new(&lengths)
}

fn var_len_u8(br: &mut Bits) -> Result<u32> {
    if br.read(1)? == 0 {
        return Ok(0);
    }
    let n = br.read(3)?;
    if n == 0 { Ok(1) } else { Ok((1 << n) + br.read(n)?) }
}

fn read_block_len(br: &mut Bits, code: &Code) -> Result<u32> {
    let s = code.read(br)? as usize;
    Ok(BLOCK_LEN_BASE[s] + br.read(u32::from(BLOCK_LEN_EXTRA[s]))?)
}

/// Block-type switching state of one category (literals, commands or distances).
struct Blocks {
    n: u32,
    types: Option<Code>,
    lens: Option<Code>,
    current: u32,
    prev: u32,
    left: u32,
}

impl Blocks {
    fn read(br: &mut Bits) -> Result<Self> {
        let n = var_len_u8(br)? + 1;
        if n < 2 {
            return Ok(Self { n, types: None, lens: None, current: 0, prev: 1, left: u32::MAX });
        }
        let types = read_code(br, n as usize + 2)?;
        let lens = read_code(br, 26)?;
        let left = read_block_len(br, &lens)?;
        Ok(Self { n, types: Some(types), lens: Some(lens), current: 0, prev: 1, left })
    }

    /// Counts one symbol of this category, switching block type first when due.
    #[inline]
    fn tick(&mut self, br: &mut Bits) -> Result<bool> {
        let mut switched = false;
        if self.left == 0 {
            let (Some(types), Some(lens)) = (&self.types, &self.lens) else { return Err(bad("block switch without codes")) };
            let s = types.read(br)?;
            let t = match s {
                0 => self.prev,
                1 => (self.current + 1) % self.n,
                _ => u32::from(s) - 2,
            };
            if t >= self.n {
                return Err(bad("bad block type"));
            }
            self.prev = self.current;
            self.current = t;
            self.left = read_block_len(br, lens)?;
            switched = true;
        }
        self.left = self.left.wrapping_sub(1);
        Ok(switched)
    }
}

fn read_context_map(br: &mut Bits, size: usize, trees: u32) -> Result<Vec<u8>> {
    let mut map = vec![0u8; size];
    if trees < 2 {
        return Ok(map);
    }
    let rle_max = if br.read(1)? == 1 { br.read(4)? + 1 } else { 0 };
    let code = read_code(br, (trees + rle_max) as usize)?;
    let mut i = 0;
    while i < size {
        let s = u32::from(code.read(br)?);
        if s == 0 {
            map[i] = 0;
            i += 1;
        } else if s <= rle_max {
            let run = (1usize << s) + br.read(s)? as usize;
            if i + run > size {
                return Err(bad("context map run overflows"));
            }
            i += run; // already zero
        } else {
            let v = s - rle_max;
            if v >= trees {
                return Err(bad("bad context map value"));
            }
            map[i] = v as u8;
            i += 1;
        }
    }
    if br.read(1)? == 1 {
        let mut mtf: Vec<u8> = (0..=255).collect();
        for v in &mut map {
            let idx = *v as usize;
            let value = mtf[idx];
            *v = value;
            mtf.copy_within(0..idx, 1);
            mtf[0] = value;
        }
    }
    Ok(map)
}

fn upper(word: &mut [u8], at: usize) -> usize {
    let Some(&b) = word.get(at) else { return 1 };
    if b < 0xc0 {
        if b.is_ascii_lowercase() {
            word[at] ^= 32;
        }
        1
    } else if b < 0xe0 {
        if let Some(x) = word.get_mut(at + 1) {
            *x ^= 32;
        }
        2
    } else {
        if let Some(x) = word.get_mut(at + 2) {
            *x ^= 5;
        }
        3
    }
}

fn dictionary_word(out: &mut Vec<u8>, len: usize, word_id: usize) -> Result<()> {
    let bits = DICT_SIZE_BITS[len];
    let idx = word_id & ((1 << bits) - 1);
    let transform = word_id >> bits;
    let (prefix, kind, suffix) = *TRANSFORMS.get(transform).ok_or_else(|| bad("bad dictionary transform"))?;
    let start = DICT_OFFSETS[len] as usize + idx * len;
    let mut word = DICTIONARY[start..start + len].to_vec();
    match kind {
        1..=9 => word.truncate(len.saturating_sub(kind as usize)),
        12..=20 => {
            let skip = (kind as usize - 11).min(word.len());
            word.drain(..skip);
        }
        _ => {}
    }
    if kind == 10 && !word.is_empty() {
        upper(&mut word, 0);
    } else if kind == 11 {
        let mut i = 0;
        while i < word.len() {
            i += upper(&mut word, i);
        }
    }
    out.extend_from_slice(prefix);
    out.extend_from_slice(&word);
    out.extend_from_slice(suffix);
    Ok(())
}

/// Decompresses a Brotli stream into `out` (appending). On error `out` keeps what was
/// decoded so far, so a truncated download still shows its beginning.
pub fn decompress_into(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<()> {
    decode_stream(data, out, limit).map(|_| ())
}

/// Like [`decompress_into`], but returns how many bytes of `data` the stream used, so
/// a caller can tell trailing bytes after the final meta-block apart from the stream.
pub fn decompress_prefix(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<usize> {
    decode_stream(data, out, limit)
}

/// Whether `err` only means the input ended early: more bytes may still make the
/// stream decodable.
pub fn is_truncation(err: &BrotliError) -> bool {
    matches!(err.0, "truncated stream" | "truncated uncompressed block" | "truncated metadata")
}

/// Smallest and largest window sizes of the large-window extension.
const LARGE_MIN_WBITS: u32 = 10;
const LARGE_MAX_WBITS: u32 = 30;
/// Most extra bits a distance code can carry, in standard and large-window streams.
const MAX_DISTANCE_BITS: usize = 24;
const LARGE_MAX_DISTANCE_BITS: usize = 62;

fn decode_stream(data: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<usize> {
    let base = out.len();
    let mut br = Bits::new(data);
    let mut large_window = false;
    let wbits = if br.read(1)? == 0 {
        16
    } else {
        let n = br.read(3)?;
        if n != 0 {
            17 + n
        } else {
            match br.read(3)? {
                0 => 17,
                1 => {
                    // Large-window extension (lgwin 10..=30): a reserved zero bit,
                    // then the window size in six bits.
                    if br.read(1)? != 0 {
                        return Err(bad("invalid large-window header"));
                    }
                    let bits = br.read(6)?;
                    if !(LARGE_MIN_WBITS..=LARGE_MAX_WBITS).contains(&bits) {
                        return Err(bad("invalid large-window size"));
                    }
                    large_window = true;
                    bits
                }
                m => 8 + m,
            }
        }
    };
    let window = (1usize << wbits) - 16;
    let mut dist_rb = [16usize, 15, 11, 4]; // oldest .. newest
    let mut dist_idx = 3usize;

    loop {
        let is_last = br.read(1)? == 1;
        if is_last && br.read(1)? == 1 {
            return Ok(br.consumed());
        }
        let nibbles = match br.read(2)? {
            3 => 0,
            n => n + 4,
        };
        if nibbles == 0 {
            if br.read(1)? != 0 {
                return Err(bad("reserved bit set"));
            }
            let skip_bytes = br.read(2)?;
            let mut skip = 0usize;
            for i in 0..skip_bytes {
                skip |= (br.read(8)? as usize) << (8 * i);
            }
            if skip_bytes > 0 {
                skip += 1;
            }
            br.align();
            br.skip_bytes(skip)?;
            if is_last {
                return Ok(br.consumed());
            }
            continue;
        }
        let mlen = br.read(nibbles * 4)? as usize + 1;
        if out.len() - base + mlen > limit {
            return Err(LIMIT_EXCEEDED);
        }
        if !is_last && br.read(1)? == 1 {
            br.align();
            br.bytes(mlen, out)?;
            continue;
        }

        let mut lit_blocks = Blocks::read(&mut br)?;
        let mut cmd_blocks = Blocks::read(&mut br)?;
        let mut dist_blocks = Blocks::read(&mut br)?;
        let npostfix = br.read(2)?;
        let ndirect = br.read(4)? << npostfix;
        let mut modes = Vec::with_capacity(lit_blocks.n as usize);
        for _ in 0..lit_blocks.n {
            modes.push(br.read(2)? as usize);
        }
        let lit_trees = var_len_u8(&mut br)? + 1;
        let lit_map = read_context_map(&mut br, 64 * lit_blocks.n as usize, lit_trees)?;
        let dist_trees = var_len_u8(&mut br)? + 1;
        let dist_map = read_context_map(&mut br, 4 * dist_blocks.n as usize, dist_trees)?;
        let mut lit_codes = Vec::with_capacity(lit_trees as usize);
        for _ in 0..lit_trees {
            lit_codes.push(read_code(&mut br, 256)?);
        }
        let mut cmd_codes = Vec::with_capacity(cmd_blocks.n as usize);
        for _ in 0..cmd_blocks.n {
            cmd_codes.push(read_code(&mut br, 704)?);
        }
        let max_dist_bits = if large_window { LARGE_MAX_DISTANCE_BITS } else { MAX_DISTANCE_BITS };
        let dist_alphabet = 16 + ndirect as usize + (max_dist_bits << (npostfix + 1));
        let mut dist_codes = Vec::with_capacity(dist_trees as usize);
        for _ in 0..dist_trees {
            dist_codes.push(read_code(&mut br, dist_alphabet)?);
        }
        let postfix_mask = (1usize << npostfix) - 1;

        let end = out.len() + mlen;
        let mut lut = &CONTEXT_LOOKUP[modes[0] * 512..modes[0] * 512 + 512];
        let mut lit_map_off = 0usize;
        while out.len() < end {
            cmd_blocks.tick(&mut br)?;
            let sym = u32::from(cmd_codes[cmd_blocks.current as usize].read(&mut br)?);
            let cell = (sym >> 6) as usize;
            let (ib, cb) = CELLS[cell];
            let ic = (ib + ((sym >> 3) & 7)) as usize;
            let cc = (cb + (sym & 7)) as usize;
            let insert = INSERT_BASE[ic] + br.read(u32::from(INSERT_EXTRA[ic]))?;
            let copy = (COPY_BASE[cc] + br.read(u32::from(COPY_EXTRA[cc]))?) as usize;
            if out.len() + insert as usize > end {
                return Err(bad("insert past meta-block end"));
            }
            for _ in 0..insert {
                if lit_blocks.tick(&mut br)? {
                    let t = lit_blocks.current as usize;
                    lut = &CONTEXT_LOOKUP[modes[t] * 512..modes[t] * 512 + 512];
                    lit_map_off = 64 * t;
                }
                let n = out.len() - base;
                let p1 = if n >= 1 { out[out.len() - 1] } else { 0 };
                let p2 = if n >= 2 { out[out.len() - 2] } else { 0 };
                let ctx = (lut[p1 as usize] | lut[256 + p2 as usize]) as usize;
                let tree = lit_map[lit_map_off + ctx] as usize;
                out.push(lit_codes[tree].read(&mut br)? as u8);
            }
            if out.len() >= end {
                break;
            }
            let dcode = if cell < 2 {
                0
            } else {
                dist_blocks.tick(&mut br)?;
                let cid = if copy > 4 { 3 } else { copy - 2 };
                let tree = dist_map[4 * dist_blocks.current as usize + cid] as usize;
                dist_codes[tree].read(&mut br)? as usize
            };
            let last = |k: usize| dist_rb[(dist_idx + 4 - k) % 4];
            let distance: i64 = match dcode {
                0 => last(0) as i64,
                1 => last(1) as i64,
                2 => last(2) as i64,
                3 => last(3) as i64,
                4..=9 => {
                    let d = [-1i64, 1, -2, 2, -3, 3][dcode - 4];
                    last(0) as i64 + d
                }
                10..=15 => {
                    let d = [-1i64, 1, -2, 2, -3, 3][dcode - 10];
                    last(1) as i64 + d
                }
                _ if dcode < 16 + ndirect as usize => (dcode - 15) as i64,
                _ => {
                    let x = dcode - ndirect as usize - 16;
                    let ndistbits = 1 + (x >> (npostfix + 1)) as u32;
                    if ndistbits > 30 {
                        return Err(bad("invalid distance"));
                    }
                    let hcode = x >> npostfix;
                    let lcode = x & postfix_mask;
                    let offset = ((2 + (hcode & 1)) << ndistbits) - 4;
                    let extra = br.read(ndistbits)? as usize;
                    (((offset + extra) << npostfix) + lcode + ndirect as usize + 1) as i64
                }
            };
            if distance <= 0 {
                return Err(bad("invalid distance"));
            }
            let distance = distance as usize;
            let max_distance = window.min(out.len() - base);
            if distance > max_distance {
                if !(4..=24).contains(&copy) {
                    return Err(bad("invalid dictionary word length"));
                }
                dictionary_word(out, copy, distance - max_distance - 1)?;
                if out.len() > end {
                    return Err(bad("dictionary word past meta-block end"));
                }
            } else {
                if out.len() + copy > end {
                    return Err(bad("copy past meta-block end"));
                }
                let start = out.len() - distance;
                if distance >= copy {
                    out.extend_from_within(start..start + copy);
                } else {
                    for k in 0..copy {
                        let b = out[start + k];
                        out.push(b);
                    }
                }
                if dcode != 0 {
                    dist_idx = (dist_idx + 1) % 4;
                    dist_rb[dist_idx] = distance;
                }
            }
        }
        if is_last {
            return Ok(br.consumed());
        }
    }
}

/// Decompresses a whole Brotli stream.
pub fn decompress(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    decompress_into(data, &mut out, limit)?;
    Ok(out)
}

#[cfg(test)]
mod large_window_tests {
    use super::*;

    #[test]
    fn large_window_streams_decode() {
        // "Hello World" encoded with large_window = true and lgwin = 25.
        let data = [17u8, 25, 20, 0, 2, 72, 101, 108, 108, 111, 32, 87, 111, 114, 108, 100, 3];
        let mut out = Vec::new();
        decompress_into(&data, &mut out, 1 << 20).unwrap();
        assert_eq!(out, b"Hello World");
        // A large-window size below the minimum is refused.
        let mut bad_size = data;
        bad_size[1] = 9;
        assert!(decompress_into(&bad_size, &mut Vec::new(), 1 << 20).is_err());
    }
}
