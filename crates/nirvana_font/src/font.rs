//! Font loading, embedded default face, and TrueType metadata inspection.

use crate::rasterizer::GlyphBitmap;
use nirvana_glyph::{Font as InnerFont, FontSettings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Embedded default fallback font bytes: Arimo Regular (SIL OFL 1.1, see assets/ARIMO-OFL.txt),
/// which has the same advance widths as Arial, so pages lay out the same without shipping Arial.
pub static DEFAULT_FONT_BYTES: &[u8] = include_bytes!("../assets/default_font.ttf");

static GLOBAL_DEFAULT_FONT: OnceLock<Font> = OnceLock::new();

const PRINTABLE_ASCII_MASK: u128 = (1u128 << (0x7F - 0x20)) - 1;

/// A shaped run's cache key: the text and whether it was shaped right-to-left.
type ShapeKey = (Box<str>, bool);

/// Parsed faces by (hash, length, collection index) of their sfnt bytes, most recently
/// used last. A face loaded again (the same web font on the next page of a site, the
/// same file under two family names) shares the bytes and every glyph outline built so far.
struct InnerCache {
    entries: Vec<(InnerKey, Shared)>,
    budget_bytes: usize,
}

type InnerKey = (u64, usize, u32);

/// One copy of a face's bytes and its parsed glyph data.
type Shared = (Arc<Vec<u8>>, Arc<InnerFont>);

/// Built outlines can take several times the file's size.
const INNER_CACHE_COST_PER_BYTE: usize = 6;

impl InnerCache {
    const fn new(budget_bytes: usize) -> Self {
        Self { entries: Vec::new(), budget_bytes }
    }

    fn get(&mut self, key: InnerKey) -> Option<Shared> {
        let pos = self.entries.iter().position(|(k, _)| *k == key)?;
        let entry = self.entries.remove(pos);
        let inner = entry.1.clone();
        self.entries.push(entry);
        Some(inner)
    }

    /// Adds a parse (unless another thread added the same one meanwhile) and drops the
    /// least recently used parses past the budget; the newest always stays.
    fn insert(&mut self, key: InnerKey, inner: Shared) -> Shared {
        if let Some(existing) = self.get(key) {
            return existing;
        }
        self.entries.push((key, inner.clone()));
        let cost = |e: &[(InnerKey, Shared)]| e.iter().map(|((_, len, _), _)| len * INNER_CACHE_COST_PER_BYTE).sum::<usize>();
        while self.entries.len() > 1 && cost(&self.entries) > self.budget_bytes {
            self.entries.remove(0);
        }
        inner
    }
}

static INNER_CACHE: Mutex<InnerCache> = Mutex::new(InnerCache::new(24 * 1024 * 1024));

fn inner_key(data: &[u8], collection_index: u32) -> InnerKey {
    use std::hash::Hasher;
    // A word-at-a-time hash: font files are hundreds of KB and these are our own cache
    // keys (the length and index are part of the key too).
    let mut h = nirvana_core::IdHasher::default();
    h.write(data);
    (h.finish(), data.len(), collection_index)
}

fn shared_inner(data: &[u8], settings: FontSettings) -> Result<Shared, &'static str> {
    let key = inner_key(data, settings.collection_index);
    if let Some(shared) = INNER_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(key) {
        return Ok(shared);
    }
    // Parsed outside the lock: faces from different threads parse in parallel. One copy
    // of the bytes serves the outlines, the shaper and the tables.
    let bytes = Arc::new(data.to_vec());
    let inner = Arc::new(InnerFont::from_bytes(bytes.clone(), settings)?);
    Ok(INNER_CACHE.lock().unwrap_or_else(|e| e.into_inner()).insert(key, (bytes, inner)))
}

