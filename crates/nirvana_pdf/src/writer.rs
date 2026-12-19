//! Sovereign Pure-Rust PDF 1.7 Document Writer.
//!
//! Features:
//! - Full PDF 1.7 object model (`Catalog`, `Pages`, `Page`, `Info`, `Font`, `XObject`, `SMask`, `ExtGState`, `Annot`)
//! - Standard-14 Type 1 fonts (`Helvetica`, `Times-Roman`, `Courier`, etc.) with exact AFM glyph width tables
//! - Vector graphics (`m`, `l`, `c`, `h`, `re`, rounded rects, `f`, `f*`, `S`, `B`, `W n`), affine transforms (`cm`),
//!   and transparency (`ExtGState` `/ca` & `/CA`)
//! - RGBA8 image XObjects with automatic `/DeviceRGB` + `/DeviceGray` `/SMask` alpha separation
//! - Pure-Rust stream filters: `FlateDecode` (RFC 1950 zlib + RFC 1951 LZ77/Fixed-Huffman + Adler-32),
//!   `ASCII85Decode`, `ASCIIHexDecode`, and uncompressed raw streams
//! - Exact 20-byte-per-entry `xref` table, `trailer`, `startxref`, `%%EOF`, plus a built-in structural validator.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};

use nirvana_core::color::Rgba;

// ============================================================================
// Errors & Colors
// ============================================================================

/// Errors produced during PDF construction or validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    InvalidDimensions(String),
    InvalidImageBuffer { expected: usize, actual: usize },
    InvalidPdfStructure(String),
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions(msg) => write!(f, "Invalid PDF dimensions: {msg}"),
            Self::InvalidImageBuffer { expected, actual } => write!(
                f,
                "Invalid RGBA8 image buffer length: expected {expected} bytes, got {actual}"
            ),
            Self::InvalidPdfStructure(msg) => write!(f, "Invalid PDF structure: {msg}"),
        }
    }
}

impl std::error::Error for PdfError {}

/// Normalized RGBA color in `[0.0, 1.0]` for PDF DeviceRGB / ExtGState alpha operations.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PdfColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl PdfColor {
    pub const BLACK: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    pub const WHITE: Self = Self {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    pub const TRANSPARENT: Self = Self {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    };

    #[inline]
    pub fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: 1.0,
        }
    }

    #[inline]
    pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
        }
    }

    #[inline]
    pub fn from_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        }
    }

    #[inline]
    pub fn from_rgba(c: Rgba) -> Self {
        Self::from_u8(c.r, c.g, c.b, c.a)
    }

    #[inline]
    pub fn is_transparent(self) -> bool {
        self.a <= 0.001
    }

    #[inline]
    pub fn alpha_quantized(self) -> u8 {
        (self.a.clamp(0.0, 1.0) * 255.0).round() as u8
    }
}

// ============================================================================
// Standard-14 PDF Fonts + Exact Adobe AFM Glyph Width Tables (ASCII 32..=126)
// ============================================================================

/// PDF 1.7 Standard-14 Type 1 built-in fonts (guaranteed present in all PDF viewers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum PdfFont {
    #[default]
    Helvetica,
    HelveticaBold,
    HelveticaOblique,
    HelveticaBoldOblique,
    TimesRoman,
    TimesBold,
    TimesItalic,
    TimesBoldItalic,
    Courier,
    CourierBold,
    CourierOblique,
    CourierBoldOblique,
    Symbol,
    ZapfDingbats,
}

impl PdfFont {
    /// PostScript BaseFont name for the PDF `/Font` dictionary.
    pub const fn base_font_name(self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::HelveticaBoldOblique => "Helvetica-BoldOblique",
            Self::TimesRoman => "Times-Roman",
            Self::TimesBold => "Times-Bold",
            Self::TimesItalic => "Times-Italic",
            Self::TimesBoldItalic => "Times-BoldItalic",
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
            Self::CourierOblique => "Courier-Oblique",
            Self::CourierBoldOblique => "Courier-BoldOblique",
            Self::Symbol => "Symbol",
            Self::ZapfDingbats => "ZapfDingbats",
        }
    }

    /// Short resource name used inside page content streams (e.g. `/F1`).
    pub const fn resource_name(self) -> &'static str {
        match self {
            Self::Helvetica => "F1",
            Self::HelveticaBold => "F2",
            Self::HelveticaOblique => "F3",
            Self::HelveticaBoldOblique => "F4",
            Self::TimesRoman => "F5",
            Self::TimesBold => "F6",
            Self::TimesItalic => "F7",
            Self::TimesBoldItalic => "F8",
            Self::Courier => "F9",
            Self::CourierBold => "F10",
            Self::CourierOblique => "F11",
            Self::CourierBoldOblique => "F12",
            Self::Symbol => "F13",
            Self::ZapfDingbats => "F14",
        }
    }

    /// Returns true if this font uses WinAnsiEncoding (Symbol & ZapfDingbats use built-in encoding).
    pub const fn uses_win_ansi_encoding(self) -> bool {
        !matches!(self, Self::Symbol | Self::ZapfDingbats)
    }

    /// Returns the exact Adobe AFM glyph advance width in `1/1000` em units for `ch`.
    pub fn char_width_1000(self, ch: char) -> u16 {
        let code = ch as u32;
        if !(32..=126).contains(&code) {
            return match self {
                Self::Courier
                | Self::CourierBold
                | Self::CourierOblique
                | Self::CourierBoldOblique => 600,
                _ => 556,
            };
        }
        let idx = (code - 32) as usize;
        match self {
            Self::Helvetica | Self::HelveticaOblique => HELVETICA_WIDTHS[idx],
            Self::HelveticaBold | Self::HelveticaBoldOblique => HELVETICA_BOLD_WIDTHS[idx],
            Self::TimesRoman => TIMES_ROMAN_WIDTHS[idx],
            Self::TimesBold => TIMES_BOLD_WIDTHS[idx],
            Self::TimesItalic => TIMES_ITALIC_WIDTHS[idx],
            Self::TimesBoldItalic => TIMES_BOLD_ITALIC_WIDTHS[idx],
            Self::Courier
            | Self::CourierBold
            | Self::CourierOblique
            | Self::CourierBoldOblique => 600,
            Self::Symbol | Self::ZapfDingbats => 600,
        }
    }

    /// Measures the exact width of `text` in PDF points at `font_size_pt` with optional `letter_spacing_pt`.
    pub fn measure_text(self, font_size_pt: f32, text: &str, letter_spacing_pt: f32) -> f32 {
        let mut total_units = 0u32;
        let mut count = 0usize;
        for ch in text.chars() {
            total_units += u32::from(self.char_width_1000(ch));
            count += 1;
        }
        let base = (total_units as f32) * font_size_pt / 1000.0;
        if count > 1 {
            base + letter_spacing_pt * ((count - 1) as f32)
        } else {
            base
        }
    }

    /// Word-wraps `text` into lines that fit within `max_width_pt`.
    pub fn wrap_text(self, font_size_pt: f32, text: &str, max_width_pt: f32) -> Vec<String> {
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let mut current = String::new();
            for word in paragraph.split_whitespace() {
                let candidate = if current.is_empty() {
                    word.to_string()
                } else {
                    format!("{current} {word}")
                };
                if !current.is_empty() && self.measure_text(font_size_pt, &candidate, 0.0) > max_width_pt {
                    lines.push(current);
                    current = word.to_string();
                } else {
                    current = candidate;
                }
            }
            lines.push(current);
        }
        lines
    }
}

