//! Counter styles (CSS Counter Styles Level 3).
//!
//! A counter style turns a counter value into text: the number in a list marker, or the
//! result of `counter()` / `counters()` in generated content. This module has the six
//! counter algorithms (§3.1.1–§3.1.6), every predefined style of §6 and the complex
//! predefined styles of §7 (the Chinese, Japanese and Korean longhand forms and
//! `ethiopic-numeric`), and a registry that adds the page's `@counter-style` rules on
//! top, resolving `extends`, fallbacks and ranges.

use nirvana_css::ast::{CounterStyleRule, CounterStyleToken, StyleSheet};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// How a counter style turns a value into symbols (§3.1).
#[derive(Debug, Clone, PartialEq)]
pub enum System {
    /// Cycles through its symbols.
    Cyclic,
    /// Uses each symbol once, starting at the given value, then the fallback.
    Fixed(i64),
    /// Repeats the symbol more each time round (a, b, c, aa, bb, cc).
    Symbolic,
    /// Bijective numbering (a, b, ..., z, aa, ab).
    Alphabetic,
    /// Positional numbering with the first symbol as zero.
    Numeric,
    /// Sums of weighted symbols (roman numerals).
    Additive,
    /// One of the complex predefined algorithms of §7.
    Complex(ComplexKind),
}

/// The algorithms of the complex predefined counter styles (§7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComplexKind {
    SimpChineseInformal,
    SimpChineseFormal,
    TradChineseInformal,
    TradChineseFormal,
    JapaneseInformal,
    JapaneseFormal,
    KoreanHangulFormal,
    KoreanHanjaInformal,
    KoreanHanjaFormal,
    EthiopicNumeric,
}

/// A fully resolved counter style.
#[derive(Debug, Clone, PartialEq)]
pub struct CounterStyle {
    pub name: String,
    pub system: System,
    pub symbols: Vec<String>,
    pub additive: Vec<(i64, String)>,
    pub negative_prefix: String,
    pub negative_suffix: String,
    pub prefix: String,
    pub suffix: String,
    /// Inclusive value ranges the style can represent; `None` is the system's `auto`.
    pub range: Option<Vec<(i64, i64)>>,
    pub pad_length: usize,
    pub pad_symbol: String,
    pub fallback: String,
}

impl CounterStyle {
    fn new(name: &str, system: System) -> Self {
        Self {
            name: name.to_string(),
            system,
            symbols: Vec::new(),
            additive: Vec::new(),
            negative_prefix: "-".to_string(),
            negative_suffix: String::new(),
            prefix: String::new(),
            suffix: ". ".to_string(),
            range: None,
            pad_length: 0,
            pad_symbol: String::new(),
            fallback: "decimal".to_string(),
        }
    }

    fn with_symbols(mut self, symbols: &str) -> Self {
        self.symbols = symbols.split(' ').filter(|s| !s.is_empty()).map(str::to_string).collect();
        self
    }

    fn with_chars(mut self, chars: &str) -> Self {
        self.symbols = chars.chars().map(|c| c.to_string()).collect();
        self
    }

    fn with_additive(mut self, pairs: &[(i64, &str)]) -> Self {
        self.additive = pairs.iter().map(|(w, s)| (*w, s.to_string())).collect();
        self
    }

    fn with_suffix(mut self, suffix: &str) -> Self {
        self.suffix = suffix.to_string();
        self
    }

    fn with_range(mut self, lo: i64, hi: i64) -> Self {
        self.range = Some(vec![(lo, hi)]);
        self
    }

    fn with_negative(mut self, prefix: &str) -> Self {
        self.negative_prefix = prefix.to_string();
        self
    }

    fn with_fallback(mut self, fallback: &str) -> Self {
        self.fallback = fallback.to_string();
        self
    }

    /// Whether `value` is in the style's range (§3.1.7, `auto` per system).
    pub fn in_range(&self, value: i64) -> bool {
        match &self.range {
            Some(ranges) => ranges.iter().any(|&(lo, hi)| lo <= value && value <= hi),
            None => match self.system {
                System::Cyclic | System::Numeric | System::Fixed(_) => true,
                System::Alphabetic | System::Symbolic => value >= 1,
                System::Additive => value >= 0,
                System::Complex(ComplexKind::EthiopicNumeric) => value >= 1,
                System::Complex(_) => (-9999..=9999).contains(&value),
            },
        }
    }

    /// Whether the style writes negative values with its `negative` symbols (§3.1.8).
    fn uses_negative(&self) -> bool {
        matches!(
            self.system,
            System::Symbolic | System::Alphabetic | System::Numeric | System::Additive | System::Complex(_)
        )
    }

    /// The representation of a non-negative (or, for systems without a negative sign,
    /// any) value by the style's algorithm, or `None` when the algorithm cannot.
    fn initial_representation(&self, value: i64) -> Option<String> {
        let n = self.symbols.len() as i64;
        match &self.system {
            System::Cyclic => {
                if n == 0 {
                    return None;
                }
                Some(self.symbols[(value - 1).rem_euclid(n) as usize].clone())
            }
            System::Fixed(first) => {
                let idx = value.checked_sub(*first)?;
                if idx < 0 || idx >= n {
                    return None;
                }
                Some(self.symbols[idx as usize].clone())
            }
            System::Symbolic => {
                if n == 0 || value < 1 {
                    return None;
                }
                let sym = &self.symbols[((value - 1) % n) as usize];
                let reps = ((value + n - 1) / n) as usize;
                // A runaway repeat count would build an enormous string.
                if reps.saturating_mul(sym.len()) > 4096 {
                    return None;
                }
                Some(sym.repeat(reps))
            }
            System::Alphabetic => {
                if n < 2 || value < 1 {
                    return None;
                }
                let mut v = value;
                let mut parts: Vec<&str> = Vec::new();
                while v != 0 {
                    v -= 1;
                    parts.push(&self.symbols[(v % n) as usize]);
                    v /= n;
                }
                parts.reverse();
                Some(parts.concat())
            }
            System::Numeric => {
                if n < 2 {
                    return None;
                }
                if value == 0 {
                    return Some(self.symbols[0].clone());
                }
                let mut v = value;
                let mut parts: Vec<&str> = Vec::new();
                while v != 0 {
                    parts.push(&self.symbols[(v % n) as usize]);
                    v /= n;
                }
                parts.reverse();
                Some(parts.concat())
            }
            System::Additive => additive_representation(&self.additive, value),
            System::Complex(kind) => complex_representation(*kind, value),
        }
    }
}