/// A parsed TrueType/OpenType vector font with raw sfnt bytes for OpenType shaping
/// (`rustybuzz`) and internal rasterized glyph caches.
pub struct Font {
    /// Shared between faces parsed from the same bytes (see [`shared_inner`]).
    inner: Arc<InnerFont>,
    raw_bytes: Arc<Vec<u8>>,
    units_per_em: f32,
    /// Bit `(b - 0x20)` set iff this face defines a glyph for printable ASCII `b`.
    ascii_mask: u128,
    /// Platform line metrics in font units: (ascent, descent as a positive distance, line gap).
    vmetrics: Option<(f32, f32, f32)>,
    /// Default `wght` of a variable font: the weight its glyphs are actually drawn at.
    variable_default_weight: Option<u16>,
    /// Variation axes of a variable font (empty for a static font).
    axes: Vec<Axis>,
    /// Axis values of a named instance of a variable font; empty = default instance.
    /// Glyphs of an instance are outlined by ttf-parser and filled by tiny-skia.
    coords: Vec<([u8; 4], f32)>,
    collection_index: u32,
    /// The face has COLR / CBDT / sbix / SVG colour glyphs.
    has_color: bool,
    pub(crate) glyph_cache: Mutex<HashMap<(char, u16), Arc<GlyphBitmap>>>,
    pub(crate) indexed_glyph_cache: Mutex<HashMap<(u16, u16), Arc<GlyphBitmap>>>,
    /// Printable-ASCII advances and kerning in font units, built on first use.
    ascii_metrics: OnceLock<AsciiMetrics>,
    /// Shaped glyph advances (font units) of text segments already shaped by `rustybuzz`,
    /// keyed by (text, right-to-left). Advances do not depend on the font size, so one
    /// entry serves every size, and re-layout of the same page shapes nothing again.
    shape_cache: Mutex<HashMap<ShapeKey, Arc<[ShapedGlyph]>>>,
    /// The rustybuzz face and shaping plans, built on first shaping and kept: parsing the
    /// face and compiling a plan cost far more than shaping a short run (about 8x for
    /// accented Latin, 30x for Devanagari). `None` when rustybuzz cannot read the face.
    shaper: OnceLock<Option<Shaper>>,
    /// Whether each BMP character has a glyph, filled in as asked (see [`Font::has_glyph`]).
    coverage: OnceLock<Box<[AtomicU32]>>,
    /// Pairs of printable ASCII characters that start a default-on GSUB ligature
    /// (`liga`, `rlig`, `clig`): `pairs[a][b]` bit set when `a` followed by `b` may ligate.
    /// `None` when no ligature starts with two ASCII characters. Icon fonts (Material Icons,
    /// Material Symbols) draw each icon as the ligature of its name, so runs that may ligate
    /// must be shaped, not drawn glyph by glyph.
    ascii_ligatures: OnceLock<Option<Box<[u128; 95]>>>,
}

/// 65,536 characters at two bits each.
const BMP_COVERAGE_WORDS: usize = 65_536 * 2 / 32;

type RbFace<'a> = rustybuzz::Face<'a>;

self_cell::self_cell!(
    /// A rustybuzz face (at the font's variation coordinates) over the bytes it borrows.
    struct ShapingFace {
        owner: Arc<Vec<u8>>,
        #[covariant]
        dependent: RbFace,
    }
);

/// A shaping plan and the (direction, script) it was compiled for.
type KeptPlan = (rustybuzz::Direction, Option<rustybuzz::Script>, Arc<rustybuzz::ShapePlan>);

/// Shaping state kept per face: the parsed face, and one plan per (direction, script).
struct Shaper {
    face: ShapingFace,
    plans: Mutex<Vec<KeptPlan>>,
}

/// One glyph out of `rustybuzz`, in font units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedGlyph {
    pub glyph_id: u16,
    pub x_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
}

/// Printable-ASCII advance widths and pair kerning of one face, in font units.
struct AsciiMetrics {
    advance: [f32; 95],
    /// `kern[(left - 0x20) * 95 + (right - 0x20)]`; `None` when the face has no ASCII kerning.
    kern: Option<Box<[f32]>>,
}

/// Entries kept per face before the shaping cache starts over (bounded memory).
const SHAPE_CACHE_LIMIT: usize = 16_384;

