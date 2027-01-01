//! Font family registry, CSS family matching, fallback chains, and font search dirs.

use crate::font::{FaceInfo, Font, read_face_info};
use std::sync::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// A single loaded font face with the CSS-visible attributes it satisfies.
pub struct FontFace {
    /// Family name exactly as declared by the font metadata.
    pub family: String,
    /// CSS weight class for this face.
    pub weight: u16,
    /// Whether this face is italic/oblique.
    pub italic: bool,
    /// Parsed font.
    pub font: Font,
    /// Path this face was loaded from, `None` for the embedded default.
    pub path: Option<PathBuf>,
}

impl PartialEq for FontFace {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl std::fmt::Debug for FontFace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontFace")
            .field("family", &self.family)
            .field("weight", &self.weight)
            .field("italic", &self.italic)
            .finish()
    }
}

/// A face chosen for one CSS `font-family` list plus the synthetic styling that
/// must be applied because no matching real face existed.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFont {
    /// Chosen face.
    pub face: Arc<FontFace>,
    /// True when bold must be synthesized (no bold face available).
    pub synthetic_bold: bool,
    /// True when italic must be synthesized by shearing (no italic face available).
    pub synthetic_italic: bool,
    /// The families listed after the chosen one in `font-family`, tried in order for a
    /// character the chosen face lacks, before the system fallback chain (CSS Fonts 4
    /// §5.1). `None` when nothing follows.
    pub later: Option<Arc<LaterFamilies>>,
    /// The family asked for first is a web font still in its block period (see
    /// `begin_font_block`): the text is laid out with this fallback face but not drawn,
    /// so an icon font's `home` does not flash up as a word before the icon arrives.
    pub hidden: bool,
}

/// The rest of a `font-family` list and the style it was asked in (see `ResolvedFont::later`).
#[derive(Debug, PartialEq)]
pub struct LaterFamilies {
    /// Family names as written, generic families included.
    pub families: Vec<String>,
    /// Requested weight.
    pub weight: u16,
    /// Requested italic.
    pub italic: bool,
}

impl ResolvedFont {
    /// Weight the chosen face should be drawn at.
    pub fn effective_weight(&self) -> u16 {
        if self.synthetic_bold {
            700
        } else {
            self.face.weight
        }
    }
}

/// What a font file declares about itself, read without parsing its glyphs.
#[derive(Debug, Clone)]
struct FaceMeta {
    family: String,
    weight: u16,
    italic: bool,
    path: PathBuf,
}

#[derive(Debug, Clone)]
struct Candidate {
    family: String,
    weight: u16,
    italic: bool,
    path: PathBuf,
}

/// Registry of locally available font faces plus the implicit fallback chain.
pub struct FontRegistry {
    index: HashMap<String, Vec<Candidate>>,
    /// Parsed faces registered at runtime (`@font-face`), by normalized family.
    loaded: Mutex<HashMap<String, Vec<Arc<FontFace>>>>,
    /// Per-family face metadata of installed fonts (`None` = family not installed).
    meta: Mutex<HashMap<String, Option<Vec<FaceMeta>>>>,
    /// Installed faces parsed so far, by file. Parsing is lazy: a face is parsed only
    /// when chosen, since parsing builds every glyph outline.
    parsed: Mutex<HashMap<PathBuf, Arc<FontFace>>>,
    fallback: Vec<Arc<FontFace>>,
    /// Implicit fallback families not parsed yet, in chain order. Only the first one
    /// that is installed is parsed up front (it draws Latin text); the others are parsed
    /// the first time a character none of the loaded faces draws turns up, since each
    /// parse builds every glyph outline of the face.
    implicit_pending: std::collections::VecDeque<String>,
    /// How many implicit faces lead the fallback chain.
    implicit_loaded: usize,
    /// Named instances of variable fonts made on demand, by (face pointer, weight).
    instances: Mutex<HashMap<(usize, u16), Arc<FontFace>>>,
    /// Bold or italic faces of fallback families, by (regular face pointer, weight, italic).
    styled: Mutex<HashMap<(usize, u16, bool), Arc<FontFace>>>,
    /// Bit per [`SCRIPT_FALLBACKS`] entry whose font has been looked up already.
    scripts_tried: u32,
    /// BMP characters already run through [`FontRegistry::ensure_script_fallbacks`]. The
    /// fallback chain only grows and `scripts_tried` only gains bits, so a character seen
    /// once has nothing left to load: its later occurrences skip the per-script scan.
    fallbacks_done: Box<[u64; 1024]>,
    default: OnceLock<Arc<FontFace>>,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x2FFF | 0x3000..=0x30FF | 0x3100..=0x31FF | 0x3200..=0x9FFF
        | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF)
}
fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}
fn is_hebrew(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}
fn is_devanagari(c: char) -> bool {
    matches!(c as u32, 0x0900..=0x097F | 0xA8E0..=0xA8FF)
}
fn is_bengali(c: char) -> bool {
    matches!(c as u32, 0x0980..=0x09FF)
}
fn is_gurmukhi(c: char) -> bool {
    matches!(c as u32, 0x0A00..=0x0A7F)
}
fn is_gujarati(c: char) -> bool {
    matches!(c as u32, 0x0A80..=0x0AFF)
}
fn is_tamil(c: char) -> bool {
    matches!(c as u32, 0x0B80..=0x0BFF)
}
fn is_telugu(c: char) -> bool {
    matches!(c as u32, 0x0C00..=0x0C7F)
}
fn is_kannada(c: char) -> bool {
    matches!(c as u32, 0x0C80..=0x0CFF)
}
fn is_malayalam(c: char) -> bool {
    matches!(c as u32, 0x0D00..=0x0D7F)
}
fn is_thai(c: char) -> bool {
    matches!(c as u32, 0x0E00..=0x0E7F)
}