/// The additive algorithm (§3.1.6).
fn additive_representation(tuples: &[(i64, String)], value: i64) -> Option<String> {
    if tuples.is_empty() {
        return None;
    }
    if value == 0 {
        return tuples.iter().find(|(w, _)| *w == 0).map(|(_, s)| s.clone());
    }
    let mut v = value;
    let mut out = String::new();
    for (weight, sym) in tuples {
        if *weight == 0 || v < *weight {
            continue;
        }
        let reps = v / weight;
        if (reps as usize).saturating_mul(sym.len()) > 4096 {
            return None;
        }
        for _ in 0..reps {
            out.push_str(sym);
        }
        v -= reps * weight;
        if v == 0 {
            return Some(out);
        }
    }
    None
}

/// CJK longhand numbering for values -9999..=9999 (§7.1). `digits` are the ten digit
/// characters, `units` the markers for 10, 100 and 1000.
struct CjkForm {
    digits: [&'static str; 10],
    units: [&'static str; 3],
    /// Drop the digit one before a unit (`十` rather than `一十`), only for 10–19 when
    /// `only_teens` is set.
    drop_one: bool,
    only_teens: bool,
    /// Write a run of zeros between non-zero digits as one zero digit (Chinese) rather
    /// than leaving it out (Japanese, Korean).
    collapse_zeros: bool,
}

fn cjk_longhand(form: &CjkForm, value: i64) -> Option<String> {
    if !(0..=9999).contains(&value) {
        return None;
    }
    if value == 0 {
        return Some(form.digits[0].to_string());
    }
    let ds = [value / 1000 % 10, value / 100 % 10, value / 10 % 10, value % 10];
    let mut out = String::new();
    let mut pending_zero = false;
    let mut started = false;
    for (i, &d) in ds.iter().enumerate() {
        let unit = if i < 3 { Some(form.units[2 - i]) } else { None };
        if d == 0 {
            if started {
                pending_zero = true;
            }
            continue;
        }
        if pending_zero && form.collapse_zeros {
            out.push_str(form.digits[0]);
        }
        pending_zero = false;
        let drop = form.drop_one
            && d == 1
            && unit.is_some()
            && (!form.only_teens || (i == 2 && value < 20));
        if !drop {
            out.push_str(form.digits[d as usize]);
        }
        if let Some(u) = unit {
            out.push_str(u);
        }
        started = true;
    }
    Some(out)
}

fn complex_representation(kind: ComplexKind, value: i64) -> Option<String> {
    const SIMP_INFORMAL: [&str; 10] = ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    const SIMP_FORMAL: [&str; 10] = ["零", "壹", "贰", "叁", "肆", "伍", "陆", "柒", "捌", "玖"];
    const TRAD_FORMAL: [&str; 10] = ["零", "壹", "貳", "參", "肆", "伍", "陸", "柒", "捌", "玖"];
    const JA_INFORMAL: [&str; 10] = ["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    const JA_FORMAL: [&str; 10] = ["零", "壱", "弐", "参", "四", "伍", "六", "七", "八", "九"];
    const KO_HANGUL: [&str; 10] = ["영", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
    const KO_HANJA_FORMAL: [&str; 10] = ["零", "壹", "貳", "參", "四", "五", "六", "七", "八", "九"];
    let form = match kind {
        ComplexKind::EthiopicNumeric => return ethiopic_numeric(value),
        ComplexKind::SimpChineseInformal => CjkForm {
            digits: SIMP_INFORMAL,
            units: ["十", "百", "千"],
            drop_one: true,
            only_teens: true,
            collapse_zeros: true,
        },
        ComplexKind::SimpChineseFormal => CjkForm {
            digits: SIMP_FORMAL,
            units: ["拾", "佰", "仟"],
            drop_one: false,
            only_teens: false,
            collapse_zeros: true,
        },
        ComplexKind::TradChineseInformal => CjkForm {
            digits: SIMP_INFORMAL,
            units: ["十", "百", "千"],
            drop_one: true,
            only_teens: true,
            collapse_zeros: true,
        },
        ComplexKind::TradChineseFormal => CjkForm {
            digits: TRAD_FORMAL,
            units: ["拾", "佰", "仟"],
            drop_one: false,
            only_teens: false,
            collapse_zeros: true,
        },
        ComplexKind::JapaneseInformal => CjkForm {
            digits: JA_INFORMAL,
            units: ["十", "百", "千"],
            drop_one: true,
            only_teens: false,
            collapse_zeros: false,
        },
        ComplexKind::JapaneseFormal => CjkForm {
            digits: JA_FORMAL,
            units: ["拾", "百", "阡"],
            drop_one: false,
            only_teens: false,
            collapse_zeros: false,
        },
        ComplexKind::KoreanHangulFormal => CjkForm {
            digits: KO_HANGUL,
            units: ["십", "백", "천"],
            drop_one: false,
            only_teens: false,
            collapse_zeros: false,
        },
        ComplexKind::KoreanHanjaInformal => CjkForm {
            digits: SIMP_INFORMAL,
            units: ["十", "百", "千"],
            drop_one: true,
            only_teens: false,
            collapse_zeros: false,
        },
        ComplexKind::KoreanHanjaFormal => CjkForm {
            digits: KO_HANJA_FORMAL,
            units: ["拾", "百", "仟"],
            drop_one: false,
            only_teens: false,
            collapse_zeros: false,
        },
    };
    cjk_longhand(&form, value)
}

/// `ethiopic-numeric` (§7.2).
fn ethiopic_numeric(value: i64) -> Option<String> {
    if value < 1 {
        return None;
    }
    if value == 1 {
        return Some("\u{1369}".to_string());
    }
    let mut groups = Vec::new();
    let mut v = value;
    while v > 0 {
        groups.push(v % 100);
        v /= 100;
    }
    let last = groups.len() - 1;
    let mut parts = Vec::with_capacity(groups.len());
    for (i, &g) in groups.iter().enumerate() {
        let mut s = String::new();
        let drop_digits = g == 0 || (g == 1 && (i == last || i % 2 == 1));
        if !drop_digits {
            let (tens, ones) = (g / 10, g % 10);
            if tens > 0 {
                s.push(char::from_u32(0x1372 + tens as u32 - 1).unwrap_or('?'));
            }
            if ones > 0 {
                s.push(char::from_u32(0x1369 + ones as u32 - 1).unwrap_or('?'));
            }
        }
        if i % 2 == 1 && g != 0 {
            s.push('\u{137B}');
        } else if i % 2 == 0 && i > 0 {
            s.push('\u{137C}');
        }
        parts.push(s);
    }
    parts.reverse();
    Some(parts.concat())
}

const ROMAN_UPPER: &[(i64, &str)] = &[
    (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"), (10, "X"), (9, "IX"),
    (5, "V"), (4, "IV"), (1, "I"),
];
const ROMAN_LOWER: &[(i64, &str)] = &[
    (1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"),
    (5, "v"), (4, "iv"), (1, "i"),
];
const ARMENIAN_UPPER: &[(i64, &str)] = &[
    (9000, "Ք"), (8000, "Փ"), (7000, "Ւ"), (6000, "Ց"), (5000, "Ր"), (4000, "Տ"), (3000, "Վ"), (2000, "Ս"), (1000, "Ռ"),
    (900, "Ջ"), (800, "Պ"), (700, "Չ"), (600, "Ո"), (500, "Շ"), (400, "Ն"), (300, "Յ"), (200, "Մ"), (100, "Ճ"), (90, "Ղ"),
    (80, "Ձ"), (70, "Հ"), (60, "Կ"), (50, "Ծ"), (40, "Խ"), (30, "Լ"), (20, "Ի"), (10, "Ժ"), (9, "Թ"), (8, "Ը"), (7, "Է"),
    (6, "Զ"), (5, "Ե"), (4, "Դ"), (3, "Գ"), (2, "Բ"), (1, "Ա"),
];
const ARMENIAN_LOWER: &[(i64, &str)] = &[
    (9000, "ք"), (8000, "փ"), (7000, "ւ"), (6000, "ց"), (5000, "ր"), (4000, "տ"), (3000, "վ"), (2000, "ս"), (1000, "ռ"),
    (900, "ջ"), (800, "պ"), (700, "չ"), (600, "ո"), (500, "շ"), (400, "ն"), (300, "յ"), (200, "մ"), (100, "ճ"), (90, "ղ"),
    (80, "ձ"), (70, "հ"), (60, "կ"), (50, "ծ"), (40, "խ"), (30, "լ"), (20, "ի"), (10, "ժ"), (9, "թ"), (8, "ը"), (7, "է"),
    (6, "զ"), (5, "ե"), (4, "դ"), (3, "գ"), (2, "բ"), (1, "ա"),
];
const GEORGIAN: &[(i64, &str)] = &[
    (10000, "ჵ"), (9000, "ჰ"), (8000, "ჯ"), (7000, "ჴ"), (6000, "ხ"), (5000, "ჭ"), (4000, "წ"), (3000, "ძ"), (2000, "ც"),
    (1000, "ჩ"), (900, "შ"), (800, "ყ"), (700, "ღ"), (600, "ქ"), (500, "ფ"), (400, "ჳ"), (300, "ტ"), (200, "ს"), (100, "რ"),
    (90, "ჟ"), (80, "პ"), (70, "ო"), (60, "ჲ"), (50, "ნ"), (40, "მ"), (30, "ლ"), (20, "კ"), (10, "ი"), (9, "თ"), (8, "ჱ"),
    (7, "ზ"), (6, "ვ"), (5, "ე"), (4, "დ"), (3, "გ"), (2, "ბ"), (1, "ა"),
];
const HEBREW: &[(i64, &str)] = &[
    (10000, "י׳"), (9000, "ט׳"), (8000, "ח׳"), (7000, "ז׳"), (6000, "ו׳"), (5000, "ה׳"), (4000, "ד׳"), (3000, "ג׳"),
    (2000, "ב׳"), (1000, "א׳"), (400, "ת"), (300, "ש"), (200, "ר"), (100, "ק"), (90, "צ"), (80, "פ"), (70, "ע"), (60, "ס"),
    (50, "נ"), (40, "מ"), (30, "ל"), (20, "כ"), (19, "יט"), (18, "יח"), (17, "יז"), (16, "טז"), (15, "טו"), (10, "י"),
    (9, "ט"), (8, "ח"), (7, "ז"), (6, "ו"), (5, "ה"), (4, "ד"), (3, "ג"), (2, "ב"), (1, "א"),
];

/// Every predefined counter style (§6 and §7), by name.
fn predefined() -> &'static HashMap<String, CounterStyle> {
    static MAP: OnceLock<HashMap<String, CounterStyle>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut styles = vec![
            // §6.1 numeric
            CounterStyle::new("decimal", System::Numeric).with_chars("0123456789"),
            {
                let mut s = CounterStyle::new("decimal-leading-zero", System::Numeric).with_chars("0123456789");
                s.pad_length = 2;
                s.pad_symbol = "0".to_string();
                s
            },
            CounterStyle::new("arabic-indic", System::Numeric).with_chars("٠١٢٣٤٥٦٧٨٩"),
            CounterStyle::new("armenian", System::Additive).with_additive(ARMENIAN_UPPER).with_range(1, 9999),
            CounterStyle::new("upper-armenian", System::Additive).with_additive(ARMENIAN_UPPER).with_range(1, 9999),
            CounterStyle::new("lower-armenian", System::Additive).with_additive(ARMENIAN_LOWER).with_range(1, 9999),
            CounterStyle::new("bengali", System::Numeric).with_chars("০১২৩৪৫৬৭৮৯"),
            CounterStyle::new("cambodian", System::Numeric).with_chars("០១២៣៤៥៦៧៨៩"),
            CounterStyle::new("khmer", System::Numeric).with_chars("០១២៣៤៥៦៧៨៩"),
            CounterStyle::new("cjk-decimal", System::Numeric).with_chars("〇一二三四五六七八九").with_suffix("、"),
            CounterStyle::new("devanagari", System::Numeric).with_chars("०१२३४५६७८९"),
            CounterStyle::new("georgian", System::Additive).with_additive(GEORGIAN).with_range(1, 19999),
            CounterStyle::new("gujarati", System::Numeric).with_chars("૦૧૨૩૪૫૬૭૮૯"),
            CounterStyle::new("gurmukhi", System::Numeric).with_chars("੦੧੨੩੪੫੬੭੮੯"),
            CounterStyle::new("hebrew", System::Additive).with_additive(HEBREW).with_range(1, 10999),
            CounterStyle::new("kannada", System::Numeric).with_chars("೦೧೨೩೪೫೬೭೮೯"),
            CounterStyle::new("lao", System::Numeric).with_chars("໐໑໒໓໔໕໖໗໘໙"),
            CounterStyle::new("malayalam", System::Numeric).with_chars("൦൧൨൩൪൫൬൭൮൯"),
            CounterStyle::new("mongolian", System::Numeric).with_chars("᠐᠑᠒᠓᠔᠕᠖᠗᠘᠙"),
            CounterStyle::new("myanmar", System::Numeric).with_chars("၀၁၂၃၄၅၆၇၈၉"),
            CounterStyle::new("oriya", System::Numeric).with_chars("୦୧୨୩୪୫୬୭୮୯"),
            CounterStyle::new("persian", System::Numeric).with_chars("۰۱۲۳۴۵۶۷۸۹"),
            CounterStyle::new("lower-roman", System::Additive).with_additive(ROMAN_LOWER).with_range(1, 3999),
            CounterStyle::new("upper-roman", System::Additive).with_additive(ROMAN_UPPER).with_range(1, 3999),
            CounterStyle::new("tamil", System::Numeric).with_chars("௦௧௨௩௪௫௬௭௮௯"),
            CounterStyle::new("telugu", System::Numeric).with_chars("౦౧౨౩౪౫౬౭౮౯"),
            CounterStyle::new("thai", System::Numeric).with_chars("๐๑๒๓๔๕๖๗๘๙"),
            CounterStyle::new("tibetan", System::Numeric).with_chars("༠༡༢༣༤༥༦༧༨༩"),
            // §6.2 alphabetic
            CounterStyle::new("lower-alpha", System::Alphabetic).with_chars("abcdefghijklmnopqrstuvwxyz"),
            CounterStyle::new("lower-latin", System::Alphabetic).with_chars("abcdefghijklmnopqrstuvwxyz"),
            CounterStyle::new("upper-alpha", System::Alphabetic).with_chars("ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
            CounterStyle::new("upper-latin", System::Alphabetic).with_chars("ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
            CounterStyle::new("lower-greek", System::Alphabetic).with_chars("αβγδεζηθικλμνξοπρστυφχψω"),
            CounterStyle::new("hiragana", System::Alphabetic)
                .with_chars("あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめもやゆよらりるれろわゐゑをん")
                .with_suffix("、"),
            CounterStyle::new("hiragana-iroha", System::Alphabetic)
                .with_chars("いろはにほへとちりぬるをわかよたれそつねならむうゐのおくやまけふこえてあさきゆめみしゑひもせす")
                .with_suffix("、"),
            CounterStyle::new("katakana", System::Alphabetic)
                .with_chars("アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヰヱヲン")
                .with_suffix("、"),
            CounterStyle::new("katakana-iroha", System::Alphabetic)
                .with_chars("イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセス")
                .with_suffix("、"),
            CounterStyle::new("cjk-earthly-branch", System::Fixed(1)).with_chars("子丑寅卯辰巳午未申酉戌亥").with_suffix("、"),
            CounterStyle::new("cjk-heavenly-stem", System::Fixed(1)).with_chars("甲乙丙丁戊己庚辛壬癸").with_suffix("、"),
            // §6.3 symbolic / cyclic markers
            CounterStyle::new("disc", System::Cyclic).with_symbols("•").with_suffix(" "),
            CounterStyle::new("circle", System::Cyclic).with_symbols("◦").with_suffix(" "),
            CounterStyle::new("square", System::Cyclic).with_symbols("▪").with_suffix(" "),
            CounterStyle::new("disclosure-open", System::Cyclic).with_symbols("▾").with_suffix(" "),
            CounterStyle::new("disclosure-closed", System::Cyclic).with_symbols("▸").with_suffix(" "),
            // §7 complex predefined styles
            CounterStyle::new("simp-chinese-informal", System::Complex(ComplexKind::SimpChineseInformal))
                .with_suffix("、")
                .with_negative("负")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("simp-chinese-formal", System::Complex(ComplexKind::SimpChineseFormal))
                .with_suffix("、")
                .with_negative("负")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("trad-chinese-informal", System::Complex(ComplexKind::TradChineseInformal))
                .with_suffix("、")
                .with_negative("負")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("trad-chinese-formal", System::Complex(ComplexKind::TradChineseFormal))
                .with_suffix("、")
                .with_negative("負")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("japanese-informal", System::Complex(ComplexKind::JapaneseInformal))
                .with_suffix("、")
                .with_negative("マイナス")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("japanese-formal", System::Complex(ComplexKind::JapaneseFormal))
                .with_suffix("、")
                .with_negative("マイナス")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("korean-hangul-formal", System::Complex(ComplexKind::KoreanHangulFormal))
                .with_suffix(", ")
                .with_negative("마이너스  ")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("korean-hanja-informal", System::Complex(ComplexKind::KoreanHanjaInformal))
                .with_suffix(", ")
                .with_negative("마이너스  ")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("korean-hanja-formal", System::Complex(ComplexKind::KoreanHanjaFormal))
                .with_suffix(", ")
                .with_negative("마이너스  ")
                .with_range(-9999, 9999)
                .with_fallback("cjk-decimal"),
            CounterStyle::new("ethiopic-numeric", System::Complex(ComplexKind::EthiopicNumeric))
                .with_suffix("/ ")
                .with_range(1, i64::MAX),
        ];
        // The Korean negative sign is "마이너스" followed by one space.
        for s in styles.iter_mut() {
            if s.negative_prefix.starts_with("마이너스") {
                s.negative_prefix = "마이너스 ".to_string();
            }
        }
        styles.into_iter().map(|s| (s.name.clone(), s)).collect()
    })
}

/// Whether `name` is a predefined counter style (names compare ASCII case-insensitively).
pub fn is_predefined(name: &str) -> bool {
    predefined().contains_key(&name.to_ascii_lowercase())
}

/// The counter styles a document can use: the predefined ones and its `@counter-style`
/// rules.
#[derive(Debug, Clone, Default)]
pub struct CounterStyleRegistry {
    custom: HashMap<String, CounterStyle>,
}

impl CounterStyleRegistry {
    /// The registry for a set of style sheets (later rules win).
    pub fn from_sheets(sheets: &[&StyleSheet]) -> Self {
        let mut rules: Vec<&CounterStyleRule> = Vec::new();
        for sheet in sheets {
            rules.extend(sheet.counter_styles.iter());
        }
        Self::from_rules(&rules)
    }

    /// The registry for a list of rules in cascade order.
    pub fn from_rules(rules: &[&CounterStyleRule]) -> Self {
        let mut by_name: HashMap<String, &CounterStyleRule> = HashMap::new();
        for r in rules {
            by_name.insert(canonical_name(&r.name), r);
        }
        let mut reg = Self::default();
        let names: Vec<String> = by_name.keys().cloned().collect();
        for name in names {
            let mut visiting = Vec::new();
            if let Some(style) = resolve_rule(&name, &by_name, &mut visiting) {
                reg.custom.insert(name, style);
            }
        }
        reg
    }

    /// Whether the registry has no `@counter-style` rules.
    pub fn is_empty(&self) -> bool {
        self.custom.is_empty()
    }

    /// The style named `name`, or `None` when it does not exist.
    pub fn get(&self, name: &str) -> Option<&CounterStyle> {
        let key = canonical_name(name);
        self.custom.get(&key).or_else(|| predefined().get(&key))
    }

    /// The style named `name`, falling back to `decimal` for unknown names (§3).
    pub fn get_or_decimal(&self, name: &str) -> &CounterStyle {
        self.get(name).unwrap_or_else(|| &predefined()["decimal"])
    }

    /// The style for a name, including the anonymous styles that `symbols()` makes (whose
    /// name is the function's canonical text).
    fn style_for(&self, name: &str) -> std::borrow::Cow<'_, CounterStyle> {
        if name.starts_with("symbols(")
            && let Some(style) = anonymous_style(name)
        {
            return std::borrow::Cow::Owned(style);
        }
        std::borrow::Cow::Borrowed(self.get_or_decimal(name))
    }

    /// Generates the representation of `value` (§3.1 "generate a counter representation"):
    /// the fallback style is used out of range, then the negative sign and padding.
    pub fn representation(&self, name: &str, value: i64) -> String {
        let start = self.style_for(name);
        let mut style: &CounterStyle = &start;
        for _ in 0..16 {
            if style.in_range(value) {
                let neg = value < 0 && style.uses_negative();
                let abs = if neg { value.checked_neg().unwrap_or(i64::MAX) } else { value };
                if let Some(mut rep) = style.initial_representation(abs) {
                    let count = rep.chars().count();
                    let neg_len = if neg { style.negative_prefix.chars().count() + style.negative_suffix.chars().count() } else { 0 };
                    if style.pad_length > count + neg_len && !style.pad_symbol.is_empty() {
                        let pad = style.pad_symbol.repeat((style.pad_length - count - neg_len).min(64));
                        rep = pad + &rep;
                    }
                    if neg {
                        rep = format!("{}{rep}{}", style.negative_prefix, style.negative_suffix);
                    }
                    return rep;
                }
            }
            let next = self.get_or_decimal(&style.fallback);
            if std::ptr::eq(next, style) {
                break;
            }
            style = next;
        }
        value.to_string()
    }

    /// The text of a list marker for `value` in style `name`: prefix, representation and
    /// suffix (CSS Lists 3 §3.4).
    pub fn marker_text(&self, name: &str, value: i64) -> String {
        let style = self.style_for(name);
        format!("{}{}{}", style.prefix, self.representation(name, value), style.suffix)
    }
}

/// The anonymous counter style of a `symbols()` function (CSS Counter Styles 3 §5): its
/// own system and symbols, an empty prefix, a space suffix and `decimal` as the fallback.
/// `fixed` starts at 1.
pub fn anonymous_style(name: &str) -> Option<CounterStyle> {
    use crate::lists::SymbolsType;
    let (ty, symbols) = crate::lists::parse_symbols_name(name)?;
    let system = match ty {
        SymbolsType::Cyclic => System::Cyclic,
        SymbolsType::Numeric => System::Numeric,
        SymbolsType::Alphabetic => System::Alphabetic,
        SymbolsType::Symbolic => System::Symbolic,
        SymbolsType::Fixed => System::Fixed(1),
    };
    let mut style = CounterStyle::new(name, system);
    style.symbols = symbols;
    style.suffix = " ".to_string();
    Some(style)
}

/// Predefined names are matched ASCII case-insensitively; author names are case-sensitive.
fn canonical_name(name: &str) -> String {
    let low = name.to_ascii_lowercase();
    if predefined().contains_key(&low) { low } else { name.to_string() }
}

/// Builds the style of one `@counter-style` rule, following `extends` (§3.1.7).
fn resolve_rule(
    name: &str,
    rules: &HashMap<String, &CounterStyleRule>,
    visiting: &mut Vec<String>,
) -> Option<CounterStyle> {
    let rule = rules.get(name)?;
    if visiting.iter().any(|v| v == name) || visiting.len() > 32 {
        // An `extends` cycle: every style in it is treated as extending decimal.
        return None;
    }
    visiting.push(name.to_string());
    let system = desc(rule, "system");
    let mut style = match system {
        Some([CounterStyleToken::Ident(k), CounterStyleToken::Ident(base)]) if k.eq_ignore_ascii_case("extends") => {
            let base_name = canonical_name(base);
            // `extends` of a reserved or unknown style uses decimal.
            let mut base_style = if base_name != name && rules.contains_key(&base_name) {
                resolve_rule(&base_name, rules, visiting).unwrap_or_else(|| predefined()["decimal"].clone())
            } else {
                predefined().get(&base_name).cloned().unwrap_or_else(|| predefined()["decimal"].clone())
            };
            base_style.name = name.to_string();
            apply_descriptors(&mut base_style, rule, true);
            base_style
        }
        _ => {
            let sys = parse_system(system)?;
            let mut s = CounterStyle::new(name, sys);
            if !apply_descriptors(&mut s, rule, false) {
                visiting.pop();
                return None;
            }
            s
        }
    };
    style.name = name.to_string();
    visiting.pop();
    Some(style)
}

fn parse_system(tokens: Option<&[CounterStyleToken]>) -> Option<System> {
    use CounterStyleToken as T;
    Some(match tokens {
        None => System::Symbolic,
        Some([T::Ident(k)]) => match k.to_ascii_lowercase().as_str() {
            "cyclic" => System::Cyclic,
            "numeric" => System::Numeric,
            "alphabetic" => System::Alphabetic,
            "symbolic" => System::Symbolic,
            "additive" => System::Additive,
            "fixed" => System::Fixed(1),
            _ => return None,
        },
        Some([T::Ident(k), T::Int(n)]) if k.eq_ignore_ascii_case("fixed") => System::Fixed(*n),
        _ => return None,
    })
}

/// The values of the last *valid* declaration of a descriptor: an invalid one is dropped
/// at parse time, so it never hides an earlier good one (CSS Syntax 3 §5.4.4).
fn desc<'r>(rule: &'r CounterStyleRule, name: &str) -> Option<&'r [CounterStyleToken]> {
    rule.descriptors
        .iter()
        .rev()
        .filter(|(n, _)| n == name)
        .map(|(_, v)| v.as_slice())
        .find(|v| descriptor_valid(name, v))
}

fn descriptor_valid(name: &str, vals: &[CounterStyleToken]) -> bool {
    use CounterStyleToken as T;
    let ident = |t: &T, w: &str| matches!(t, T::Ident(i) if i.eq_ignore_ascii_case(w));
    match name {
        "system" => match vals {
            [T::Ident(k), T::Ident(base)] if k.eq_ignore_ascii_case("extends") => !is_css_wide(base) && !base.eq_ignore_ascii_case("none"),
            _ => parse_system(Some(vals)).is_some(),
        },
        "symbols" => !vals.is_empty() && vals.iter().all(|t| symbol_text(t).is_some()),
        "additive-symbols" => {
            let mut last: Option<i64> = None;
            !vals.is_empty()
                && vals.split(|t| *t == T::Comma).all(|g| match g {
                    [T::Int(w), sym] | [sym, T::Int(w)] if *w >= 0 && symbol_text(sym).is_some() => {
                        let ok = last.is_none_or(|l| *w < l);
                        last = Some(*w);
                        ok
                    }
                    _ => false,
                })
        }
        "negative" => matches!(vals.len(), 1 | 2) && vals.iter().all(|t| symbol_text(t).is_some()),
        "prefix" | "suffix" => matches!(vals, [v] if symbol_text(v).is_some()),
        "range" => {
            matches!(vals, [a] if ident(a, "auto"))
                || vals.split(|t| *t == T::Comma).all(|g| {
                    let bound = |t: &T, low: bool| match t {
                        T::Int(n) => Some(*n),
                        T::Ident(i) if i.eq_ignore_ascii_case("infinite") => Some(if low { i64::MIN } else { i64::MAX }),
                        _ => None,
                    };
                    matches!(g, [a, b] if matches!((bound(a, true), bound(b, false)), (Some(lo), Some(hi)) if lo <= hi))
                })
        }
        "pad" => matches!(vals, [T::Int(n), sym] | [sym, T::Int(n)] if *n >= 0 && symbol_text(sym).is_some()),
        "fallback" => matches!(vals, [T::Ident(f)] if !is_css_wide(f) && !f.eq_ignore_ascii_case("none")),
        _ => true,
    }
}

/// CSS-wide keywords, which can't name a symbol or a counter style.
fn is_css_wide(word: &str) -> bool {
    ["inherit", "initial", "unset", "default", "revert", "revert-layer"].iter().any(|k| k.eq_ignore_ascii_case(word))
}

fn symbol_text(t: &CounterStyleToken) -> Option<String> {
    match t {
        CounterStyleToken::Ident(s) if is_css_wide(s) => None,
        CounterStyleToken::Str(s) | CounterStyleToken::Ident(s) => Some(s.clone()),
        // Image symbols are drawn as their alternative: an empty string here.
        CounterStyleToken::Image(_) => Some(String::new()),
        _ => None,
    }
}

/// Applies a rule's descriptors. Returns false when the rule is invalid for its system
/// (§3.1: too few symbols for the algorithm).
fn apply_descriptors(style: &mut CounterStyle, rule: &CounterStyleRule, extended: bool) -> bool {
    use CounterStyleToken as T;
    if !extended {
        if let Some(vals) = desc(rule, "symbols") {
            let syms: Option<Vec<String>> = vals.iter().map(symbol_text).collect();
            if let Some(syms) = syms {
                style.symbols = syms;
            }
        }
        if let Some(vals) = desc(rule, "additive-symbols") {
            let mut tuples = Vec::new();
            for group in vals.split(|t| *t == T::Comma) {
                match group {
                    [T::Int(w), sym] | [sym, T::Int(w)] if *w >= 0 => {
                        if let Some(s) = symbol_text(sym) {
                            tuples.push((*w, s));
                        }
                    }
                    _ => {
                        tuples.clear();
                        break;
                    }
                }
            }
            // Weights must be strictly descending.
            if tuples.windows(2).all(|w| w[0].0 > w[1].0) {
                style.additive = tuples;
            }
        }
        let needed = match style.system {
            System::Cyclic | System::Fixed(_) | System::Symbolic => !style.symbols.is_empty(),
            System::Alphabetic | System::Numeric => style.symbols.len() >= 2,
            System::Additive => !style.additive.is_empty(),
            System::Complex(_) => true,
        };
        if !needed {
            return false;
        }
    }
    if let Some(vals) = desc(rule, "negative") {
        match vals {
            [a] => {
                if let Some(a) = symbol_text(a) {
                    style.negative_prefix = a;
                    style.negative_suffix.clear();
                }
            }
            [a, b] => {
                if let (Some(a), Some(b)) = (symbol_text(a), symbol_text(b)) {
                    style.negative_prefix = a;
                    style.negative_suffix = b;
                }
            }
            _ => {}
        }
    }
    if let Some([v]) = desc(rule, "prefix")
        && let Some(s) = symbol_text(v)
    {
        style.prefix = s;
    }
    if let Some([v]) = desc(rule, "suffix")
        && let Some(s) = symbol_text(v)
    {
        style.suffix = s;
    }
    if let Some(vals) = desc(rule, "range") {
        if let [T::Ident(a)] = vals
            && a.eq_ignore_ascii_case("auto")
        {
            style.range = None;
        } else {
            let mut ranges = Vec::new();
            let mut ok = true;
            for group in vals.split(|t| *t == T::Comma) {
                let bound = |t: &T, low: bool| match t {
                    T::Int(n) => Some(*n),
                    T::Ident(i) if i.eq_ignore_ascii_case("infinite") => Some(if low { i64::MIN } else { i64::MAX }),
                    _ => None,
                };
                match group {
                    [a, b] => match (bound(a, true), bound(b, false)) {
                        (Some(lo), Some(hi)) if lo <= hi => ranges.push((lo, hi)),
                        _ => ok = false,
                    },
                    _ => ok = false,
                }
            }
            if ok && !ranges.is_empty() {
                style.range = Some(ranges);
            }
        }
    }
    if let Some([T::Int(n), sym] | [sym, T::Int(n)]) = desc(rule, "pad")
        && *n >= 0
        && let Some(s) = symbol_text(sym)
    {
        style.pad_length = (*n as usize).min(64);
        style.pad_symbol = s;
    }
    if let Some([T::Ident(f)]) = desc(rule, "fallback") {
        style.fallback = canonical_name(f);
    }
    true
}

/// The shared registry with no author rules.
pub fn default_registry() -> Arc<CounterStyleRegistry> {
    static REG: OnceLock<Arc<CounterStyleRegistry>> = OnceLock::new();
    REG.get_or_init(|| Arc::new(CounterStyleRegistry::default())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rep(name: &str, v: i64) -> String {
        CounterStyleRegistry::default().representation(name, v)
    }

    #[test]
    fn numeric_and_alphabetic_systems() {
        assert_eq!(rep("decimal", 0), "0");
        assert_eq!(rep("decimal", -12), "-12");
        assert_eq!(rep("decimal-leading-zero", 7), "07");
        assert_eq!(rep("decimal-leading-zero", -7), "-7");
        assert_eq!(rep("lower-alpha", 1), "a");
        assert_eq!(rep("lower-alpha", 26), "z");
        assert_eq!(rep("lower-alpha", 27), "aa");
        assert_eq!(rep("upper-latin", 703), "AAA");
        // Out of range values use the fallback (decimal).
        assert_eq!(rep("lower-alpha", 0), "0");
        assert_eq!(rep("lower-alpha", -3), "-3");
        assert_eq!(rep("lower-greek", 3), "γ");
        assert_eq!(rep("arabic-indic", 105), "١٠٥");
    }

    #[test]
    fn additive_systems() {
        assert_eq!(rep("upper-roman", 1994), "MCMXCIV");
        assert_eq!(rep("lower-roman", 4), "iv");
        assert_eq!(rep("lower-roman", 4000), "4000");
        assert_eq!(rep("hebrew", 15), "טו");
        assert_eq!(rep("hebrew", 16), "טז");
        assert_eq!(rep("hebrew", 1234), "א׳רלד");
        assert_eq!(rep("armenian", 2024), "ՍԻԴ");
        assert_eq!(rep("georgian", 19999), "ჵჰშჟთ");
    }

    #[test]
    fn cyclic_and_fixed_systems() {
        assert_eq!(rep("disc", 5), "•");
        assert_eq!(rep("square", -2), "▪");
        assert_eq!(rep("cjk-heavenly-stem", 3), "丙");
        assert_eq!(rep("cjk-heavenly-stem", 11), "11");
    }

    #[test]
    fn complex_cjk_styles() {
        assert_eq!(rep("simp-chinese-informal", 10), "十");
        assert_eq!(rep("simp-chinese-informal", 15), "十五");
        assert_eq!(rep("simp-chinese-informal", 105), "一百零五");
        assert_eq!(rep("simp-chinese-informal", 1001), "一千零一");
        assert_eq!(rep("simp-chinese-informal", 110), "一百一十");
        assert_eq!(rep("simp-chinese-informal", -5), "负五");
        assert_eq!(rep("simp-chinese-formal", 10), "壹拾");
        assert_eq!(rep("trad-chinese-formal", 23), "貳拾參");
        assert_eq!(rep("japanese-informal", 105), "百五");
        assert_eq!(rep("japanese-informal", 1100), "千百");
        assert_eq!(rep("japanese-formal", 11), "壱拾壱");
        assert_eq!(rep("korean-hangul-formal", 15), "일십오");
        assert_eq!(rep("korean-hanja-informal", 15), "十五");
        assert_eq!(rep("simp-chinese-informal", 10000), "一〇〇〇〇");
    }

    #[test]
    fn ethiopic_numbers() {
        assert_eq!(rep("ethiopic-numeric", 1), "፩");
        assert_eq!(rep("ethiopic-numeric", 10), "፲");
        assert_eq!(rep("ethiopic-numeric", 100), "፻");
        assert_eq!(rep("ethiopic-numeric", 78010092), "፸፰፻፩፼፺፪");
        assert_eq!(rep("ethiopic-numeric", 780100000092), "፸፰፻፩፼፼፺፪");
    }

    #[test]
    fn marker_text_adds_prefix_and_suffix() {
        let r = CounterStyleRegistry::default();
        assert_eq!(r.marker_text("decimal", 3), "3. ");
        assert_eq!(r.marker_text("disc", 3), "• ");
        assert_eq!(r.marker_text("cjk-decimal", 12), "一二、");
        assert_eq!(r.marker_text("UPPER-ROMAN", 2), "II. ");
        assert_eq!(r.marker_text("no-such-style", 2), "2. ");
    }

    #[test]
    fn author_rules_extend_and_fall_back() {
        let sheet = nirvana_css::parse_css(
            "@counter-style thumbs { system: cyclic; symbols: '👍' '👎'; suffix: ' '; }
             @counter-style paren { system: extends decimal; prefix: '('; suffix: ') '; }
             @counter-style tiny { system: fixed 5; symbols: a b; fallback: upper-roman; }
             @counter-style pad3 { system: numeric; symbols: '0' '1' '2' '3' '4' '5' '6' '7' '8' '9'; pad: 3 '0'; }
             @counter-style bad { system: alphabetic; symbols: x; }
             @counter-style loop1 { system: extends loop2; }
             @counter-style loop2 { system: extends loop1; }
             @counter-style decimal { system: cyclic; symbols: x; }
             @counter-style neg { system: numeric; symbols: '0' '1'; negative: '(' ')'; range: -10 10; }",
        );
        let r = CounterStyleRegistry::from_sheets(&[&sheet]);
        assert_eq!(r.marker_text("thumbs", 2), "👎 ");
        assert_eq!(r.marker_text("paren", 4), "(4) ");
        assert_eq!(r.representation("tiny", 6), "b");
        assert_eq!(r.representation("tiny", 7), "VII");
        assert_eq!(r.representation("pad3", 7), "007");
        assert_eq!(r.representation("bad", 2), "2");
        assert_eq!(r.representation("loop1", 3), "3");
        assert_eq!(r.representation("decimal", 3), "3");
        assert_eq!(r.representation("neg", -2), "(10)");
        assert_eq!(r.representation("neg", 11), "11");
        // Author names are case-sensitive.
        assert_eq!(r.representation("Thumbs", 1), "1");
    }
}