impl Font {
    /// Parses a font from raw TTF, OTF, or TTC (`ttcf`) byte slices (face index 0 for collections).
    pub fn from_bytes(data: &[u8]) -> Result<Self, &'static str> {
        Self::from_bytes_index(data, 0)
    }

    /// The sfnt bytes this font was parsed from and its index in a collection.
    pub fn sfnt_data(&self) -> (&Arc<Vec<u8>>, u32) {
        (&self.raw_bytes, self.collection_index)
    }

    /// Parses a font face at `collection_index` from TTF/OTF/TTC bytes.
    pub fn from_bytes_index(data: &[u8], collection_index: u32) -> Result<Self, &'static str> {
        let settings = FontSettings {
            collection_index,
            ..FontSettings::default()
        };
        if !name_table_is_sound(data, collection_index) {
            return Err("malformed font name table");
        }
        let (raw_bytes, inner) = shared_inner(data, settings)?;
        let axes: Vec<Axis> = ttf_parser::Face::parse(data, collection_index)
            .map(|f| {
                f.variation_axes()
                    .into_iter()
                    .map(|a| Axis { tag: a.tag.to_bytes(), min: a.min_value, default: a.def_value, max: a.max_value })
                    .collect()
            })
            .unwrap_or_default();
        let has_color = ttf_parser::Face::parse(data, collection_index).is_ok_and(|f| crate::color::has_color_tables(&f));
        let variable_default_weight = axes
            .iter()
            .find(|a| &a.tag == b"wght")
            .map(|a| a.default.round().clamp(1.0, 1000.0) as u16);
        let units_per_em = rustybuzz::Face::from_slice(data, collection_index)
            .map(|f| f.units_per_em() as f32)
            .filter(|&u| u > 0.0)
            .unwrap_or(1000.0);
        let mut ascii_mask = 0u128;
        for b in 0x20u8..=0x7E {
            if inner.lookup_glyph_index(b as char) > 0 {
                ascii_mask |= 1u128 << (b - 0x20);
            }
        }
        let vmetrics = platform_vertical_metrics(data);
        Ok(Self {
            inner,
            raw_bytes,
            units_per_em,
            ascii_mask,
            vmetrics,
            variable_default_weight,
            axes,
            coords: Vec::new(),
            collection_index,
            has_color,
            glyph_cache: Mutex::new(HashMap::with_capacity(512)),
            indexed_glyph_cache: Mutex::new(HashMap::with_capacity(512)),
            ascii_metrics: OnceLock::new(),
            shape_cache: Mutex::new(HashMap::new()),
            shaper: OnceLock::new(),
            coverage: OnceLock::new(),
            ascii_ligatures: OnceLock::new(),
        })
    }

    /// Returns a shared reference to the embedded global default font.
    pub fn default_font() -> &'static Font {
        GLOBAL_DEFAULT_FONT.get_or_init(|| {
            Font::from_bytes(DEFAULT_FONT_BYTES)
                .expect("Failed to parse embedded default font bytes")
        })
    }

    /// Checks if a glyph exists in the font for the given character.
    pub fn has_glyph(&self, c: char) -> bool {
        // Basic Multilingual Plane characters are looked up once per face and remembered
        // (two bits each: not asked yet / drawn / not drawn). Font fallback asks this for
        // every character of every non-ASCII run, often of several faces in turn.
        let Ok(i) = u16::try_from(u32::from(c)) else {
            return self.inner.lookup_glyph_index(c) > 0;
        };
        let words = self.coverage.get_or_init(|| (0..BMP_COVERAGE_WORDS).map(|_| AtomicU32::new(0)).collect());
        let (word, shift) = (&words[usize::from(i >> 4)], u32::from(i & 15) * 2);
        match (word.load(Ordering::Relaxed) >> shift) & 3 {
            1 => true,
            2 => false,
            _ => {
                let has = self.inner.lookup_glyph_index(c) > 0;
                word.fetch_or(if has { 1 } else { 2 } << shift, Ordering::Relaxed);
                has
            }
        }
    }

    /// Returns `true` when every printable ASCII byte in `text` has a non-`.notdef` glyph.
    #[inline]
    pub fn covers_plain_ascii(&self, text: &str) -> bool {
        if self.ascii_mask == PRINTABLE_ASCII_MASK {
            return true;
        }
        text.bytes()
            .all(|b| (0x20..0x7F).contains(&b) && (self.ascii_mask & (1u128 << (b - 0x20))) != 0)
    }

    /// Whether shaping `text` with this face may form a ligature from two ASCII characters,
    /// so the glyph-by-glyph ASCII fast paths would draw it wrong (an icon font's `home`
    /// drawn as four letters instead of the house icon).
    pub fn ligates_ascii(&self, text: &str) -> bool {
        let Some(pairs) = self.ascii_ligatures.get_or_init(|| ascii_ligature_pairs(&self.raw_bytes, self.collection_index))
        else {
            return false;
        };
        text.as_bytes().windows(2).any(|w| {
            let (a, b) = (w[0].wrapping_sub(0x20), w[1].wrapping_sub(0x20));
            a < 95 && b < 95 && pairs[usize::from(a)] & (1u128 << b) != 0
        })
    }

    /// Returns the raw TTF/OTF bytes backing this face (used by `rustybuzz` shaping).
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw_bytes
    }

    /// Returns the font's design units per em (`head.unitsPerEm`).
    pub fn units_per_em(&self) -> f32 {
        self.units_per_em
    }

    /// Line metrics in px (ascent, descent as a negative offset, line gap), read the way
    /// Chrome reads them on this platform; `None` when the font has no usable tables.
    pub fn platform_line_metrics(&self, font_size_px: f32) -> Option<(f32, f32, f32)> {
        let (a, d, g) = self.vmetrics?;
        let scale = font_size_px / self.units_per_em;
        Some((a * scale, -d * scale, g * scale))
    }

    /// Variation axes of a variable font.
    pub fn axes(&self) -> &[Axis] {
        &self.axes
    }

    /// Axis values this face is drawn at (empty for the default instance).
    pub fn coords(&self) -> &[([u8; 4], f32)] {
        &self.coords
    }

    /// True when the face has colour glyph tables (emoji fonts).
    pub fn has_color(&self) -> bool {
        self.has_color
    }

    /// True for a non-default instance of a variable font.
    pub fn is_instance(&self) -> bool {
        !self.coords.is_empty()
    }

    /// A copy of this variable font drawn at `coords` (each clamped to its axis range).
    pub fn instance(&self, coords: &[([u8; 4], f32)]) -> Option<Font> {
        let mut f = Font::from_bytes_index(&self.raw_bytes, self.collection_index).ok()?;
        f.coords = coords
            .iter()
            .filter_map(|(tag, v)| {
                let a = self.axes.iter().find(|a| &a.tag == tag)?;
                Some((*tag, v.clamp(a.min, a.max)))
            })
            .filter(|(tag, v)| self.axes.iter().any(|a| &a.tag == tag && (a.default - v).abs() > 0.01))
            .collect();
        // Only the ASCII fast path's table metrics would ignore the coordinates.
        f.ascii_mask = 0;
        Some(f)
    }

    /// A ttf-parser face of these bytes with this instance's coordinates applied.
    pub fn varied_face(&self) -> Option<ttf_parser::Face<'_>> {
        let mut face = ttf_parser::Face::parse(&self.raw_bytes, self.collection_index).ok()?;
        for (tag, v) in &self.coords {
            face.set_variation(ttf_parser::Tag::from_bytes(tag), *v);
        }
        Some(face)
    }

    /// For a variable font, the default `wght` axis value (the weight it renders at).
    pub fn variable_default_weight(&self) -> Option<u16> {
        self.variable_default_weight
    }

    /// The face's glyph outlines and metrics (outlines are built on first use).
    pub fn inner(&self) -> &InnerFont {
        &self.inner
    }

    /// Index of this face inside its font collection (0 for a plain TTF/OTF).
    pub fn collection_index(&self) -> u32 {
        self.collection_index
    }

    fn ascii_metrics(&self) -> &AsciiMetrics {
        self.ascii_metrics.get_or_init(|| {
            let upem = self.inner.units_per_em();
            let mut advance = [0f32; 95];
            for (i, a) in advance.iter_mut().enumerate() {
                *a = self.inner.advance_width((0x20 + i as u8) as char, upem);
            }
            let mut kern = vec![0f32; 95 * 95];
            let mut any = false;
            for l in 0..95u8 {
                for r in 0..95u8 {
                    if let Some(k) = self.inner.horizontal_kern((0x20 + l) as char, (0x20 + r) as char, upem) {
                        kern[l as usize * 95 + r as usize] = k;
                        any = any || k != 0.0;
                    }
                }
            }
            AsciiMetrics { advance, kern: any.then(|| kern.into_boxed_slice()) }
        })
    }

    /// Width in px of printable-ASCII `text` as the glyph metrics give it (advance plus pair
    /// kerning), from tables built once per face instead of per character. Bytes outside
    /// printable ASCII fall back to the glyph metrics. Same arithmetic: `units * (px / upem)`.
    pub fn ascii_run_width(&self, text: &str, px: f32) -> f32 {
        let scale = self.inner.scale_factor(px);
        let m = self.ascii_metrics();
        let mut width = 0.0f32;
        let mut prev: Option<u8> = None;
        for ch in text.chars() {
            let b = if (' '..='~').contains(&ch) { Some(ch as u8 - 0x20) } else { None };
            if let (Some(p), Some(c)) = (prev, b)
                && let Some(k) = &m.kern {
                    let kv = k[p as usize * 95 + c as usize];
                    if kv != 0.0 {
                        width += kv * scale;
                    }
                }
            match b {
                Some(c) => width += m.advance[c as usize] * scale,
                None => width += self.inner.advance_width(ch, px),
            }
            prev = b;
        }
        width
    }

    fn new_shaper(&self) -> Option<Shaper> {
        let (index, coords) = (self.collection_index, &self.coords);
        let face = ShapingFace::try_new(self.raw_bytes.clone(), |bytes| {
            let mut face = rustybuzz::Face::from_slice(bytes, index).ok_or(())?;
            if !coords.is_empty() {
                let vars: Vec<rustybuzz::Variation> = coords
                    .iter()
                    .map(|(t, v)| rustybuzz::Variation { tag: rustybuzz::ttf_parser::Tag::from_bytes(t), value: *v })
                    .collect();
                face.set_variations(&vars);
            }
            Ok::<_, ()>(face)
        })
        .ok()?;
        Some(Shaper { face, plans: Mutex::new(Vec::new()) })
    }

    /// Glyphs (font units) of `text` shaped by `rustybuzz` with this face's collection
    /// index and variation coordinates; cached per (text, direction).
    pub fn shaped_glyphs(&self, text: &str, rtl: bool) -> Option<Arc<[ShapedGlyph]>> {
        let key = (Box::<str>::from(text), rtl);
        if let Ok(cache) = self.shape_cache.lock()
            && let Some(hit) = cache.get(&key)
        {
            return Some(hit.clone());
        }
        let shaper = self.shaper.get_or_init(|| self.new_shaper()).as_ref()?;
        let face = shaper.face.borrow_dependent();
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
        // The properties `rustybuzz::shape` would plan for; a run of only common characters
        // (punctuation, digits) has no script.
        buf.guess_segment_properties();
        let (direction, script) = (buf.direction(), Some(buf.script()).filter(|&s| s != rustybuzz::script::UNKNOWN));
        let plan = {
            let mut plans = shaper.plans.lock().unwrap_or_else(|e| e.into_inner());
            match plans.iter().find(|(d, s, _)| *d == direction && *s == script) {
                Some((_, _, plan)) => plan.clone(),
                None => {
                    let plan = Arc::new(rustybuzz::ShapePlan::new(face, direction, script, None, &[]));
                    plans.push((direction, script, plan.clone()));
                    plan
                }
            }
        };
        let out = rustybuzz::shape_with_plan(face, &plan, buf);
        let advances: Arc<[ShapedGlyph]> = out
            .glyph_infos()
            .iter()
            .zip(out.glyph_positions())
            .map(|(i, p)| ShapedGlyph {
                glyph_id: i.glyph_id as u16,
                x_advance: p.x_advance,
                x_offset: p.x_offset,
                y_offset: p.y_offset,
            })
            .collect();
        if let Ok(mut cache) = self.shape_cache.lock() {
            if cache.len() >= SHAPE_CACHE_LIMIT {
                cache.clear();
            }
            cache.insert(key, advances.clone());
        }
        Some(advances)
    }
}