/// Official Adobe AFM glyph widths for Helvetica / Helvetica-Oblique (ASCII 32..=126).
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556,
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556,
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556,
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// Official Adobe AFM glyph widths for Helvetica-Bold / Helvetica-BoldOblique (ASCII 32..=126).
const HELVETICA_BOLD_WIDTHS: [u16; 95] = [
    278, 333, 474, 556, 556, 889, 722, 238, 333, 333, 389, 584, 278, 333, 278, 278,
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 333, 333, 584, 584, 584, 611,
    975, 722, 722, 722, 722, 667, 611, 778, 722, 278, 556, 722, 611, 833, 722, 778,
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 333, 278, 333, 584, 556,
    333, 556, 611, 556, 611, 556, 333, 611, 611, 278, 278, 556, 278, 889, 611, 611,
    611, 611, 389, 556, 333, 611, 556, 778, 556, 556, 500, 389, 280, 389, 584,
];

/// Official Adobe AFM glyph widths for Times-Roman (ASCII 32..=126).
const TIMES_ROMAN_WIDTHS: [u16; 95] = [
    250, 333, 408, 500, 500, 833, 778, 180, 333, 333, 500, 564, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 278, 278, 564, 564, 564, 444,
    921, 722, 667, 667, 722, 611, 556, 722, 722, 333, 389, 722, 611, 889, 722, 722,
    556, 722, 667, 556, 611, 722, 722, 944, 722, 722, 611, 333, 278, 333, 469, 500,
    333, 444, 500, 444, 500, 444, 333, 500, 500, 278, 278, 500, 278, 778, 500, 500,
    500, 500, 333, 389, 278, 500, 500, 722, 500, 500, 444, 480, 200, 480, 541,
];

/// Official Adobe AFM glyph widths for Times-Bold (ASCII 32..=126).
const TIMES_BOLD_WIDTHS: [u16; 95] = [
    250, 333, 555, 500, 500, 1000, 833, 278, 333, 333, 500, 570, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500,
    930, 722, 667, 722, 722, 667, 611, 778, 778, 389, 500, 778, 667, 944, 722, 778,
    611, 778, 722, 556, 667, 722, 722, 1000, 722, 722, 667, 333, 278, 333, 581, 500,
    333, 500, 556, 444, 556, 444, 333, 500, 556, 278, 333, 556, 278, 833, 556, 500,
    556, 556, 444, 389, 333, 556, 500, 722, 500, 500, 444, 394, 220, 394, 520,
];

/// Official Adobe AFM glyph widths for Times-Italic (ASCII 32..=126).
const TIMES_ITALIC_WIDTHS: [u16; 95] = [
    250, 333, 420, 500, 500, 833, 778, 214, 333, 333, 500, 675, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 675, 675, 675, 500,
    920, 611, 611, 667, 722, 611, 611, 722, 722, 333, 444, 667, 556, 833, 667, 722,
    611, 722, 611, 500, 556, 722, 611, 833, 611, 556, 556, 389, 278, 389, 422, 500,
    333, 500, 500, 444, 500, 444, 278, 500, 500, 278, 278, 444, 278, 722, 500, 500,
    500, 500, 389, 389, 278, 500, 444, 667, 444, 444, 389, 400, 275, 400, 541,
];

/// Official Adobe AFM glyph widths for Times-BoldItalic (ASCII 32..=126).
const TIMES_BOLD_ITALIC_WIDTHS: [u16; 95] = [
    250, 389, 555, 500, 500, 833, 778, 278, 333, 333, 500, 570, 250, 333, 250, 278,
    500, 500, 500, 500, 500, 500, 500, 500, 500, 500, 333, 333, 570, 570, 570, 500,
    832, 667, 667, 667, 722, 667, 667, 722, 778, 389, 500, 667, 611, 889, 722, 722,
    611, 722, 667, 556, 611, 722, 667, 889, 667, 611, 611, 333, 278, 333, 570, 500,
    333, 500, 500, 444, 500, 444, 333, 500, 556, 278, 278, 500, 278, 778, 556, 500,
    500, 500, 389, 389, 278, 556, 444, 667, 500, 444, 389, 348, 220, 348, 570,
];

// ============================================================================
// Pure-Rust Stream Encoders (Flate / ASCII85 / ASCIIHex)
// ============================================================================

/// PDF stream encoding / compression filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamEncoding {
    /// Uncompressed raw stream bytes.
    None,
    /// `/ASCIIHexDecode` hexadecimal stream encoding.
    AsciiHex,
    /// `/ASCII85Decode` base-85 stream encoding.
    Ascii85,
    /// `/FlateDecode` RFC 1950 zlib + RFC 1951 DEFLATE compression.
    #[default]
    Flate,
}

impl StreamEncoding {
    pub const fn pdf_filter_name(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::AsciiHex => Some("/ASCIIHexDecode"),
            Self::Ascii85 => Some("/ASCII85Decode"),
            Self::Flate => Some("/FlateDecode"),
        }
    }

    pub fn encode(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::None => data.to_vec(),
            Self::AsciiHex => encode_ascii_hex(data),
            Self::Ascii85 => encode_ascii85(data),
            Self::Flate => encode_zlib_flate(data),
        }
    }
}

/// Encodes bytes as PDF `ASCIIHexDecode` (uppercase hex with trailing `>`).
pub fn encode_ascii_hex(data: &[u8]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(data.len() * 2 + 1);
    for &b in data {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0F) as usize]);
    }
    out.push(b'>');
    out
}