/// Script-specific fallback fonts, loaded only once a page shows that script: large
/// faces such as CJK collections cost hundreds of milliseconds and many megabytes to parse.
fn is_emoji(c: char) -> bool {
    crate::run::is_emoji_presentation(c) || c == '\u{FE0F}'
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7AF | 0xD7B0..=0xD7FF)
}

type ScriptFallbackEntry = (fn(char) -> bool, &'static [&'static str]);

const SCRIPT_FALLBACKS: &[ScriptFallbackEntry] = &[
    (is_emoji, &["noto color emoji", "segoe ui emoji", "apple color emoji", "twemoji mozilla", "emojione color"]),
    (is_hangul, &["noto sans cjk kr", "noto sans kr", "malgun gothic", "apple sd gothic neo", "nanum gothic", "noto sans cjk"]),
    (is_cjk, &["noto sans cjk", "noto sans cjk sc", "noto sans sc", "source han sans", "microsoft yahei", "yu gothic", "malgun gothic", "ms gothic", "simsun", "pingfang sc", "hiragino sans", "droid sans fallback"]),
    (is_arabic, &["noto naskh arabic", "noto sans arabic", "segoe ui", "arial", "tahoma"]),
    (is_hebrew, &["noto sans hebrew", "segoe ui", "arial"]),
    (is_devanagari, &["noto sans devanagari", "nirmala ui", "mangal"]),
    (is_bengali, &["noto sans bengali", "nirmala ui", "vrinda"]),
    (is_gurmukhi, &["noto sans gurmukhi", "nirmala ui", "raavi"]),
    (is_gujarati, &["noto sans gujarati", "nirmala ui", "shruti"]),
    (is_tamil, &["noto sans tamil", "nirmala ui", "latha"]),
    (is_telugu, &["noto sans telugu", "nirmala ui", "gautami"]),
    (is_kannada, &["noto sans kannada", "nirmala ui", "tunga"]),
    (is_malayalam, &["noto sans malayalam", "nirmala ui", "kartika"]),
    (is_thai, &["noto sans thai", "leelawadee ui", "tahoma"]),
];

/// Normalizes a family or file stem for matching: lowercase, alphanumerics only.
pub fn normalize_family(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

const STYLE_SUFFIXES: &[&str] = &[
    "extrabold", "ultrabold", "semibold", "demibold", "extrablack", "ultralight",
    "extralight", "thin", "hairline", "light", "book", "medium", "bold", "black", "heavy",
    "italic", "oblique", "regular", "normal", "roman", "condensed", "narrow", "expanded",
    "bd", "bi", "it", "rg", "mt", "variable", "vf",
];

fn style_tokens(stem: &str) -> (String, u16, bool) {
    let lower = stem.to_ascii_lowercase();
    let mut family_part = lower.clone();
    let mut weight = 400u16;
    let mut italic = false;
    for _ in 0..3 {
        let mut changed = false;
        for suffix in STYLE_SUFFIXES {
            if let Some(rest) = family_part.strip_suffix(suffix)
                && !rest.is_empty()
            {
                family_part = rest.to_string();
                changed = true;
                let mapped = match *suffix {
                    "bold" | "bd" => Some(700),
                    "semibold" | "demibold" => Some(600),
                    "extrabold" | "ultrabold" => Some(800),
                    "black" | "heavy" | "extrablack" => Some(900),
                    "light" | "book" => Some(300),
                    "extralight" | "ultralight" | "thin" | "hairline" => Some(200),
                    "italic" | "oblique" | "bi" | "it" => {
                        italic = true;
                        None
                    }
                    _ => None,
                };
                if let Some(w) = mapped {
                    weight = w;
                }
                break;
            }
        }
        if !changed {
            break;
        }
    }
    let trimmed = family_part.trim_end_matches(['-', '_', ' ']).to_string();
    (trimmed, weight, italic)
}

fn default_dirs() -> Vec<PathBuf> {
    if let Ok(custom) = std::env::var("NIRVANA_FONT_DIRS") {
        return custom
            .split(';')
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .collect();
    }
    #[cfg(target_os = "android")]
    {
        vec![PathBuf::from("/system/fonts"), PathBuf::from("/system/font")]
    }
    #[cfg(target_os = "windows")]
    {
        vec![
            PathBuf::from(r"C:\Windows\Fonts"),
            PathBuf::from(r"C:\Users\Public\Documents\Fonts"),
        ]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
        ]
    }
    #[cfg(all(not(target_os = "android"), not(target_os = "windows"), not(target_os = "macos")))]
    {
        vec![
            PathBuf::from("/usr/share/fonts/truetype"),
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ]
    }
}