/// Descriptive metadata read from an sfnt `name`/`OS/2`/`head` table trio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceInfo {
    /// Typographic family name as declared by the font itself.
    pub family: String,
    /// CSS weight class (100-900) from `OS/2.usWeightClass`.
    pub weight: u16,
    /// Whether the face declares italic/oblique styling.
    pub italic: bool,
}

fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
        *b.get(at + 2)?,
        *b.get(at + 3)?,
    ]))
}

fn table_offset(b: &[u8], tag: &[u8; 4]) -> Option<usize> {
    let sfnt_off = match be_u32(b, 0)? {
        0x7474_6366 => {
            // TTC ("ttcf"): offset table starts at byte 12 (count at 8).
            let num_fonts = be_u32(b, 8)?;
            if num_fonts == 0 {
                return None;
            }
            be_u32(b, 12)? as usize
        }
        0x0001_0000 | 0x4F54_544F | 0x7472_7565 => 0,
        _ => return None,
    };
    if !matches!(be_u32(b, sfnt_off)?, 0x0001_0000 | 0x4F54_544F | 0x7472_7565) {
        return None;
    }
    let num_tables = be_u16(b, sfnt_off + 4)? as usize;
    for i in 0..num_tables.min(64) {
        let record = sfnt_off + 12 + i * 16;
        if b.get(record..record + 4)? == tag {
            return Some(be_u32(b, record + 8)? as usize);
        }
    }
    None
}

