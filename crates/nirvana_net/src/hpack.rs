//! HPACK header compression for HTTP/2 (RFC 7541).
//!
//! The decoder implements the full format: static and dynamic tables, table-size updates,
//! integer and string representations and the canonical Huffman code. The encoder emits
//! literals without indexing (using static-table names where they exist), which every
//! server must accept and which keeps the peer's view of our table trivially in sync.

use std::collections::VecDeque;

/// A header block could not be decoded; the HTTP/2 connection must be torn down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HpackError(pub &'static str);

impl std::fmt::Display for HpackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hpack: {}", self.0)
    }
}

/// RFC 7541 Appendix A.
pub const STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Code length of each symbol (0..=255 and EOS = 256) in the HPACK Huffman code
/// (RFC 7541 Appendix B). The code is canonical, so the lengths determine every code.
#[rustfmt::skip]
const HUFFMAN_LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, // 0-15
    28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28, // 16-31
     6, 10, 10, 12, 13,  6,  8, 11, 10, 10,  8, 11,  8,  6,  6,  6, // 32-47  ' '..'/'
     5,  5,  5,  6,  6,  6,  6,  6,  6,  6,  7,  8, 15,  6, 12, 10, // 48-63  '0'..'?'
    13,  6,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7,  7, // 64-79  '@'..'O'
     7,  7,  7,  7,  7,  7,  7,  7,  8,  7,  8, 13, 19, 13, 14,  6, // 80-95  'P'..'_'
    15,  5,  6,  5,  6,  5,  6,  6,  6,  5,  7,  7,  6,  6,  6,  5, // 96-111 '`'..'o'
     6,  7,  6,  5,  5,  6,  7,  7,  7,  7,  7, 15, 11, 14, 13, 28, // 112-127 'p'..DEL
    20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23, // 128-143
    24, 24, 22, 23, 24, 23, 23, 23, 23, 21, 22, 23, 22, 23, 23, 24, // 144-159
    22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, // 160-175
    21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22, 22, 23, 22, 22, 23, // 176-191
    26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, // 192-207
    19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28, 27, 27, 27, // 208-223
    20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23, // 224-239
    26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27, 26, // 240-255
    30,                                                             // EOS
];

const EOS: u16 = 256;

/// Canonical Huffman decoding tables built from `HUFFMAN_LENGTHS`.
struct HuffmanDecoder {
    /// First code of each length (index = length).
    first: [u32; 31],
    /// Number of codes of each length.
    count: [u32; 31],
    /// Index into `symbols` of the first code of each length.
    offset: [u32; 31],
    /// Symbols sorted by (length, value).
    symbols: [u16; 257],
}

impl HuffmanDecoder {
    fn new() -> Self {
        let mut count = [0u32; 31];
        for &l in &HUFFMAN_LENGTHS {
            count[usize::from(l)] += 1;
        }
        let mut symbols = [0u16; 257];
        let mut offset = [0u32; 31];
        let mut first = [0u32; 31];
        let (mut code, mut idx) = (0u32, 0u32);
        for len in 1..31 {
            first[len] = code;
            offset[len] = idx;
            let mut k = idx as usize;
            for (sym, &l) in HUFFMAN_LENGTHS.iter().enumerate() {
                if usize::from(l) == len {
                    symbols[k] = sym as u16;
                    k += 1;
                }
            }
            idx += count[len];
            code = (code + count[len]) << 1;
        }
        Self { first, count, offset, symbols }
    }

    fn decode(&self, data: &[u8]) -> Result<Vec<u8>, HpackError> {
        let mut out = Vec::with_capacity(data.len() * 8 / 5);
        let (mut code, mut len) = (0u32, 0usize);
        // Bits of the current partial code, to validate the EOS padding at the end.
        let mut all_ones = true;
        for &byte in data {
            for shift in (0..8).rev() {
                let bit = u32::from((byte >> shift) & 1);
                code = (code << 1) | bit;
                all_ones &= bit == 1;
                len += 1;
                if len > 30 {
                    return Err(HpackError("invalid Huffman code"));
                }
                let n = self.count[len];
                if n > 0 && code >= self.first[len] && code - self.first[len] < n {
                    let sym = self.symbols[(self.offset[len] + code - self.first[len]) as usize];
                    if sym == EOS {
                        return Err(HpackError("EOS symbol in string"));
                    }
                    out.push(sym as u8);
                    code = 0;
                    len = 0;
                    all_ones = true;
                }
            }
        }
        // Padding: at most 7 bits, all ones (the most significant bits of EOS).
        if len > 7 || !all_ones {
            return Err(HpackError("invalid Huffman padding"));
        }
        Ok(out)
    }
}