/// File stems (as indexed) under which a normalized family ships on common systems.
fn file_stem_aliases(key: &str) -> &'static [&'static str] {
    match key {
        "timesnewroman" => &["times"],
        "couriernew" => &["cour"],
        "consolas" => &["consola"],
        "trebuchetms" => &["trebuc"],
        "comicsansms" => &["comic"],
        "palatinolinotype" => &["pala"],
        "lucidaconsole" => &["lucon"],
        "lucidasansunicode" => &["l_10646"],
        "bookantiqua" => &["bkant"],
        "centurygothic" => &["gothic"],
        "franklingothicmedium" => &["framd"],
        "sylfaen" => &["sylfaen"],
        "symbol" => &["symbol"],
        "webdings" => &["webdings"],
        "msgothic" => &["msgothic"],
        "yugothic" => &["yugoth"],
        "malgungothic" => &["malgun"],
        "microsoftyahei" => &["msyh"],
        "simsun" => &["simsun"],
        "nirmalaui" => &["nirmala"],
        "segoeuiemoji" => &["seguiemj"],
        "segoeuisymbol" => &["seguisym"],
        "segoeuihistoric" => &["seguihis"],
        "dejavusansmono" => &["dejavusansmono"],
        // Android ships its symbol fallbacks as subsets (geometric shapes such as △ live in
        // Symbols 2).
        "notosanssymbols2" => &["notosanssymbolsregularsubsetted2"],
        "notosanssymbols" => &["notosanssymbolsregularsubsetted"],
        // Android: vendor builds of the CJK fallback face (vivo ships "BBK").
        "droidsansfallback" => &["droidsansfallbackbbk", "droidsansfallbackfull"],
        _ => &[],
    }
}

/// Whether a font file whose name indexed it under `key` really is that family, by the
/// family it declares. Collections name a regional face first: Android's
/// `NotoSansCJK-Regular.ttc` declares "Noto Sans CJK JP" (`notosanscjkjp`), which still
/// is the `notosanscjk` family a page or a script fallback asks for.
fn declared_family_matches(key: &str, declared: &str) -> bool {
    if declared == key {
        return true;
    }
    const REGIONS: &[&str] = &["jp", "sc", "tc", "hk", "kr", "ui", "cn", "tw"];
    declared.strip_prefix(key).is_some_and(|rest| REGIONS.contains(&rest))
}

/// Well-known family substitutions browsers apply when a family is not installed
/// (the Windows "FontSubstitutes" table and Chrome's equivalents).
fn family_substitute(key: &str) -> Option<&'static str> {
    Some(match key {
        "times" | "tmsrmn" | "timesroman" => "timesnewroman",
        "courier" | "courierstd" => "couriernew",
        "helvetica" | "helv" | "helveticaneue" | "arialmt" => "arial",
        "msshelldlg" | "msshelldlg2" | "mssansserif" => "tahoma",
        _ => return None,
    })
}

fn is_font_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()),
        Some(ext) if matches!(ext.as_str(), "ttf" | "otf" | "ttc")
    )
}

impl FontRegistry {
    fn empty() -> Self {
        Self {
            index: HashMap::new(),
            loaded: Mutex::new(HashMap::new()),
            meta: Mutex::new(HashMap::new()),
            parsed: Mutex::new(HashMap::new()),
            fallback: Vec::new(),
            implicit_pending: std::collections::VecDeque::new(),
            implicit_loaded: 0,
            instances: Mutex::new(HashMap::new()),
            styled: Mutex::new(HashMap::new()),
            scripts_tried: 0,
            fallbacks_done: Box::new([0; 1024]),
            default: OnceLock::new(),
        }
    }

    /// Builds a registry by indexing every font file in the given directories.
    pub fn from_dirs(dirs: &[PathBuf]) -> Self {
        let mut registry = Self::empty();
        for dir in dirs {
            registry.index_dir(dir, 1);
        }
        registry.build_implicit_fallback();
        registry
    }