/// Reads the family/weight/style metadata declared by an sfnt file.
///
/// Returns `None` for anything that is not a parseable TTF/OTF with a usable `name` table.
pub fn read_face_info(bytes: &[u8]) -> Option<FaceInfo> {
    let name_table = table_offset(bytes, b"name")?;
    let count = be_u16(bytes, name_table + 2)? as usize;
    let string_base = name_table.checked_add(be_u16(bytes, name_table + 4)? as usize)?;

    let mut best: Option<(u8, String)> = None;
    for i in 0..count.min(256) {
        let rec = name_table.checked_add(6 + i * 12)?;
        let platform = be_u16(bytes, rec)?;
        let name_id = be_u16(bytes, rec + 6)?;
        let length = be_u16(bytes, rec + 8)? as usize;
        let offset = be_u16(bytes, rec + 10)? as usize;
        if !matches!(name_id, 16 | 1) {
            continue;
        }
        let start = string_base.checked_add(offset)?;
        let raw = bytes.get(start..start.checked_add(length)?)?;
        let decoded = match platform {
            3 | 0 => {
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                String::from_utf16_lossy(&units)
            }
            1 => raw.iter().map(|&c| c as char).collect(),
            _ => continue,
        };
        let rank = match name_id {
            16 => 0u8,
            1 => 1u8,
            _ => 2u8,
        };
        if decoded.trim().is_empty() {
            continue;
        }
        if best.as_ref().is_none_or(|(existing, _)| rank < *existing) {
            best = Some((rank, decoded.trim().to_string()));
        }
    }
    let (_, family) = best?;

    let weight = table_offset(bytes, b"OS/2")
        .and_then(|os2| be_u16(bytes, os2 + 4))
        .filter(|w| (1..=1000).contains(w))
        .unwrap_or(400);
    let italic = table_offset(bytes, b"head")
        .and_then(|head| be_u16(bytes, head + 44))
        .map(|flags| flags & 0x02 != 0)
        .unwrap_or(false);

    Some(FaceInfo {
        family,
        weight,
        italic,
    })
}