fn huffman() -> &'static HuffmanDecoder {
    static DECODER: std::sync::OnceLock<HuffmanDecoder> = std::sync::OnceLock::new();
    DECODER.get_or_init(HuffmanDecoder::new)
}

/// Decodes an HPACK Huffman-coded string.
pub fn huffman_decode(data: &[u8]) -> Result<Vec<u8>, HpackError> {
    huffman().decode(data)
}

/// Encodes `data` with the HPACK Huffman code (used by tests and available to callers).
pub fn huffman_encode(data: &[u8]) -> Vec<u8> {
    let d = huffman();
    let code_of = |sym: usize| -> (u64, u32) {
        let len = usize::from(HUFFMAN_LENGTHS[sym]);
        let rank = d.symbols[d.offset[len] as usize..(d.offset[len] + d.count[len]) as usize]
            .iter()
            .position(|&s| usize::from(s) == sym)
            .unwrap_or(0) as u32;
        (u64::from(d.first[len] + rank), len as u32)
    };
    let mut out = Vec::new();
    let (mut acc, mut nbits) = (0u64, 0u32);
    for &b in data {
        let (code, len) = code_of(usize::from(b));
        acc = (acc << len) | code;
        nbits += len;
        while nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
        acc &= (1u64 << nbits) - 1;
    }
    if nbits > 0 {
        out.push(((acc << (8 - nbits)) | ((1 << (8 - nbits)) - 1)) as u8);
    }
    out
}

/// Reads an HPACK integer with an `n`-bit prefix starting at `buf[*pos]`.
fn read_int(buf: &[u8], pos: &mut usize, n: u32) -> Result<usize, HpackError> {
    let first = *buf.get(*pos).ok_or(HpackError("truncated integer"))?;
    *pos += 1;
    let max = (1usize << n) - 1;
    let mut v = usize::from(first) & max;
    if v < max {
        return Ok(v);
    }
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*pos).ok_or(HpackError("truncated integer"))?;
        *pos += 1;
        if shift > 28 {
            return Err(HpackError("integer overflow"));
        }
        v += usize::from(b & 0x7F) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
}

/// Appends an HPACK integer with an `n`-bit prefix; `flags` fills the bits above the prefix.
fn write_int(out: &mut Vec<u8>, flags: u8, n: u32, mut v: usize) {
    let max = (1usize << n) - 1;
    if v < max {
        out.push(flags | v as u8);
        return;
    }
    out.push(flags | max as u8);
    v -= max;
    while v >= 0x80 {
        out.push((v & 0x7F) as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn read_string(buf: &[u8], pos: &mut usize) -> Result<String, HpackError> {
    let huff = buf.get(*pos).ok_or(HpackError("truncated string"))? & 0x80 != 0;
    let len = read_int(buf, pos, 7)?;
    let end = pos.checked_add(len).ok_or(HpackError("string too long"))?;
    let raw = buf.get(*pos..end).ok_or(HpackError("truncated string"))?;
    *pos = end;
    let bytes = if huff { huffman_decode(raw)? } else { raw.to_vec() };
    // Header values are octets; Latin-1 maps each byte to the same code point.
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => e.into_bytes().iter().map(|&b| char::from(b)).collect(),
    })
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    write_int(out, 0, 7, s.len());
    out.extend_from_slice(s.as_bytes());
}

/// HPACK decoder with its dynamic table.
#[derive(Debug)]
pub struct Decoder {
    table: VecDeque<(String, String)>,
    size: usize,
    /// Upper bound we advertised in SETTINGS_HEADER_TABLE_SIZE.
    max_allowed: usize,
    max_size: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(4096)
    }
}

impl Decoder {
    pub fn new(max_size: usize) -> Self {
        Self { table: VecDeque::new(), size: 0, max_allowed: max_size, max_size }
    }

    fn entry(&self, index: usize) -> Result<(String, String), HpackError> {
        match index {
            0 => Err(HpackError("index 0")),
            1..=61 => {
                let (n, v) = STATIC_TABLE[index - 1];
                Ok((n.to_string(), v.to_string()))
            }
            _ => self.table.get(index - 62).cloned().ok_or(HpackError("index out of range")),
        }
    }

    fn evict(&mut self) {
        while self.size > self.max_size {
            match self.table.pop_back() {
                Some((n, v)) => self.size -= n.len() + v.len() + 32,
                None => {
                    self.size = 0;
                    break;
                }
            }
        }
    }