    fn index_dir(&mut self, dir: &Path, depth: usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if depth > 0 {
                    self.index_dir(&path, depth - 1);
                }
                continue;
            }
            if !is_font_file(&path) {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let (family, weight, italic) = style_tokens(&stem);
            if family.is_empty() {
                continue;
            }
            self.index.entry(normalize_family(&family)).or_default().push(Candidate {
                family,
                weight,
                italic,
                path,
            });
        }
    }

    /// Metadata of every installed face of a normalized family, cached.
    fn folder_meta(&self, key: &str) -> Option<Vec<FaceMeta>> {
        if let Some(cached) = self.meta.lock().ok().and_then(|m| m.get(key).cloned()) {
            return cached;
        }
        // Some families ship under file stems that differ from the family name
        // (Windows: times.ttf is "Times New Roman"); gather those too.
        // Windows also marks styles with one trailing letter (b, i, z = bold italic).
        let mut stems: Vec<String> = Vec::new();
        for base in std::iter::once(key).chain(file_stem_aliases(key).iter().copied()) {
            for suffix in ["", "b", "i", "z"] {
                let stem = format!("{base}{suffix}");
                if !stems.contains(&stem) {
                    stems.push(stem);
                }
            }
        }
        let mut faces = Vec::new();
        for candidate in stems.iter().filter_map(|k| self.index.get(k)).flatten() {
            let Ok(bytes) = std::fs::read(&candidate.path) else {
                continue;
            };
            let info = read_face_info(&bytes).unwrap_or_else(|| FaceInfo {
                family: candidate.family.clone(),
                weight: candidate.weight,
                italic: candidate.italic,
            });
            // Trust the file's own declared family when it disagrees with the filename.
            if !declared_family_matches(key, &normalize_family(&info.family)) {
                continue;
            }
            faces.push(FaceMeta {
                family: info.family,
                weight: info.weight,
                italic: info.italic,
                path: candidate.path.clone(),
            });
        }
        faces.sort_by_key(|f| f.weight);
        let result = (!faces.is_empty()).then_some(faces);
        if let Ok(mut map) = self.meta.lock() {
            map.insert(key.to_string(), result.clone());
        }
        result
    }

    /// Parses (once) the installed face described by `meta`.
    fn parse_face(&self, meta: &FaceMeta) -> Option<Arc<FontFace>> {
        if let Some(face) = self.parsed.lock().ok().and_then(|m| m.get(&meta.path).cloned()) {
            return Some(face);
        }
        let bytes = std::fs::read(&meta.path).ok()?;
        let font = Font::from_bytes(&bytes).ok()?;
        let face = Arc::new(FontFace {
            family: meta.family.clone(),
            weight: meta.weight,
            italic: meta.italic,
            font,
            path: Some(meta.path.clone()),
        });
        if let Ok(mut map) = self.parsed.lock() {
            map.insert(meta.path.clone(), face.clone());
        }
        Some(face)
    }

    /// Picks the best face of one normalized family: runtime web fonts first, then
    /// installed faces.
    fn resolve_in_family(&self, key: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
        if let Some(faces) = self.loaded.lock().ok().and_then(|m| m.get(key).cloned())
            && !faces.is_empty()
        {
            return Self::pick(&faces, weight, italic).map(|r| self.instantiate(r, weight));
        }
        self.resolve_installed(key, weight, italic)
    }

    /// Like `resolve_in_family`, but only among installed faces. The fallback chain is
    /// global and outlives the page, so a page's web font (one subset of a family named
    /// like a system font, such as Google's "Noto Color Emoji") must never join it.
    fn resolve_installed(&self, key: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
        let metas = self.folder_meta(key)?;
        let idx = Self::pick_index(metas.iter().map(|m| (m.weight, m.italic)), weight, italic)?;
        let chosen = &metas[idx];
        let face = self.parse_face(chosen)?;
        Some(self.instantiate(
            ResolvedFont {
                synthetic_bold: chosen.weight < 600 && weight >= 600,
                synthetic_italic: italic && !chosen.italic,
                face,
                later: None,
                hidden: false,
            },
            weight,
        ))
    }

    /// The face a `local()` font source names: an exact family match among the system
    /// and already-registered faces, closest to `weight` / `italic`. Generic families and
    /// family substitutes do not count, since `local()` names one installed face.
    pub fn local_face(&self, family: &str, weight: u16, italic: bool) -> Option<Arc<FontFace>> {
        let key = normalize_family(family);
        if key.is_empty() {
            return None;
        }
        self.resolve_in_family(&key, weight, italic).map(|r| r.face)
    }

    /// Draws a variable font at the requested weight and the normal width (CSS
    /// `font-stretch: 100%`) instead of its default instance, the way a browser does.
    fn instantiate(&self, r: ResolvedFont, weight: u16) -> ResolvedFont {
        let axes = r.face.font.axes();
        if axes.is_empty() {
            return r;
        }
        let mut coords: Vec<([u8; 4], f32)> = Vec::new();
        let mut real_weight = r.face.weight;
        if let Some(a) = axes.iter().find(|a| &a.tag == b"wght") {
            let w = (weight as f32).clamp(a.min, a.max);
            if (w - a.default).abs() > 0.5 {
                coords.push((*b"wght", w));
            }
            real_weight = w.round() as u16;
        }
        if let Some(a) = axes.iter().find(|a| &a.tag == b"wdth")
            && (a.default - 100.0).abs() > 0.5
            && a.min <= 100.0
            && a.max >= 100.0
        {
            coords.push((*b"wdth", 100.0));
        }
        if coords.is_empty() {
            return ResolvedFont { synthetic_bold: real_weight < 600 && weight >= 600, ..r };
        }
        let key = (Arc::as_ptr(&r.face) as usize, weight);
        if let Some(f) = self.instances.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return ResolvedFont { face: f, synthetic_bold: real_weight < 600 && weight >= 600, ..r };
        }
        let Some(font) = r.face.font.instance(&coords) else { return r };
        let face = Arc::new(FontFace {
            family: r.face.family.clone(),
            weight: real_weight,
            italic: r.face.italic,
            font,
            path: r.face.path.clone(),
        });
        if let Ok(mut m) = self.instances.lock() {
            m.insert(key, face.clone());
        }
        ResolvedFont { face, synthetic_bold: real_weight < 600 && weight >= 600, ..r }
    }

    /// Index of the best `(weight, italic)` match: same style first, then nearest weight.
    fn pick_index(
        faces: impl Iterator<Item = (u16, bool)> + Clone,
        weight: u16,
        italic: bool,
    ) -> Option<usize> {
        let any_style = faces.clone().any(|(_, it)| it == italic);
        faces
            .enumerate()
            .filter(|(_, (_, it))| !any_style || *it == italic)
            .min_by_key(|(_, (w, _))| (*w as i32 - weight as i32).abs())
            .map(|(i, _)| i)
    }

    fn embedded_default(&self) -> Arc<FontFace> {
        self.default
            .get_or_init(|| {
                Arc::new(FontFace {
                    family: "Arimo".to_string(),
                    weight: 400,
                    italic: false,
                    font: Font::from_bytes(crate::font::DEFAULT_FONT_BYTES)
                        .expect("embedded default font must parse"),
                    path: None,
                })
            })
            .clone()
    }

    fn pick(faces: &[Arc<FontFace>], weight: u16, italic: bool) -> Option<ResolvedFont> {
        let style_match = |face: &&Arc<FontFace>| face.italic == italic;
        let pool: Vec<&Arc<FontFace>> = faces.iter().filter(style_match).collect();
        let pool: Vec<&Arc<FontFace>> = if pool.is_empty() {
            faces.iter().collect()
        } else {
            pool
        };
        let chosen = pool
            .iter()
            .min_by_key(|face| (face.weight as i32 - weight as i32).abs())?;
        let synthetic_bold = chosen.weight < 600 && weight >= 600;
        let synthetic_italic = italic && !chosen.italic;
        Some(ResolvedFont {
            face: (*chosen).clone(),
            synthetic_bold,
            synthetic_italic,
            later: None,
            hidden: false,
        })
    }

    // Generic families follow Chrome's per-platform defaults first.
    #[cfg(target_os = "android")]
    const GENERIC_SANS: &'static [&'static str] =
        &["roboto", "noto sans", "droid sans", "arial", "helvetica", "dejavu sans", "liberation sans"];
    #[cfg(not(target_os = "android"))]
    const GENERIC_SANS: &'static [&'static str] = &[
        "arial", "helvetica", "liberation sans", "dejavu sans", "roboto", "segoe ui", "noto sans",
        "open sans", "lato",
    ];
    /// `system-ui`: the platform's interface font, as Chrome picks it.
    #[cfg(target_os = "android")]
    const GENERIC_SYSTEM_UI: &'static [&'static str] = &["roboto", "noto sans", "arial"];
    #[cfg(windows)]
    const GENERIC_SYSTEM_UI: &'static [&'static str] = &["segoe ui", "arial"];
    #[cfg(not(any(windows, target_os = "android")))]
    const GENERIC_SYSTEM_UI: &'static [&'static str] =
        &["cantarell", "ubuntu", "noto sans", "dejavu sans", "roboto", "arial"];
    #[cfg(target_os = "android")]
    const GENERIC_SERIF: &'static [&'static str] =
        &["noto serif", "droid serif", "times new roman", "times", "georgia", "dejavu serif"];
    #[cfg(not(target_os = "android"))]
    const GENERIC_SERIF: &'static [&'static str] = &[
        "times new roman", "times", "liberation serif", "dejavu serif", "noto serif", "georgia",
        "garamond",
    ];
    #[cfg(target_os = "android")]
    const GENERIC_MONO: &'static [&'static str] = &[
        "droid sans mono", "cutive mono", "roboto mono", "noto sans mono", "courier new",
        "dejavu sans mono",
    ];
    #[cfg(not(target_os = "android"))]
    const GENERIC_MONO: &'static [&'static str] = &[
        "consolas", "courier new", "courier", "liberation mono", "dejavu sans mono",
        "noto sans mono", "roboto mono",
    ];
    const GENERIC_SCRIPT: &'static [&'static str] =
        &["comic sans ms", "segoe script", "brush script mt", "apple chancery"];

    fn generic_chain(generic: &str) -> &'static [&'static str] {
        match generic {
            "system-ui" | "ui-sans-serif" => Self::GENERIC_SYSTEM_UI,
            "serif" | "ui-serif" => Self::GENERIC_SERIF,
            "monospace" | "ui-monospace" => Self::GENERIC_MONO,
            "cursive" | "fantasy" => Self::GENERIC_SCRIPT,
            _ => Self::GENERIC_SANS,
        }
    }

    fn lookup_family(&self, family: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
        let key = normalize_family(family);
        if key.is_empty() {
            return None;
        }
        self.resolve_in_family(&key, weight, italic).or_else(|| {
            family_substitute(&key).and_then(|sub| self.resolve_in_family(sub, weight, italic))
        })
    }

    /// Resolves a CSS `font-family` list (plus weight/style) to a concrete face.
    ///
    /// Always succeeds: the embedded default face is the terminal fallback.
    pub fn resolve(&self, families: &[String], weight: u16, italic: bool) -> ResolvedFont {
        let mut hidden = false;
        for (i, family) in families.iter().enumerate() {
            if ANY_FONT_BLOCKS.load(std::sync::atomic::Ordering::Acquire) && self.in_font_block(family) {
                hidden = true;
                continue;
            }
            if let Some(mut resolved) = self.resolve_one(family, weight, italic) {
                resolved.hidden = hidden;
                let rest: Vec<String> = families[i + 1..]
                    .iter()
                    .filter(|f| {
                        let t = f.trim().trim_matches(['"', '\'']);
                        !t.is_empty() && !t.eq_ignore_ascii_case("inherit")
                    })
                    .cloned()
                    .collect();
                if !rest.is_empty() {
                    resolved.later = Some(Arc::new(LaterFamilies { families: rest, weight, italic }));
                }
                return resolved;
            }
        }
        if let Some(mut resolved) = self.lookup_family("arial", weight, italic) {
            resolved.hidden = hidden;
            return resolved;
        }
        ResolvedFont {
            hidden,
            face: self.embedded_default(),
            synthetic_bold: weight >= 600,
            synthetic_italic: italic,
            later: None,
        }
    }

    /// Whether `family` is a web font in its block period that has no face yet.
    fn in_font_block(&self, family: &str) -> bool {
        let key = normalize_family(family.trim().trim_matches(['"', '\'']));
        let blocked = FONT_BLOCKS.lock().is_ok_and(|b| b.iter().any(|(k, _)| *k == key));
        blocked && !self.loaded.lock().is_ok_and(|m| m.get(&key).is_some_and(|f| !f.is_empty()))
    }

    /// The face one entry of a `font-family` list names, if any.
    fn resolve_one(&self, family: &str, weight: u16, italic: bool) -> Option<ResolvedFont> {
        let trimmed = family.trim().trim_matches(['"', '\'']);
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") {
            return None;
        }
        let generic = trimmed.to_ascii_lowercase();
        // Apple-only aliases: Chrome on Windows and Android does not know them and
        // moves on to the next family in the list.
        if matches!(generic.as_str(), "-apple-system" | "blinkmacsystemfont") {
            return None;
        }
        if matches!(
            generic.as_str(),
            "sans-serif" | "serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-sans-serif" | "ui-serif" | "ui-monospace" | "-apple-system"
        ) {
            return Self::generic_chain(&generic).iter().find_map(|c| self.lookup_family(c, weight, italic));
        }
        self.lookup_family(trimmed, weight, italic)
    }

    /// Faces to try, in order, for characters `resolved.face` lacks before the system
    /// fallback chain: its family's other `unicode-range` subsets, then the faces of the
    /// families listed after it (with their subsets). Empty when `resolved.face` draws
    /// every character of `text`, which is the common case and costs a few memoized
    /// lookups.
    pub fn extra_faces(&self, resolved: &ResolvedFont, text: &str) -> Vec<Arc<FontFace>> {
        let primary = &resolved.face;
        if text.chars().all(|c| c.is_ascii_control() || primary.font.has_glyph(c) || crate::run::is_zero_width(c)) {
            return Vec::new();
        }
        let mut out = self.subset_siblings(primary);
        if let Some(later) = &resolved.later {
            for family in &later.families {
                let Some(r) = self.resolve_one(family, later.weight, later.italic) else { continue };
                if Arc::ptr_eq(&r.face, primary) || out.iter().any(|f| Arc::ptr_eq(f, &r.face)) {
                    continue;
                }
                let subsets = self.subset_siblings(&r.face);
                out.push(r.face);
                out.extend(subsets);
            }
        }
        out
    }

    /// Returns faces used for per-character fallback when the primary face lacks a glyph.
    /// The face of `face`'s family closest to `weight` and `italic`, so glyphs that fall back
    /// to another font (Devanagari in a Latin bold run) are drawn bold or italic as well
    /// (CSS Fonts 4 §5: fallback faces are matched by the same style). `face` itself when
    /// the family has nothing closer.
    pub fn styled_fallback(&self, face: &Arc<FontFace>, weight: u16, italic: bool) -> Arc<FontFace> {
        let bucket = if weight >= 600 { 700 } else { 400 };
        if (face.weight >= 600) == (bucket >= 600) && face.italic == italic {
            return face.clone();
        }
        let key = (Arc::as_ptr(face) as usize, weight, italic);
        if let Some(f) = self.styled.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return f;
        }
        let family = normalize_family(&face.family);
        let styled = self
            .resolve_in_family(&family, weight, italic)
            .filter(|r| !r.synthetic_bold || bucket < 600)
            .map_or_else(|| face.clone(), |r| r.face);
        if let Ok(mut m) = self.styled.lock() {
            m.insert(key, styled.clone());
        }
        styled
    }

    pub fn glyph_fallback_chain(&self) -> &[Arc<FontFace>] {
        &self.fallback
    }

    /// Makes sure the fallback chain covers the scripts used in `text`, loading a
    /// script's font the first time one of its characters appears.
    pub fn ensure_script_fallbacks(&mut self, text: &str) {
        let all = (1u32 << SCRIPT_FALLBACKS.len()) - 1;
        if text.is_ascii() || (self.scripts_tried == all && self.implicit_pending.is_empty()) {
            return;
        }
        for c in text.chars() {
            if c.is_ascii() {
                continue;
            }
            if let Ok(i) = u16::try_from(u32::from(c)) {
                let (word, bit) = (usize::from(i >> 6), 1u64 << (i & 63));
                if self.fallbacks_done[word] & bit != 0 {
                    continue;
                }
                self.fallbacks_done[word] |= bit;
            }
            self.ensure_implicit_covers(c);
            if (c as u32) < 0x0590 || self.scripts_tried == all {
                continue;
            }
            for (i, (covers, families)) in SCRIPT_FALLBACKS.iter().enumerate() {
                let bit = 1u32 << i;
                if self.scripts_tried & bit != 0 || !covers(c) {
                    continue;
                }
                self.scripts_tried |= bit;
                // Skip when a face already in the chain draws this character (for emoji,
                // only a colour face counts: a monochrome symbol font is not a match).
                let emoji = i == 0;
                if self.fallback.iter().any(|f| f.font.has_glyph(c) && (!emoji || f.font.has_color())) {
                    continue;
                }
                let c = if c == '\u{FE0F}' { '\u{2764}' } else { c };
                for family in families.iter() {
                    let key = normalize_family(family);
                    if let Some(resolved) = self.resolve_installed(&key, 400, false)
                        && resolved.face.font.has_glyph(c)
                        && (!emoji || resolved.face.font.has_color())
                    {
                        let at = self.fallback.len().saturating_sub(1);
                        self.fallback.insert(at, resolved.face);
                        break;
                    }
                }
            }
        }
    }

    /// Parses pending implicit fallback faces, in chain order, until one of the loaded
    /// faces draws `c` or none are left. Each face found goes after the implicit faces
    /// already loaded, so the chain keeps the order it would have if all were parsed.
    fn ensure_implicit_covers(&mut self, c: char) {
        while !self.implicit_pending.is_empty() && !self.fallback.iter().any(|f| f.font.has_glyph(c)) {
            let Some(key) = self.implicit_pending.pop_front() else { break };
            if let Some(resolved) = self.resolve_installed(&key, 400, false) {
                self.fallback.insert(self.implicit_loaded, resolved.face);
                self.implicit_loaded += 1;
            }
        }
    }

    fn build_implicit_fallback(&mut self) {
        const CHAIN: [&str; 10] = [
            "roboto", "noto sans", "dejavu sans", "segoe ui", "arial", "noto sans devanagari", "nirmala ui",
            "noto sans symbols2", "noto sans symbols", "segoe ui symbol",
        ];
        let mut rest = CHAIN.iter().map(|f| normalize_family(f));
        for key in rest.by_ref() {
            if let Some(resolved) = self.resolve_installed(&key, 400, false) {
                self.fallback.push(resolved.face);
                self.implicit_loaded = 1;
                break;
            }
        }
        // The rest are checked against the index now (cheap) and parsed when needed.
        self.implicit_pending = rest.filter(|key| self.folder_meta(key).is_some_and(|m| !m.is_empty())).collect();
        self.fallback.push(self.embedded_default());
    }
}