/// Encodes bytes as PDF `ASCII85Decode` (Adobe base-85 with `z` zero-tuple shorthand and `~>` EOD).
pub fn encode_ascii85(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((data.len() * 5) / 4 + 8);
    let (chunks, rem) = data.as_chunks::<4>();
    for chunk in chunks {
        let val = u32::from_be_bytes(*chunk);
        if val == 0 {
            out.push(b'z');
        } else {
            let mut digits = [0u8; 5];
            let mut v = val;
            for d in digits.iter_mut().rev() {
                *d = (v % 85) as u8 + 33;
                v /= 85;
            }
            out.extend_from_slice(&digits);
        }
    }
    if !rem.is_empty() {
        let mut padded = [0u8; 4];
        padded[..rem.len()].copy_from_slice(rem);
        let mut v = u32::from_be_bytes(padded);
        let mut digits = [0u8; 5];
        for d in digits.iter_mut().rev() {
            *d = (v % 85) as u8 + 33;
            v /= 85;
        }
        out.extend_from_slice(&digits[..rem.len() + 1]);
    }
    out.extend_from_slice(b"~>");
    out
}

/// Computes the RFC 1950 Adler-32 checksum.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + u32::from(b)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

/// Pure-Rust RFC 1950 zlib + RFC 1951 DEFLATE encoder (LZ77 + Fixed Huffman, with stored-block fallback).
pub fn encode_zlib_flate(data: &[u8]) -> Vec<u8> {
    let fixed = deflate_fixed_huffman(data);
    let stored = deflate_stored_blocks(data);
    let body = if fixed.len() < stored.len() {
        fixed
    } else {
        stored
    };

    let mut out = Vec::with_capacity(body.len() + 6);
    // Zlib header: CMF = 0x78 (DEFLATE, 32 KiB window), FLG = 0x9C (check bits valid: (0x789C % 31) == 0).
    out.push(0x78);
    out.push(0x9C);
    out.extend_from_slice(&body);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn deflate_stored_blocks(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + (data.len() / 65_535 + 1) * 5 + 5);
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
        return out;
    }
    let mut offset = 0usize;
    while offset < data.len() {
        let len = (data.len() - offset).min(65_535);
        let is_final = offset + len >= data.len();
        out.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = len as u16;
        let nlen = !len_u16;
        out.extend_from_slice(&len_u16.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&data[offset..offset + len]);
        offset += len;
    }
    out
}

struct BitWriter {
    buf: Vec<u8>,
    acc: u32,
    bits: u8,
}

impl BitWriter {
    fn new(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_bits_lsb(&mut self, val: u32, count: u8) {
        self.acc |= (val & ((1u32 << count) - 1)) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.buf.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn write_bits_msb(&mut self, val: u32, count: u8) {
        let mut rev = 0u32;
        for i in 0..count {
            if (val & (1u32 << (count - 1 - i))) != 0 {
                rev |= 1u32 << i;
            }
        }
        self.write_bits_lsb(rev, count);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.buf.push((self.acc & 0xFF) as u8);
        }
        self.buf
    }
}

fn write_fixed_lit_len(bw: &mut BitWriter, sym: u16) {
    if sym <= 143 {
        bw.write_bits_msb(u32::from(sym) + 0x30, 8);
    } else if sym <= 255 {
        bw.write_bits_msb(u32::from(sym - 144) + 0x190, 9);
    } else if sym <= 279 {
        bw.write_bits_msb(u32::from(sym - 256), 7);
    } else {
        bw.write_bits_msb(u32::from(sym - 280) + 0xC0, 8);
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn encode_length_symbol(length: usize) -> (u16, u8, u32) {
    let l = length as u16;
    for i in (0..29).rev() {
        if l >= LEN_BASE[i] {
            return (257 + i as u16, LEN_EXTRA[i], u32::from(l - LEN_BASE[i]));
        }
    }
    (257, 0, 0)
}

fn encode_distance_symbol(dist: usize) -> (u16, u8, u32) {
    let d = dist as u16;
    for i in (0..30).rev() {
        if d >= DIST_BASE[i] {
            return (i as u16, DIST_EXTRA[i], u32::from(d - DIST_BASE[i]));
        }
    }
    (0, 0, 0)
}

fn deflate_fixed_huffman(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new(data.len() / 2 + 16);
    // BFINAL = 1, BTYPE = 01 (Fixed Huffman)
    bw.write_bits_lsb(1, 1);
    bw.write_bits_lsb(1, 2);

    const HASH_BITS: usize = 12;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = vec![u32::MAX; HASH_SIZE];
    let mut pos = 0usize;
    let len = data.len();

    while pos < len {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if pos + 3 <= len {
            let raw = (u32::from(data[pos]) << 16)
                ^ (u32::from(data[pos + 1]) << 8)
                ^ u32::from(data[pos + 2]);
            let h = ((raw.wrapping_mul(2654435761u32)) >> (32 - HASH_BITS)) as usize;
            let prev = head[h];
            head[h] = pos as u32;

            if prev != u32::MAX {
                let p = prev as usize;
                let dist = pos - p;
                if dist <= 32_768 && data[p] == data[pos] && data[p + 1] == data[pos + 1] && data[p + 2] == data[pos + 2] {
                    let max_m = (len - pos).min(258);
                    let mut m = 3usize;
                    while m < max_m && data[p + m] == data[pos + m] {
                        m += 1;
                    }
                    best_len = m;
                    best_dist = dist;
                }
            }
        }

        if best_len >= 3 {
            let (lsym, lextra, lval) = encode_length_symbol(best_len);
            write_fixed_lit_len(&mut bw, lsym);
            if lextra > 0 {
                bw.write_bits_lsb(lval, lextra);
            }
            let (dsym, dextra, dval) = encode_distance_symbol(best_dist);
            bw.write_bits_msb(u32::from(dsym), 5);
            if dextra > 0 {
                bw.write_bits_lsb(dval, dextra);
            }
            pos += best_len;
        } else {
            write_fixed_lit_len(&mut bw, u16::from(data[pos]));
            pos += 1;
        }
    }

    // End-of-block symbol 256
    write_fixed_lit_len(&mut bw, 256);
    bw.finish()
}

// ============================================================================
// Images, Annotations, Graphics States & Content Stream Builder
// ============================================================================

/// Identifier for a registered image XObject inside a [`PdfDocument`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PdfImageId(pub usize);

/// An RGBA8 raster image split into PDF `/DeviceRGB` color bytes and optional `/DeviceGray` `/SMask`.
#[derive(Debug, Clone)]
pub struct PdfImage {
    pub width: u32,
    pub height: u32,
    pub rgb_data: Vec<u8>,
    pub alpha_mask: Option<Vec<u8>>,
}

impl PdfImage {
    /// Creates a [`PdfImage`] from raw RGBA8 pixel bytes (`width * height * 4`).
    pub fn from_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Self, PdfError> {
        if width == 0 || height == 0 {
            return Err(PdfError::InvalidDimensions(format!(
                "image dimensions must be non-zero, got {width}x{height}"
            )));
        }
        let expected = (width as usize) * (height as usize) * 4;
        if rgba.len() != expected {
            return Err(PdfError::InvalidImageBuffer {
                expected,
                actual: rgba.len(),
            });
        }
        let pixels = (width as usize) * (height as usize);
        let mut rgb_data = Vec::with_capacity(pixels * 3);
        let mut alpha = Vec::with_capacity(pixels);
        let mut has_transparency = false;

        for px in rgba.as_chunks::<4>().0 {
            rgb_data.push(px[0]);
            rgb_data.push(px[1]);
            rgb_data.push(px[2]);
            alpha.push(px[3]);
            if px[3] < 255 {
                has_transparency = true;
            }
        }

        Ok(Self {
            width,
            height,
            rgb_data,
            alpha_mask: if has_transparency { Some(alpha) } else { None },
        })
    }

    pub fn has_alpha(&self) -> bool {
        self.alpha_mask.is_some()
    }
}

/// PDF line cap style (`J` operator).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfLineCap {
    Butt = 0,
    Round = 1,
    ProjectingSquare = 2,
}

/// PDF line join style (`j` operator).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfLineJoin {
    Miter = 0,
    Round = 1,
    Bevel = 2,
}

/// Clickable hyperlink annotation placed on a [`PdfPage`].
#[derive(Debug, Clone, PartialEq)]
pub struct PdfLinkAnnotation {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub uri: String,
}

/// Key for deduplicated `ExtGState` alpha dictionaries (quantized fill/stroke alpha 0..=255).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExtGStateKey {
    pub fill_alpha: u8,
    pub stroke_alpha: u8,
}