fn be_i16(b: &[u8], at: usize) -> Option<i16> {
    be_u16(b, at).map(|v| v as i16)
}

/// Picks the vertical metrics Chrome uses for this font on the current platform.
///
/// Windows (DirectWrite): `OS/2` typo metrics when `USE_TYPO_METRICS` is set, otherwise
/// `usWinAscent`/`usWinDescent`, with any extra `hhea` spacing as the line gap.
/// Elsewhere (FreeType, as on Android and Linux): the `hhea` ascender, descender and gap.
fn platform_vertical_metrics(b: &[u8]) -> Option<(f32, f32, f32)> {
    let hhea = table_offset(b, b"hhea").and_then(|h| {
        Some((
            be_i16(b, h + 4)? as f32,
            -(be_i16(b, h + 6)? as f32),
            be_i16(b, h + 8)?.max(0) as f32,
        ))
    });
    let os2 = table_offset(b, b"OS/2").and_then(|o| {
        Some((
            be_u16(b, o + 62)?,
            be_i16(b, o + 68)? as f32,
            -(be_i16(b, o + 70)? as f32),
            be_i16(b, o + 72)?.max(0) as f32,
            be_u16(b, o + 74)? as f32,
            be_u16(b, o + 76)? as f32,
        ))
    });
    if cfg!(windows)
        && let Some((fs_selection, ta, td, tg, wa, wd)) = os2
    {
        if fs_selection & (1 << 7) != 0 && ta > 0.0 {
            return Some((ta, td, tg));
        }
        if wa + wd > 0.0 {
            let gap = hhea
                .map(|(ha, hd, hg)| ((ha + hd + hg) - (wa + wd)).max(0.0))
                .unwrap_or(0.0);
            return Some((wa, wd, gap));
        }
    }
    match hhea {
        Some((a, d, g)) if a + d > 0.0 => Some((a, d, g)),
        _ => os2.map(|(_, ta, td, tg, _, _)| (ta, td, tg)).filter(|m| m.0 + m.1 > 0.0),
    }
}