    fn insert(&mut self, name: String, value: String) {
        let size = name.len() + value.len() + 32;
        if size > self.max_size {
            self.table.clear();
            self.size = 0;
            return;
        }
        self.size += size;
        self.table.push_front((name, value));
        self.evict();
    }

    /// Decodes a complete header block into `(name, value)` pairs in order.
    pub fn decode(&mut self, block: &[u8]) -> Result<Vec<(String, String)>, HpackError> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos < block.len() {
            let b = block[pos];
            if b & 0x80 != 0 {
                let idx = read_int(block, &mut pos, 7)?;
                out.push(self.entry(idx)?);
            } else if b & 0xC0 == 0x40 {
                let idx = read_int(block, &mut pos, 6)?;
                let name = if idx == 0 { read_string(block, &mut pos)? } else { self.entry(idx)?.0 };
                let value = read_string(block, &mut pos)?;
                self.insert(name.clone(), value.clone());
                out.push((name, value));
            } else if b & 0xE0 == 0x20 {
                let size = read_int(block, &mut pos, 5)?;
                if size > self.max_allowed {
                    return Err(HpackError("table size update too large"));
                }
                self.max_size = size;
                self.evict();
            } else {
                // 0000xxxx without indexing, 0001xxxx never indexed: same wire format.
                let idx = read_int(block, &mut pos, 4)?;
                let name = if idx == 0 { read_string(block, &mut pos)? } else { self.entry(idx)?.0 };
                let value = read_string(block, &mut pos)?;
                out.push((name, value));
            }
        }
        Ok(out)
    }
}

/// HPACK encoder: literals without indexing, static-table indices where they fit.
#[derive(Debug, Default)]
pub struct Encoder;

impl Encoder {
    /// Encodes headers (names must already be lowercase) into a header block.
    pub fn encode<'a>(&self, headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, value) in headers {
            if let Some(i) = STATIC_TABLE.iter().position(|&(n, v)| n == name && v == value && !v.is_empty()) {
                write_int(&mut out, 0x80, 7, i + 1);
                continue;
            }
            // Never-indexed for credentials so intermediaries do not compress them either.
            let sensitive = matches!(name, "authorization" | "cookie" | "proxy-authorization");
            let flags = if sensitive { 0x10 } else { 0x00 };
            match STATIC_TABLE.iter().position(|&(n, _)| n == name) {
                Some(i) => write_int(&mut out, flags, 4, i + 1),
                None => {
                    out.push(flags);
                    write_string(&mut out, name);
                }
            }
            write_string(&mut out, value);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn huffman_code_is_complete_and_matches_rfc_codes() {
        // Kraft equality: a complete prefix code.
        let kraft: f64 = HUFFMAN_LENGTHS.iter().map(|&l| 0.5f64.powi(i32::from(l))).sum();
        assert!((kraft - 1.0).abs() < 1e-12, "kraft sum {kraft}");
        let d = huffman();
        let code = |sym: usize| {
            let len = usize::from(HUFFMAN_LENGTHS[sym]);
            let rank = d.symbols[d.offset[len] as usize..].iter().position(|&s| usize::from(s) == sym).unwrap();
            d.first[len] + rank as u32
        };
        // Spot checks against RFC 7541 Appendix B across every code length.
        for (sym, want) in [
            (48, 0x0), (32, 0x14), (58, 0x5c), (38, 0xf8), (33, 0x3f8), (39, 0x7fa), (35, 0xffa),
            (0, 0x1ff8), (94, 0x3ffc), (60, 0x7ffc), (92, 0x7fff0), (128, 0xfffe6), (153, 0x1fffdc),
            (129, 0x3fffd2), (1, 0x7fffd8), (9, 0xffffea), (199, 0x1ffffec), (192, 0x3ffffe0),
            (203, 0x7ffffde), (2, 0xfffffe2), (249, 0xffffffe), (10, 0x3ffffffc), (256, 0x3fffffff),
            (122, 0x7b), (117, 0x2d), (255, 0x3ffffee), (254, 0x7fffff0), (237, 0xfffff5),
        ] {
            assert_eq!(code(sym), want, "symbol {sym}");
        }
    }