impl ExtGStateKey {
    pub fn resource_name(self) -> String {
        format!("GS_{}_{}", self.fill_alpha, self.stroke_alpha)
    }
}

/// PDF 1.7 page content stream builder (`BT/ET`, `Tf`, `Td`, `Tj`, `m`, `l`, `c`, `re`, `f`, `S`, `W n`, `Do`, etc.).
#[derive(Debug, Clone, Default)]
pub struct PdfStream {
    ops: String,
    pub(crate) used_fonts: BTreeSet<PdfFont>,
    pub(crate) used_images: BTreeSet<PdfImageId>,
    pub(crate) used_gstates: BTreeSet<ExtGStateKey>,
}

impl PdfStream {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        &self.ops
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.ops.as_bytes()
    }

    // -- Graphics State --

    pub fn save_state(&mut self) -> &mut Self {
        self.ops.push_str("q\n");
        self
    }

    pub fn restore_state(&mut self) -> &mut Self {
        self.ops.push_str("Q\n");
        self
    }

    /// Concatenates a 2D affine transformation matrix `[a b c d e f] cm`.
    pub fn concat_matrix(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} {} {} {} cm",
            fmt_f32(a),
            fmt_f32(b),
            fmt_f32(c),
            fmt_f32(d),
            fmt_f32(e),
            fmt_f32(f)
        );
        self
    }

    /// Applies fill & stroke alpha transparency via a registered `/ExtGState` (`gs` operator).
    pub fn set_alpha(&mut self, fill_alpha: f32, stroke_alpha: f32) -> &mut Self {
        let key = ExtGStateKey {
            fill_alpha: (fill_alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
            stroke_alpha: (stroke_alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
        };
        self.used_gstates.insert(key);
        let _ = writeln!(self.ops, "/{} gs", key.resource_name());
        self
    }

    pub fn set_line_width(&mut self, width: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} w", fmt_f32(width.max(0.0)));
        self
    }

    pub fn set_line_cap(&mut self, cap: PdfLineCap) -> &mut Self {
        let _ = writeln!(self.ops, "{} J", cap as u8);
        self
    }

    pub fn set_line_join(&mut self, join: PdfLineJoin) -> &mut Self {
        let _ = writeln!(self.ops, "{} j", join as u8);
        self
    }

    /// Sets stroke dash pattern `[dash_array] phase d`. Empty slice resets to solid.
    pub fn set_dash(&mut self, pattern: &[f32], phase: f32) -> &mut Self {
        self.ops.push('[');
        for (i, &v) in pattern.iter().enumerate() {
            if i > 0 {
                self.ops.push(' ');
            }
            self.ops.push_str(&fmt_f32(v.max(0.0)));
        }
        let _ = writeln!(self.ops, "] {} d", fmt_f32(phase));
        self
    }

    // -- Color --

    pub fn set_fill_color(&mut self, color: PdfColor) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} rg",
            fmt_f32(color.r),
            fmt_f32(color.g),
            fmt_f32(color.b)
        );
        if color.alpha_quantized() < 255 {
            self.set_alpha(color.a, 1.0);
        }
        self
    }

    pub fn set_stroke_color(&mut self, color: PdfColor) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} RG",
            fmt_f32(color.r),
            fmt_f32(color.g),
            fmt_f32(color.b)
        );
        if color.alpha_quantized() < 255 {
            self.set_alpha(1.0, color.a);
        }
        self
    }

    pub fn set_fill_gray(&mut self, gray: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} g", fmt_f32(gray.clamp(0.0, 1.0)));
        self
    }

    pub fn set_stroke_gray(&mut self, gray: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} G", fmt_f32(gray.clamp(0.0, 1.0)));
        self
    }

    // -- Path Construction & Painting --

    pub fn move_to(&mut self, x: f32, y: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} {} m", fmt_f32(x), fmt_f32(y));
        self
    }

    pub fn line_to(&mut self, x: f32, y: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} {} l", fmt_f32(x), fmt_f32(y));
        self
    }

    pub fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} {} {} {} c",
            fmt_f32(x1),
            fmt_f32(y1),
            fmt_f32(x2),
            fmt_f32(y2),
            fmt_f32(x3),
            fmt_f32(y3)
        );
        self
    }

    pub fn close_path(&mut self) -> &mut Self {
        self.ops.push_str("h\n");
        self
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} {} re",
            fmt_f32(x),
            fmt_f32(y),
            fmt_f32(w),
            fmt_f32(h)
        );
        self
    }

    /// Appends a rounded rectangle path using 4 cubic Bezier corner arcs (`kappa = 0.55228475`).
    pub fn rounded_rect_path(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32) -> &mut Self {
        let r = radius.max(0.0).min(w.abs() * 0.5).min(h.abs() * 0.5);
        if r <= 0.01 {
            return self.rect(x, y, w, h);
        }
        const KAPPA: f32 = 0.552_284_8;
        let k = r * KAPPA;
        let x0 = x;
        let y0 = y;
        let x1 = x + w;
        let y1 = y + h;

        self.move_to(x0 + r, y0)
            .line_to(x1 - r, y0)
            .curve_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r)
            .line_to(x1, y1 - r)
            .curve_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1)
            .line_to(x0 + r, y1)
            .curve_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r)
            .line_to(x0, y0 + r)
            .curve_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0)
            .close_path()
    }

    /// Appends a rounded rectangle whose corners each have their own (possibly
    /// elliptic) radii, given `(horizontal, vertical)` in CSS order: top-left, top-right,
    /// bottom-right, bottom-left. `(x, y)` is the bottom-left corner in PDF space (y up).
    /// The radii should already fit the box.
    pub fn rounded_rect_path_radii(&mut self, x: f32, y: f32, w: f32, h: f32, radii: [(f32, f32); 4]) -> &mut Self {
        let clean = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        let [tl, tr, br, bl] = radii.map(|(rx, ry)| {
            let (rx, ry) = (clean(rx), clean(ry));
            if rx <= 0.01 || ry <= 0.01 { (0.0, 0.0) } else { (rx, ry) }
        });
        if [tl, tr, br, bl].iter().all(|&(rx, _)| rx <= 0.0) {
            return self.rect(x, y, w, h);
        }
        const KAPPA: f32 = 0.552_284_8;
        let (x0, y0, x1, y1) = (x, y, x + w, y + h);
        // Bottom edge (CSS bottom corners), then up the right side, along the top, down the left.
        self.move_to(x0 + bl.0, y0).line_to(x1 - br.0, y0);
        if br.0 > 0.0 {
            self.curve_to(x1 - br.0 + br.0 * KAPPA, y0, x1, y0 + br.1 - br.1 * KAPPA, x1, y0 + br.1);
        }
        self.line_to(x1, y1 - tr.1);
        if tr.0 > 0.0 {
            self.curve_to(x1, y1 - tr.1 + tr.1 * KAPPA, x1 - tr.0 + tr.0 * KAPPA, y1, x1 - tr.0, y1);
        }
        self.line_to(x0 + tl.0, y1);
        if tl.0 > 0.0 {
            self.curve_to(x0 + tl.0 - tl.0 * KAPPA, y1, x0, y1 - tl.1 + tl.1 * KAPPA, x0, y1 - tl.1);
        }
        self.line_to(x0, y0 + bl.1);
        if bl.0 > 0.0 {
            self.curve_to(x0, y0 + bl.1 - bl.1 * KAPPA, x0 + bl.0 - bl.0 * KAPPA, y0, x0 + bl.0, y0);
        }
        self.close_path()
    }

    pub fn fill(&mut self) -> &mut Self {
        self.ops.push_str("f\n");
        self
    }

    pub fn fill_even_odd(&mut self) -> &mut Self {
        self.ops.push_str("f*\n");
        self
    }

    pub fn stroke(&mut self) -> &mut Self {
        self.ops.push_str("S\n");
        self
    }

    pub fn close_and_stroke(&mut self) -> &mut Self {
        self.ops.push_str("s\n");
        self
    }

    pub fn fill_and_stroke(&mut self) -> &mut Self {
        self.ops.push_str("B\n");
        self
    }

    pub fn clip(&mut self) -> &mut Self {
        self.ops.push_str("W n\n");
        self
    }

    pub fn clip_even_odd(&mut self) -> &mut Self {
        self.ops.push_str("W* n\n");
        self
    }

    pub fn end_path(&mut self) -> &mut Self {
        self.ops.push_str("n\n");
        self
    }

    // -- Text Operators --

    pub fn begin_text(&mut self) -> &mut Self {
        self.ops.push_str("BT\n");
        self
    }

    pub fn end_text(&mut self) -> &mut Self {
        self.ops.push_str("ET\n");
        self
    }

    pub fn set_font(&mut self, font: PdfFont, size_pt: f32) -> &mut Self {
        self.used_fonts.insert(font);
        let _ = writeln!(self.ops, "/{} {} Tf", font.resource_name(), fmt_f32(size_pt));
        self
    }

    pub fn move_text(&mut self, tx: f32, ty: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} {} Td", fmt_f32(tx), fmt_f32(ty));
        self
    }

    pub fn set_text_matrix(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) -> &mut Self {
        let _ = writeln!(
            self.ops,
            "{} {} {} {} {} {} Tm",
            fmt_f32(a),
            fmt_f32(b),
            fmt_f32(c),
            fmt_f32(d),
            fmt_f32(e),
            fmt_f32(f)
        );
        self
    }

    pub fn set_char_spacing(&mut self, spacing_pt: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} Tc", fmt_f32(spacing_pt));
        self
    }

    pub fn set_word_spacing(&mut self, spacing_pt: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} Tw", fmt_f32(spacing_pt));
        self
    }

    pub fn set_leading(&mut self, leading_pt: f32) -> &mut Self {
        let _ = writeln!(self.ops, "{} TL", fmt_f32(leading_pt));
        self
    }

    pub fn next_line(&mut self) -> &mut Self {
        self.ops.push_str("T*\n");
        self
    }

    pub fn show_text(&mut self, text: &str) -> &mut Self {
        let escaped = escape_pdf_string(text);
        let _ = writeln!(self.ops, "({escaped}) Tj");
        self
    }

    /// Convenience helper: emits a complete `BT /Font size Tf x y Td (text) Tj ET` block.
    pub fn draw_text(
        &mut self,
        font: PdfFont,
        size_pt: f32,
        x: f32,
        y: f32,
        color: PdfColor,
        text: &str,
    ) -> &mut Self {
        if color.is_transparent() || text.is_empty() {
            return self;
        }
        self.save_state()
            .set_fill_color(color)
            .begin_text()
            .set_font(font, size_pt)
            .move_text(x, y)
            .show_text(text)
            .end_text()
            .restore_state()
    }

    // -- Image XObject Drawing --

    /// Draws a registered image XObject scaled into rectangle `(x, y, width, height)` in PDF points.
    pub fn draw_image(&mut self, image_id: PdfImageId, x: f32, y: f32, width: f32, height: f32) -> &mut Self {
        self.used_images.insert(image_id);
        self.save_state()
            .concat_matrix(width, 0.0, 0.0, height, x, y);
        let _ = writeln!(self.ops, "/Im{} Do", image_id.0);
        self.restore_state()
    }
}