/// One variation axis of a variable font (`fvar`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axis {
    pub tag: [u8; 4],
    pub min: f32,
    pub default: f32,
    pub max: f32,
}

/// Whether the face's first Unicode full-name record (name id 4) is valid UTF-16: an
/// odd-length record or an unpaired surrogate marks a broken or hostile file (fontdue,
/// which parsed faces before `nirvana_glyph`, crashed on both), so such a font is refused.
/// Found by `cargo fuzz` (`fuzz/fuzz_targets/font_parse.rs`).
fn name_table_is_sound(data: &[u8], collection_index: u32) -> bool {
    let Ok(face) = ttf_parser::Face::parse(data, collection_index) else {
        return true; // the face parser refuses it anyway, before names matter
    };
    let Some(name) = face.names().into_iter().find(|n| n.name_id == 4 && n.is_unicode()) else {
        return true;
    };
    let b = name.name;
    if b.len() % 2 != 0 {
        return false;
    }
    let units = b.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c));
    char::decode_utf16(units).all(|r| r.is_ok())
}

/// Reads the face's default-on ligature lookups (`liga`, `rlig`, `clig`) and records every
/// pair of printable ASCII characters a ligature starts with (see `Font::ligates_ascii`).
fn ascii_ligature_pairs(bytes: &[u8], index: u32) -> Option<Box<[u128; 95]>> {
    use ttf_parser::gsub::SubstitutionSubtable;
    let face = ttf_parser::Face::parse(bytes, index).ok()?;
    let gsub = face.tables().gsub?;
    let wanted = [b"liga", b"rlig", b"clig"].map(ttf_parser::Tag::from_bytes);
    let mut lookups: Vec<u16> = Vec::new();
    for feature in gsub.features {
        if wanted.contains(&feature.tag) {
            lookups.extend(feature.lookup_indices);
        }
    }
    if lookups.is_empty() {
        return None;
    }
    // Glyph of each printable ASCII character (0 = none), and back.
    let glyphs: Vec<u16> = (0x20u8..0x7F).map(|b| face.glyph_index(char::from(b)).map_or(0, |g| g.0)).collect();
    // Every character drawn by glyph `g` (Material Symbols draws `O` and `o` with one glyph).
    let chars_of = |g: u16| {
        glyphs.iter().enumerate().filter(|&(_, &x)| x == g && g != 0).fold(0u128, |m, (i, _)| m | 1u128 << i)
    };
    let mut pairs = Box::new([0u128; 95]);
    let mut any = false;
    lookups.sort_unstable();
    lookups.dedup();
    for li in lookups {
        let Some(lookup) = gsub.lookups.get(li) else { continue };
        for sub in lookup.subtables.into_iter::<SubstitutionSubtable>() {
            let SubstitutionSubtable::Ligature(lig) = sub else { continue };
            for (a, &ga) in glyphs.iter().enumerate() {
                if ga == 0 {
                    continue;
                }
                let Some(set_index) = lig.coverage.get(ttf_parser::GlyphId(ga)) else { continue };
                let Some(set) = lig.ligature_sets.get(set_index) else { continue };
                for l in set {
                    let next = l.components.get(0).map_or(0, |g| chars_of(g.0));
                    pairs[a] |= next;
                    any |= next != 0;
                }
            }
        }
    }
    any.then_some(pairs)
}