    #[test]
    fn huffman_rfc_examples() {
        for (text, enc) in [
            ("www.example.com", "f1e3 c2e5 f23a 6ba0 ab90 f4ff"),
            ("no-cache", "a8eb 1064 9cbf"),
            ("custom-key", "25a8 49e9 5ba9 7d7f"),
            ("custom-value", "25a8 49e9 5bb8 e8b4 bf"),
            ("302", "6402"),
            ("private", "aec3 771a 4b"),
            ("Mon, 21 Oct 2013 20:13:21 GMT", "d07a be94 1054 d444 a820 0595 040b 8166 e082 a62d 1bff"),
            ("https://www.example.com", "9d29 ad17 1863 c78f 0b97 c8e9 ae82 ae43 d3"),
            ("gzip", "9bd9 ab"),
            (
                "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                "94e7 821d d7f2 e6c7 b335 dfdf cd5b 3960 d5af 2708 7f36 72c1 ab27 0fb5 291f 9587 3160 65c0 03ed 4ee5 b106 3d50 07",
            ),
        ] {
            assert_eq!(huffman_decode(&hex(enc)).unwrap(), text.as_bytes(), "{text}");
            assert_eq!(huffman_encode(text.as_bytes()), hex(enc), "{text}");
        }
        // Every byte value round-trips.
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(huffman_decode(&huffman_encode(&all)).unwrap(), all);
    }

    #[test]
    fn rfc_c3_requests_without_huffman() {
        let mut d = Decoder::new(4096);
        let h = d.decode(&hex("8286 8441 0f77 7777 2e65 7861 6d70 6c65 2e63 6f6d")).unwrap();
        assert_eq!(h[3], (":authority".into(), "www.example.com".into()));
        let h = d.decode(&hex("8286 84be 5808 6e6f 2d63 6163 6865")).unwrap();
        assert_eq!(h[3], (":authority".into(), "www.example.com".into()));
        assert_eq!(h[4], ("cache-control".into(), "no-cache".into()));
        let h = d
            .decode(&hex("8287 85bf 400a 6375 7374 6f6d 2d6b 6579 0c63 7573 746f 6d2d 7661 6c75 65"))
            .unwrap();
        assert_eq!(h[2], (":path".into(), "/index.html".into()));
        assert_eq!(h[3], (":authority".into(), "www.example.com".into()));
        assert_eq!(h[4], ("custom-key".into(), "custom-value".into()));
        assert_eq!(d.size, 164);
    }

    #[test]
    fn rfc_c6_responses_with_huffman_and_eviction() {
        let mut d = Decoder::new(256);
        let h = d
            .decode(&hex(
                "4882 6402 5885 aec3 771a 4b61 96d0 7abe 9410 54d4 44a8 2005 9504 0b81 66e0 82a6 2d1b ff6e 919d 29ad 1718 63c7 8f0b 97c8 e9ae 82ae 43d3",
            ))
            .unwrap();
        assert_eq!(h[0], (":status".into(), "302".into()));
        assert_eq!(h[3], ("location".into(), "https://www.example.com".into()));
        let h = d.decode(&hex("4883 640e ffc1 c0bf")).unwrap();
        assert_eq!(h[0], (":status".into(), "307".into()));
        assert_eq!(h[1], ("cache-control".into(), "private".into()));
        let h = d
            .decode(&hex(
                "88c1 6196 d07a be94 1054 d444 a820 0595 040b 8166 e084 a62d 1bff c05a 839b d9ab 77ad 94e7 821d d7f2 e6c7 b335 dfdf cd5b 3960 d5af 2708 7f36 72c1 ab27 0fb5 291f 9587 3160 65c0 03ed 4ee5 b106 3d50 07",
            ))
            .unwrap();
        assert_eq!(h[0], (":status".into(), "200".into()));
        assert_eq!(h[4], ("content-encoding".into(), "gzip".into()));
        assert_eq!(h[5].1, "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1");
        assert_eq!(d.size, 215);
    }

    #[test]
    fn encoder_output_decodes() {
        let e = Encoder;
        let headers = [
            (":method", "GET"),
            (":scheme", "https"),
            (":path", "/a?b=c"),
            (":authority", "example.org"),
            ("user-agent", "Nirvana"),
            ("x-custom", "1"),
            ("cookie", "a=b"),
        ];
        let block = e.encode(headers.iter().copied());
        let got = Decoder::new(4096).decode(&block).unwrap();
        let want: Vec<(String, String)> = headers.iter().map(|&(n, v)| (n.into(), v.into())).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn malformed_blocks_are_errors_not_panics() {
        let mut d = Decoder::new(4096);
        for bad in [&[0x80u8][..], &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], &[0x40, 0x85], &[0x3F, 0xE1, 0x3F], &[0xBF]] {
            assert!(d.decode(bad).is_err(), "{bad:?}");
        }
        assert!(huffman_decode(&[0x00]).is_err()); // '0' then 3 zero padding bits
    }
}