// ============================================================================
// PdfPage, PdfMetadata & PdfDocument
// ============================================================================

/// A single page inside a [`PdfDocument`], sized in PDF points (`1 pt = 1/72 in`).
#[derive(Debug, Clone)]
pub struct PdfPage {
    pub width_pt: f32,
    pub height_pt: f32,
    pub stream: PdfStream,
    pub annotations: Vec<PdfLinkAnnotation>,
}

impl PdfPage {
    pub fn new(width_pt: f32, height_pt: f32) -> Self {
        Self {
            width_pt: width_pt.max(1.0),
            height_pt: height_pt.max(1.0),
            stream: PdfStream::new(),
            annotations: Vec::new(),
        }
    }

    /// Standard A4 portrait page (`595.28 × 841.89 pt`).
    pub fn a4() -> Self {
        Self::new(595.28, 841.89)
    }

    /// Standard US Letter portrait page (`612 × 792 pt`).
    pub fn letter() -> Self {
        Self::new(612.0, 792.0)
    }

    pub fn add_link(&mut self, x: f32, y: f32, width: f32, height: f32, uri: impl Into<String>) {
        self.annotations.push(PdfLinkAnnotation {
            x,
            y,
            width,
            height,
            uri: uri.into(),
        });
    }
}

/// PDF Document Info dictionary metadata (`/Info`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfMetadata {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub creator: String,
    pub producer: String,
}