static REGISTRY: std::sync::OnceLock<std::sync::Mutex<FontRegistry>> = std::sync::OnceLock::new();

/// Returns the process-wide font registry.
pub fn registry() -> std::sync::MutexGuard<'static, FontRegistry> {
    REGISTRY
        .get_or_init(|| std::sync::Mutex::new(FontRegistry::from_dirs(&default_dirs())))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Resolves a sensible default face for a fresh style.
pub fn default_resolved() -> ResolvedFont {
    registry().resolve(&[], 400, false)
}

/// Resolves a CSS family list against the process-wide registry.
pub fn resolve_font(families: &[String], weight: u16, italic: bool) -> ResolvedFont {
    registry().resolve(families, weight, italic)
}

/// Registers a dynamically decoded web font face (`@font-face`) under a normalized family key.
static FONT_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Changes whenever a face is added to the registry, so callers that cache text measurement
/// results (styles, layout) can tell that a web font has arrived since.
pub fn font_generation() -> u64 {
    FONT_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn register_dynamic_face(normalized_key: &str, face: Arc<FontFace>) {
    let reg = registry();
    if let Ok(mut map) = reg.loaded.lock() {
        let entry = map.entry(normalized_key.to_string()).or_default();
        let same_style = |f: &Arc<FontFace>| f.weight == face.weight && f.italic == face.italic;
        if entry.iter().any(|f| same_style(f) && f.font.sfnt_data().0 == face.font.sfnt_data().0) {
            // The same file again (listed twice, or under two family names).
        } else if let Some(at) = entry.iter().position(same_style) {
            // Another `unicode-range` subset of a face we have (Google Fonts serves a family
            // as latin, latin-ext, cyrillic, devanagari, ... files; Noto Color Emoji as 11).
            // Keep every subset: the first is the one text resolves to, the rest draw the
            // characters it lacks (see `subset_siblings`). A Latin subset goes first.
            if !entry[at].font.has_glyph('a') && face.font.has_glyph('a') {
                entry.insert(at, face);
            } else {
                entry.insert(at + 1, face);
            }
            HAS_SUBSETS.store(true, std::sync::atomic::Ordering::Release);
        } else {
            entry.push(face);
            entry.sort_by_key(|f| f.weight);
        }
    }
    // Bumped after the face is in, so a reader that sees the new value also sees the face.
    FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Web font families in their block period: normalized family and when it started.
static FONT_BLOCKS: std::sync::Mutex<Vec<(String, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
static ANY_FONT_BLOCKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long text set in a blocked web font stays invisible at most (CSS Fonts 4
/// `font-display: block`, as Chrome: 3 s), after which the fallback face shows.
pub const FONT_BLOCK_PERIOD: std::time::Duration = std::time::Duration::from_secs(3);

/// Starts the block period of a web font `family` that is still downloading: until it
/// arrives (or the period ends) text asking for it first is laid out in the fallback
/// face but not drawn. Meant for icon fonts, whose fallback text is the icon's name.
pub fn begin_font_block(family: &str) {
    let key = normalize_family(family.trim().trim_matches(['"', '\'']));
    if key.is_empty() {
        return;
    }
    if let Ok(mut b) = FONT_BLOCKS.lock() {
        if !b.iter().any(|(k, _)| *k == key) {
            b.push((key, std::time::Instant::now()));
        }
        ANY_FONT_BLOCKS.store(true, std::sync::atomic::Ordering::Release);
    }
    FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Ends block periods: of `family`, or of every family when `None` (downloads over, or
/// a new page). Ended periods older than [`FONT_BLOCK_PERIOD`] go too. Returns whether
/// any ended, so the caller lays text out (and draws it) again.
pub fn end_font_blocks(family: Option<&str>) -> bool {
    let key = family.map(|f| normalize_family(f.trim().trim_matches(['"', '\''])));
    let Ok(mut b) = FONT_BLOCKS.lock() else { return false };
    let before = b.len();
    b.retain(|(k, at)| key.as_ref().is_some_and(|key| key != k) && at.elapsed() < FONT_BLOCK_PERIOD);
    ANY_FONT_BLOCKS.store(!b.is_empty(), std::sync::atomic::Ordering::Release);
    let ended = b.len() != before;
    drop(b);
    if ended {
        FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    ended
}

/// Ends the block periods older than [`FONT_BLOCK_PERIOD`]; true when any ended.
pub fn expire_font_blocks() -> bool {
    if !ANY_FONT_BLOCKS.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let Ok(mut b) = FONT_BLOCKS.lock() else { return false };
    let before = b.len();
    b.retain(|(_, at)| at.elapsed() < FONT_BLOCK_PERIOD);
    ANY_FONT_BLOCKS.store(!b.is_empty(), std::sync::atomic::Ordering::Release);
    let ended = b.len() != before;
    drop(b);
    if ended {
        FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    ended
}

/// Set once a web font family has more than one `unicode-range` subset registered.
static HAS_SUBSETS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl FontRegistry {
    /// The other `unicode-range` subsets of the web font `face` was resolved from: faces
    /// registered under the same family, style and weight, drawn with when `face` lacks a
    /// character (before the system fallback chain, as CSS Fonts 4 §4.5 matches a family's
    /// whole face set). Empty for installed faces and for web fonts of a single file.
    pub fn subset_siblings(&self, face: &FontFace) -> Vec<Arc<FontFace>> {
        if face.path.is_some() || !HAS_SUBSETS.load(std::sync::atomic::Ordering::Acquire) {
            return Vec::new();
        }
        let Some(faces) = self.loaded.lock().ok().and_then(|m| m.get(&normalize_family(&face.family)).cloned()) else {
            return Vec::new();
        };
        let bytes = face.font.sfnt_data().0;
        // The registered weight nearest the face's (an instance of a variable font carries
        // the weight asked for, not the registered one).
        let pool = || faces.iter().filter(|f| f.italic == face.italic);
        let Some(weight) = pool().map(|f| f.weight).min_by_key(|w| (i32::from(*w) - i32::from(face.weight)).abs()) else {
            return Vec::new();
        };
        pool().filter(|f| f.weight == weight && !Arc::ptr_eq(f.font.sfnt_data().0, bytes)).cloned().collect()
    }
}

/// Puts `face` in the registry, replacing a face already there with the same family,
/// weight and style: the last `FontFace` added wins, as in a CSS font face set.
pub(crate) fn replace_dynamic_face(normalized_key: &str, face: Arc<FontFace>) {
    let reg = registry();
    if let Ok(mut map) = reg.loaded.lock() {
        let entry = map.entry(normalized_key.to_string()).or_default();
        entry.retain(|f| !(f.weight == face.weight && f.italic == face.italic));
        entry.push(face);
        entry.sort_by_key(|f| f.weight);
    }
    FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Takes out the face registered under `normalized_key` with this weight and style whose
/// font data is `sfnt`. Returns whether one was there.
pub(crate) fn remove_dynamic_face(normalized_key: &str, weight: u16, italic: bool, sfnt: &[u8]) -> bool {
    let reg = registry();
    let mut removed = false;
    if let Ok(mut map) = reg.loaded.lock()
        && let Some(entry) = map.get_mut(normalized_key)
    {
        let before = entry.len();
        entry.retain(|f| !(f.weight == weight && f.italic == italic && f.font.sfnt_data().0.as_slice() == sfnt));
        removed = entry.len() != before;
        if entry.is_empty() {
            map.remove(normalized_key);
        }
    }
    if removed {
        FONT_GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    removed
}

#[cfg(test)]
mod family_match_tests {
    use super::declared_family_matches;

    #[test]
    fn collections_match_their_family_but_other_families_do_not() {
        assert!(declared_family_matches("notosanscjk", "notosanscjkjp"));
        assert!(declared_family_matches("notosanscjk", "notosanscjksc"));
        assert!(declared_family_matches("arial", "arial"));
        assert!(!declared_family_matches("arial", "arialnarrow"));
        assert!(!declared_family_matches("noto", "notosans"));
        assert!(!declared_family_matches("timesnewroman", "arial"));
    }
}