#[cfg(test)]
mod shared_parse_tests {
    use super::*;

    const FACE: &[u8] = include_bytes!("../assets/default_font.ttf");

    fn parse() -> Shared {
        let bytes = Arc::new(FACE.to_vec());
        let inner = Arc::new(InnerFont::from_bytes(bytes.clone(), FontSettings::default()).expect("face"));
        (bytes, inner)
    }

    #[test]
    fn same_bytes_share_one_parse() {
        let mut cache = InnerCache::new(64 * 1024 * 1024);
        let key = inner_key(FACE, 0);
        let first = cache.insert(key, parse());
        let again = cache.get(key).expect("cached");
        assert!(Arc::ptr_eq(&first.1, &again.1) && Arc::ptr_eq(&first.0, &again.0));
        // A second parse of the same bytes added later keeps the first.
        let kept = cache.insert(key, parse());
        assert!(Arc::ptr_eq(&first.1, &kept.1));
    }

    #[test]
    fn other_bytes_and_indices_are_separate_entries() {
        let mut changed = FACE.to_vec();
        changed.push(0);
        assert_ne!(inner_key(FACE, 0), inner_key(&changed, 0));
        assert_ne!(inner_key(FACE, 0), inner_key(FACE, 1));
    }

    #[test]
    fn least_recently_used_parse_goes_past_the_budget() {
        // Room for two parses of FACE.
        let mut cache = InnerCache::new(FACE.len() * INNER_CACHE_COST_PER_BYTE * 2);
        let (a, b, c) = ((1, FACE.len(), 0), (2, FACE.len(), 0), (3, FACE.len(), 0));
        cache.insert(a, parse());
        cache.insert(b, parse());
        cache.get(a);
        cache.insert(c, parse());
        assert!(cache.get(b).is_none());
        assert!(cache.get(a).is_some() && cache.get(c).is_some());
    }

    #[test]
    fn faces_from_the_same_bytes_work() {
        let a = Font::from_bytes(FACE).expect("face");
        let b = Font::from_bytes(FACE).expect("face");
        assert!(a.has_glyph('A') && b.has_glyph('A'));
        assert_eq!(a.inner().units_per_em(), b.inner().units_per_em());
    }
}