impl Default for PdfMetadata {
    fn default() -> Self {
        Self {
            title: String::new(),
            author: String::new(),
            subject: String::new(),
            keywords: String::new(),
            creator: "Nirvana Browser Engine".to_string(),
            producer: "nirvana_pdf 0.1.0 (PDF 1.7)".to_string(),
        }
    }
}

/// Sovereign PDF 1.7 Document Builder and Serializer.
#[derive(Debug, Clone)]
pub struct PdfDocument {
    pub pages: Vec<PdfPage>,
    pub images: Vec<PdfImage>,
    pub metadata: PdfMetadata,
    pub encoding: StreamEncoding,
}

impl Default for PdfDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfDocument {
    pub fn new() -> Self {
        Self {
            pages: Vec::new(),
            images: Vec::new(),
            metadata: PdfMetadata::default(),
            encoding: StreamEncoding::Flate,
        }
    }

    pub fn set_encoding(&mut self, encoding: StreamEncoding) -> &mut Self {
        self.encoding = encoding;
        self
    }

    pub fn set_metadata(&mut self, metadata: PdfMetadata) -> &mut Self {
        self.metadata = metadata;
        self
    }

    pub fn add_page(&mut self, page: PdfPage) -> usize {
        let idx = self.pages.len();
        self.pages.push(page);
        idx
    }

    pub fn add_image(&mut self, image: PdfImage) -> PdfImageId {
        let id = PdfImageId(self.images.len());
        self.images.push(image);
        id
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Serializes this document into a complete, valid **PDF 1.7** byte buffer with exact `xref` byte offsets.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(4096);
        // PDF 1.7 header + binary marker comment (4 bytes >= 0x80 per PDF 1.7 §7.5.2)
        out.extend_from_slice(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n");

        // Collect all unique fonts and ExtGStates referenced across all pages.
        let mut all_fonts = BTreeSet::new();
        let mut all_gstates = BTreeSet::new();
        for p in &self.pages {
            all_fonts.extend(p.stream.used_fonts.iter().copied());
            all_gstates.extend(p.stream.used_gstates.iter().copied());
        }

        // Pre-allocate indirect object numbers (1-based):
        // 1: Catalog
        // 2: Pages
        // 3: Info
        let mut next_id = 4u32;

        let mut font_obj_ids: BTreeMap<PdfFont, u32> = BTreeMap::new();
        for font in all_fonts {
            font_obj_ids.insert(font, next_id);
            next_id += 1;
        }

        let mut gstate_obj_ids: BTreeMap<ExtGStateKey, u32> = BTreeMap::new();
        for gs in all_gstates {
            gstate_obj_ids.insert(gs, next_id);
            next_id += 1;
        }

        // Each image takes 1 object (RGB) + optional 1 object (SMask).
        let mut image_obj_ids: Vec<(u32, Option<u32>)> = Vec::with_capacity(self.images.len());
        for img in &self.images {
            let img_id = next_id;
            next_id += 1;
            let smask_id = if img.has_alpha() {
                let sid = next_id;
                next_id += 1;
                Some(sid)
            } else {
                None
            };
            image_obj_ids.push((img_id, smask_id));
        }

        // Each page takes 1 Page object + 1 Content Stream object + N Annotation objects.
        let mut page_layout: Vec<(u32, u32, Vec<u32>)> = Vec::with_capacity(self.pages.len());
        for page in &self.pages {
            let page_id = next_id;
            next_id += 1;
            let content_id = next_id;
            next_id += 1;
            let mut annot_ids = Vec::with_capacity(page.annotations.len());
            for _ in &page.annotations {
                annot_ids.push(next_id);
                next_id += 1;
            }
            page_layout.push((page_id, content_id, annot_ids));
        }

        let total_objects = next_id as usize;
        let mut offsets: Vec<usize> = vec![0; total_objects];

        // Object 1: Catalog
        offsets[1] = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        // Object 2: Pages
        offsets[2] = out.len();
        let mut kids = String::new();
        for (page_id, _, _) in &page_layout {
            let _ = write!(kids, "{page_id} 0 R ");
        }
        let pages_obj = format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {kids}] /Count {} >>\nendobj\n",
            self.pages.len()
        );
        out.extend_from_slice(pages_obj.as_bytes());

        // Object 3: Info
        offsets[3] = out.len();
        let mut info = String::from("3 0 obj\n<<");
        if !self.metadata.title.is_empty() {
            let _ = write!(info, " /Title {}", pdf_text_string(&self.metadata.title));
        }
        if !self.metadata.author.is_empty() {
            let _ = write!(info, " /Author {}", pdf_text_string(&self.metadata.author));
        }
        if !self.metadata.subject.is_empty() {
            let _ = write!(info, " /Subject {}", pdf_text_string(&self.metadata.subject));
        }
        if !self.metadata.keywords.is_empty() {
            let _ = write!(info, " /Keywords ({})", escape_pdf_string(&self.metadata.keywords));
        }
        if !self.metadata.creator.is_empty() {
            let _ = write!(info, " /Creator {}", pdf_text_string(&self.metadata.creator));
        }
        if !self.metadata.producer.is_empty() {
            let _ = write!(info, " /Producer {}", pdf_text_string(&self.metadata.producer));
        }
        info.push_str(" >>\nendobj\n");
        out.extend_from_slice(info.as_bytes());

        // Font objects
        for (&font, &obj_id) in &font_obj_ids {
            offsets[obj_id as usize] = out.len();
            let enc = if font.uses_win_ansi_encoding() {
                " /Encoding /WinAnsiEncoding"
            } else {
                ""
            };
            let s = format!(
                "{obj_id} 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /{}{enc} >>\nendobj\n",
                font.base_font_name()
            );
            out.extend_from_slice(s.as_bytes());
        }

        // ExtGState objects
        for (&gs, &obj_id) in &gstate_obj_ids {
            offsets[obj_id as usize] = out.len();
            let ca = f32::from(gs.fill_alpha) / 255.0;
            let ca_s = f32::from(gs.stroke_alpha) / 255.0;
            let s = format!(
                "{obj_id} 0 obj\n<< /Type /ExtGState /ca {} /CA {} >>\nendobj\n",
                fmt_f32(ca),
                fmt_f32(ca_s)
            );
            out.extend_from_slice(s.as_bytes());
        }

        // Image XObjects + SMasks
        for (idx, img) in self.images.iter().enumerate() {
            let (img_obj_id, smask_obj_id) = image_obj_ids[idx];

            // Write SMask first if present
            if let (Some(sid), Some(alpha)) = (smask_obj_id, &img.alpha_mask) {
                offsets[sid as usize] = out.len();
                let encoded = self.encoding.encode(alpha);
                let filter = self
                    .encoding
                    .pdf_filter_name()
                    .map(|f| format!(" /Filter {f}"))
                    .unwrap_or_default();
                let header = format!(
                    "{sid} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8{filter} /Length {} >>\nstream\n",
                    img.width,
                    img.height,
                    encoded.len()
                );
                out.extend_from_slice(header.as_bytes());
                out.extend_from_slice(&encoded);
                out.extend_from_slice(b"\nendstream\nendobj\n");
            }

            offsets[img_obj_id as usize] = out.len();
            let encoded_rgb = self.encoding.encode(&img.rgb_data);
            let filter = self
                .encoding
                .pdf_filter_name()
                .map(|f| format!(" /Filter {f}"))
                .unwrap_or_default();
            let smask_entry = smask_obj_id
                .map(|sid| format!(" /SMask {sid} 0 R"))
                .unwrap_or_default();
            let header = format!(
                "{img_obj_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8{smask_entry}{filter} /Length {} >>\nstream\n",
                img.width,
                img.height,
                encoded_rgb.len()
            );
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(&encoded_rgb);
            out.extend_from_slice(b"\nendstream\nendobj\n");
        }

        // Pages, Content Streams & Annotations
        for (idx, page) in self.pages.iter().enumerate() {
            let (page_id, content_id, ref annot_ids) = page_layout[idx];

            // Build Resources dict
            let mut res = String::from("<<");
            if !page.stream.used_fonts.is_empty() {
                res.push_str(" /Font <<");
                for &f in &page.stream.used_fonts {
                    let fid = font_obj_ids[&f];
                    let _ = write!(res, " /{} {fid} 0 R", f.resource_name());
                }
                res.push_str(" >>");
            }
            if !page.stream.used_images.is_empty() {
                res.push_str(" /XObject <<");
                for &img_id in &page.stream.used_images {
                    if let Some(&(oid, _)) = image_obj_ids.get(img_id.0) {
                        let _ = write!(res, " /Im{} {oid} 0 R", img_id.0);
                    }
                }
                res.push_str(" >>");
            }
            if !page.stream.used_gstates.is_empty() {
                res.push_str(" /ExtGState <<");
                for &gs in &page.stream.used_gstates {
                    let gid = gstate_obj_ids[&gs];
                    let _ = write!(res, " /{} {gid} 0 R", gs.resource_name());
                }
                res.push_str(" >>");
            }
            res.push_str(" >>");

            let annots_part = if annot_ids.is_empty() {
                String::new()
            } else {
                let mut a = String::from(" /Annots [ ");
                for &aid in annot_ids {
                    let _ = write!(a, "{aid} 0 R ");
                }
                a.push(']');
                a
            };

            offsets[page_id as usize] = out.len();
            let page_obj = format!(
                "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources {res} /Contents {content_id} 0 R{annots_part} >>\nendobj\n",
                fmt_f32(page.width_pt),
                fmt_f32(page.height_pt)
            );
            out.extend_from_slice(page_obj.as_bytes());

            // Content stream
            offsets[content_id as usize] = out.len();
            let encoded_stream = self.encoding.encode(page.stream.as_bytes());
            let filter = self
                .encoding
                .pdf_filter_name()
                .map(|f| format!(" /Filter {f}"))
                .unwrap_or_default();
            let stream_hdr = format!(
                "{content_id} 0 obj\n<<{filter} /Length {} >>\nstream\n",
                encoded_stream.len()
            );
            out.extend_from_slice(stream_hdr.as_bytes());
            out.extend_from_slice(&encoded_stream);
            out.extend_from_slice(b"\nendstream\nendobj\n");

            // Link annotations
            for (a_idx, annot) in page.annotations.iter().enumerate() {
                let aid = annot_ids[a_idx];
                offsets[aid as usize] = out.len();
                let annot_obj = format!(
                    "{aid} 0 obj\n<< /Type /Annot /Subtype /Link /Rect [{} {} {} {}] /Border [0 0 0] /A << /S /URI /URI ({}) >> >>\nendobj\n",
                    fmt_f32(annot.x),
                    fmt_f32(annot.y),
                    fmt_f32(annot.x + annot.width),
                    fmt_f32(annot.y + annot.height),
                    escape_pdf_string(&annot.uri)
                );
                out.extend_from_slice(annot_obj.as_bytes());
            }
        }

        // Cross-reference table (exact 20 bytes per entry per PDF 1.7 §7.5.4)
        let xref_offset = out.len();
        let mut xref = format!("xref\n0 {total_objects}\n0000000000 65535 f \n");
        for &off in &offsets[1..] {
            let _ = writeln!(xref, "{off:010} 00000 n ");
        }
        out.extend_from_slice(xref.as_bytes());

        // Trailer & %%EOF
        let trailer = format!(
            "trailer\n<< /Size {total_objects} /Root 1 0 R /Info 3 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        );
        out.extend_from_slice(trailer.as_bytes());
        out
    }
}

// ============================================================================
// Built-in PDF 1.7 Structural & XRef Verifier
// ============================================================================

/// Summary returned by [`validate_pdf_structure`] after verifying header, xref offsets, and trailer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfValidationReport {
    pub version: String,
    pub object_count: usize,
    pub xref_offset: usize,
    pub verified_objects: usize,
}

/// Validates a serialized PDF byte buffer:
/// 1. Checks `%PDF-1.7` header and `%%EOF` trailer
/// 2. Locates `startxref` and parses the `xref` table
/// 3. Verifies EVERY in-use (`n`) xref byte offset points to the exact `"{id} 0 obj"` header!
pub fn validate_pdf_structure(bytes: &[u8]) -> Result<PdfValidationReport, PdfError> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(PdfError::InvalidPdfStructure(
            "missing %PDF- header".to_string(),
        ));
    }
    let header_end = bytes
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(bytes.len().min(16));
    let version = String::from_utf8_lossy(&bytes[..header_end]).to_string();

    let tail_start = bytes.len().saturating_sub(256);
    let tail = String::from_utf8_lossy(&bytes[tail_start..]);
    if !tail.contains("%%EOF") {
        return Err(PdfError::InvalidPdfStructure(
            "missing %%EOF marker".to_string(),
        ));
    }

    let startxref_pos = tail
        .rfind("startxref")
        .ok_or_else(|| PdfError::InvalidPdfStructure("missing startxref".to_string()))?;
    let after_startxref = &tail[startxref_pos + "startxref".len()..];
    let xref_offset: usize = after_startxref
        .split_ascii_whitespace()
        .next()
        .ok_or_else(|| PdfError::InvalidPdfStructure("missing startxref offset".to_string()))?
        .parse()
        .map_err(|_| PdfError::InvalidPdfStructure("invalid startxref integer".to_string()))?;

    if xref_offset >= bytes.len() || !bytes[xref_offset..].starts_with(b"xref") {
        return Err(PdfError::InvalidPdfStructure(format!(
            "xref table not found at offset {xref_offset}"
        )));
    }

    let xref_text = String::from_utf8_lossy(&bytes[xref_offset..]);
    let mut lines = xref_text.lines();
    let _xref_kw = lines.next();
    let sub_hdr = lines
        .next()
        .ok_or_else(|| PdfError::InvalidPdfStructure("missing xref subsection header".to_string()))?;
    let mut parts = sub_hdr.split_ascii_whitespace();
    let first_id: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| PdfError::InvalidPdfStructure("invalid xref first id".to_string()))?;
    let count: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| PdfError::InvalidPdfStructure("invalid xref count".to_string()))?;

    let mut verified_objects = 0usize;
    for i in 0..count {
        let entry = lines.next().ok_or_else(|| {
            PdfError::InvalidPdfStructure(format!("truncated xref table at entry {i}"))
        })?;
        let cols: Vec<&str> = entry.split_ascii_whitespace().collect();
        if cols.len() < 3 {
            return Err(PdfError::InvalidPdfStructure(format!(
                "malformed xref entry: {entry}"
            )));
        }
        let off: usize = cols[0].parse().map_err(|_| {
            PdfError::InvalidPdfStructure(format!("invalid xref offset in entry {i}"))
        })?;
        if cols[2] == "n" {
            let obj_id = first_id + i;
            let expected_prefix = format!("{obj_id} 0 obj");
            if off >= bytes.len() || !bytes[off..].starts_with(expected_prefix.as_bytes()) {
                return Err(PdfError::InvalidPdfStructure(format!(
                    "xref entry {obj_id} offset {off} does not point to '{expected_prefix}'"
                )));
            }
            verified_objects += 1;
        }
    }

    if !xref_text.contains("trailer") {
        return Err(PdfError::InvalidPdfStructure(
            "missing trailer dictionary".to_string(),
        ));
    }

    Ok(PdfValidationReport {
        version,
        object_count: count,
        xref_offset,
        verified_objects,
    })
}

// ============================================================================
// Formatting & String Escaping Helpers
// ============================================================================

/// Formats an `f32` cleanly for PDF operators (strips trailing zeros, guards against NaN/Inf).
pub(crate) fn fmt_f32(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if (v - v.round()).abs() < 1e-4 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.4}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    }
}

/// Writes a document-info text string (ISO 32000-1 §7.9.2.2): a literal string when
/// every character is WinAnsi, otherwise UTF-16BE with a byte-order mark as a hex
/// string, so titles such as "विकिपीडिया" show correctly instead of as question marks.
pub fn pdf_text_string(s: &str) -> String {
    if s.chars().all(|c| winansi_encodable(c) && !matches!(c, '\n' | '\r' | '\t')) {
        return format!("({})", escape_pdf_string(s));
    }
    let mut out = String::from("<FEFF");
    for unit in s.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
    out
}

/// True when [`escape_pdf_string`] can write `c` exactly (WinAnsi), not as `?`.
pub fn winansi_encodable(c: char) -> bool {
    matches!(c as u32, 0x20..=0x7E | 0xA0..=0xFF)
        || matches!(c, '\n' | '\r' | '\t' | '\u{2013}' | '\u{2014}' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}' | '\u{2022}' | '\u{2026}')
}

/// Escapes a UTF-8 string into a PDF literal string (WinAnsi single-byte mapping + `\(`, `\)`, `\\`).
pub(crate) fn escape_pdf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            // Common typographic Unicode -> WinAnsi octal codes
            '\u{2013}' => out.push_str("\\226"), // en-dash
            '\u{2014}' => out.push_str("\\227"), // em-dash
            '\u{2018}' => out.push_str("\\221"), // left single quote
            '\u{2019}' => out.push_str("\\222"), // right single quote
            '\u{201C}' => out.push_str("\\223"), // left double quote
            '\u{201D}' => out.push_str("\\224"), // right double quote
            '\u{2022}' => out.push_str("\\225"), // bullet
            '\u{2026}' => out.push_str("\\205"), // ellipsis
            '\u{00A0}' => out.push(' '),         // nbsp
            c if (0xA1..=0xFF).contains(&(c as u32)) => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            _ => out.push('?'),
        }
    }
    out
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_strings_use_utf16_for_non_latin_text() {
        assert_eq!(pdf_text_string("Page (1)"), "(Page \\(1\\))");
        assert_eq!(pdf_text_string("नम"), "<FEFF0928092E>");
        assert_eq!(pdf_text_string("😀"), "<FEFFD83DDE00>");
    }

    #[test]
    fn ascii85_and_flate_encoders() {
        let a85 = encode_ascii85(b"\0\0\0\0Hello");
        assert!(a85.starts_with(b"z"));
        assert!(a85.ends_with(b"~>"));

        let repeated = b"Nirvana Browser Engine PDF 1.7 FlateDecode Compression Test! ".repeat(20);
        let compressed = encode_zlib_flate(&repeated);
        assert_eq!(compressed[0], 0x78);
        assert_eq!(compressed[1], 0x9C);
        assert!(
            compressed.len() < repeated.len() / 2,
            "expected LZ77+FixedHuffman compression, got {} vs {} bytes",
            compressed.len(),
            repeated.len()
        );
    }

    #[test]
    fn document_serializes_with_valid_xref_offsets() {
        let mut doc = PdfDocument::new();
        let mut page = PdfPage::a4();
        page.stream.draw_text(
            PdfFont::HelveticaBold,
            18.0,
            72.0,
            750.0,
            PdfColor::BLACK,
            "Hello PDF 1.7 (Nirvana)",
        );
        doc.add_page(page);

        let bytes = doc.to_bytes();
        let report = validate_pdf_structure(&bytes).expect("valid PDF structure");
        assert_eq!(report.version, "%PDF-1.7");
        assert!(report.verified_objects >= 5);
    }
}
