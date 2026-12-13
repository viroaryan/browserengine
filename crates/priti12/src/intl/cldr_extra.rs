#![forbid(unsafe_code)]
//! Extended CLDR Locale Data (12 Additional World & Indic Locales),
//! TC39 Stage 4 `Intl.DurationFormat`, and Embedded IANA Timezone Database.
//!
//! Pure safe Rust, zero external dependencies.
//!
//! ## Contents
//! 1. **12 Additional CLDR Locales**:
//!    - South Asian: `ur-PK` (Urdu), `or-IN` (Odia), `as-IN` (Assamese)
//!    - East & Southeast Asian: `ko-KR` (Korean), `vi-VN` (Vietnamese), `th-TH` (Thai), `id-ID` (Indonesian)
//!    - European & Americas: `pt-BR` (Portuguese Brazil), `it-IT` (Italian), `nl-NL` (Dutch),
//!      `tr-TR` (Turkish), `pl-PL` (Polish)
//! 2. **TC39 Stage 4 `Intl.DurationFormat`**:
//!    - Supports all 10 units (`years` through `nanoseconds`), all 4 styles (`long`, `short`,
//!      `narrow`, `digital`), per-unit display (`auto`/`always`), sub-second `fractionalDigits`,
//!      localized unit tables, `format()`, and `formatToParts()`.
//! 3. **Embedded IANA Timezone Database (~64 major global zones)**:
//!    - Standard & DST UTC offsets across Asia, Europe, Americas, Africa, and Oceania.
//!    - Deterministic DST rule evaluator (US/North America, EU, Australia, New Zealand, Chile,
//!      Israel, Egypt, Cuba) plus canonical link alias resolution and transition lookup.

use super::cldr::{GroupingStyle, LocaleData, ParsedLocale, PluralCategory};

// ============================================================================
// PART 1: EXTENDED CLDR LOCALE DATA (12 MAJOR LOCALES)
// ============================================================================

/// Localized day-period strings for a locale (CLDR `dayPeriods`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DayPeriods {
    pub midnight: &'static str,
    pub noon: &'static str,
    pub morning: &'static str,
    pub afternoon: &'static str,
    pub evening: &'static str,
    pub night: &'static str,
    pub am: &'static str,
    pub pm: &'static str,
}

/// Relative-time unit templates (`{0}` is replaced by the formatted magnitude).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelativeUnitForms {
    pub one_future: &'static str,
    pub other_future: &'static str,
    pub one_past: &'static str,
    pub other_past: &'static str,
    pub prev_auto: &'static str,
    pub curr_auto: &'static str,
    pub next_auto: &'static str,
}

/// Complete relative-time table covering all 8 ECMA-402 `RelativeTimeFormat` units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelativeTimeTable {
    pub year: RelativeUnitForms,
    pub quarter: RelativeUnitForms,
    pub month: RelativeUnitForms,
    pub week: RelativeUnitForms,
    pub day: RelativeUnitForms,
    pub hour: RelativeUnitForms,
    pub minute: RelativeUnitForms,
    pub second: RelativeUnitForms,
}

/// Currency symbol and localized display names for a locale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurrencyEntry {
    pub code: &'static str,
    pub symbol: &'static str,
    pub narrow_symbol: &'static str,
    pub display_name_one: &'static str,
    pub display_name_other: &'static str,
}

/// Rich CLDR bundle for one of the 12 extended locales.
#[derive(Clone, Copy, Debug)]
pub struct ExtraLocaleBundle {
    pub core: LocaleData,
    pub native_name: &'static str,
    pub english_name: &'static str,
    pub direction_rtl: bool,
    /// First day of week: `0` = Sunday, `1` = Monday, `6` = Saturday.
    pub first_day_of_week: u8,
    /// Weekend days as `(start_weekday, end_weekday)` where `0` = Sun .. `6` = Sat.
    pub weekend_days: [u8; 2],
    /// Optional native script digits `0..=9`.
    pub script_digits: Option<[char; 10]>,
    pub day_periods: DayPeriods,
    pub relative: RelativeTimeTable,
    pub currencies: &'static [CurrencyEntry],
}

// ----------------------------------------------------------------------------
// Compact number scales for the 12 extended locales

static COMPACT_UR_PK: &[(f64, &str, &str)] = &[
    (1e12, "کھرب", "کھرب"),
    (1e9, "ارب", "ارب"),
    (1e7, "کروڑ", "کروڑ"),
    (1e5, "لاکھ", "لاکھ"),
    (1e3, "ہزار", "ہزار"),
];

static COMPACT_OR_IN: &[(f64, &str, &str)] = &[
    (1e11, "ହଜାର କୋଟି", "ହଜାର କୋଟି"),
    (1e7, "କୋଟି", "କୋଟି"),
    (1e5, "ଲକ୍ଷ", "ଲକ୍ଷ"),
    (1e3, "ହଜାର", "ହଜାର"),
];

static COMPACT_AS_IN: &[(f64, &str, &str)] = &[
    (1e11, "হাজাৰ কোটি", "হাজাৰ কোটি"),
    (1e7, "কোটি", "কোটি"),
    (1e5, "লাখ", "লাখ"),
    (1e3, "হাজাৰ", "হাজাৰ"),
];

static COMPACT_KO_KR: &[(f64, &str, &str)] = &[
    (1e12, "조", "조"),
    (1e8, "억", "억"),
    (1e4, "만", "만"),
    (1e3, "천", "천"),
];

static COMPACT_PT_BR: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}tri", " trilhões"),
    (1e9, "\u{00A0}bi", " bilhões"),
    (1e6, "\u{00A0}mi", " milhões"),
    (1e3, "\u{00A0}mil", " mil"),
];

static COMPACT_IT_IT: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}Bln", " bilioni"),
    (1e9, "\u{00A0}Mld", " miliardi"),
    (1e6, "\u{00A0}Mln", " milioni"),
    (1e3, "\u{00A0}mila", " mila"),
];

static COMPACT_NL_NL: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}bln.", " biljoen"),
    (1e9, "\u{00A0}mld.", " miljard"),
    (1e6, "\u{00A0}mln.", " miljoen"),
    (1e3, "\u{00A0}k", " duizend"),
];

static COMPACT_TR_TR: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}Tn", " trilyon"),
    (1e9, "\u{00A0}Mr", " milyar"),
    (1e6, "\u{00A0}Mn", " milyon"),
    (1e3, "\u{00A0}B", " bin"),
];

static COMPACT_VI_VN: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}NT", " nghìn tỷ"),
    (1e9, "\u{00A0}T", " tỷ"),
    (1e6, "\u{00A0}Tr", " triệu"),
    (1e3, "\u{00A0}N", " nghìn"),
];

static COMPACT_TH_TH: &[(f64, &str, &str)] = &[
    (1e12, "ล้านล้าน", "ล้านล้าน"),
    (1e9, "พันล้าน", "พันล้าน"),
    (1e6, "ล้าน", "ล้าน"),
    (1e5, "แสน", "แสน"),
    (1e4, "หมื่น", "หมื่น"),
    (1e3, "พัน", "พัน"),
];

static COMPACT_ID_ID: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}T", " triliun"),
    (1e9, "\u{00A0}M", " miliar"),
    (1e6, "\u{00A0}jt", " juta"),
    (1e3, "\u{00A0}rb", " ribu"),
];

static COMPACT_PL_PL: &[(f64, &str, &str)] = &[
    (1e12, "\u{00A0}bln", " bilionów"),
    (1e9, "\u{00A0}mld", " miliardów"),
    (1e6, "\u{00A0}mln", " milionów"),
    (1e3, "\u{00A0}tys.", " tysięcy"),
];

// ----------------------------------------------------------------------------
// Per-locale currency tables

static CURRENCIES_UR_PK: &[CurrencyEntry] = &[
    CurrencyEntry { code: "PKR", symbol: "Rs", narrow_symbol: "Rs", display_name_one: "پاکستانی روپیہ", display_name_other: "پاکستانی روپے" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "بھارتی روپیہ", display_name_other: "بھارتی روپے" },
    CurrencyEntry { code: "USD", symbol: "$", narrow_symbol: "$", display_name_one: "امریکی ڈالر", display_name_other: "امریکی ڈالر" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "یورو", display_name_other: "یورو" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "برطانوی پاؤنڈ", display_name_other: "برطانوی پاؤنڈ" },
    CurrencyEntry { code: "SAR", symbol: "SAR", narrow_symbol: "﷼", display_name_one: "سعودی ریال", display_name_other: "سعودی ریال" },
    CurrencyEntry { code: "AED", symbol: "AED", narrow_symbol: "د.إ", display_name_one: "متحدہ عرب اماراتی درہم", display_name_other: "متحدہ عرب اماراتی درہم" },
];

static CURRENCIES_OR_IN: &[CurrencyEntry] = &[
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "ଭାରତୀୟ ଟଙ୍କା", display_name_other: "ଭାରତୀୟ ଟଙ୍କା" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "ଆମେରିକୀୟ ଡଲାର", display_name_other: "ଆମେରିକୀୟ ଡଲାର" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "ୟୁରୋ", display_name_other: "ୟୁରୋ" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "ବ୍ରିଟିଶ୍ ପାଉଣ୍ଡ", display_name_other: "ବ୍ରିଟିଶ୍ ପାଉଣ୍ଡ" },
    CurrencyEntry { code: "JPY", symbol: "¥", narrow_symbol: "¥", display_name_one: "ଜାପାନୀ ୟେନ୍", display_name_other: "ଜାପାନୀ ୟେନ୍" },
];

static CURRENCIES_AS_IN: &[CurrencyEntry] = &[
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "ভাৰতীয় টকা", display_name_other: "ভাৰতীয় টকা" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "আমেৰিকান ডলাৰ", display_name_other: "আমেৰিকান ডলাৰ" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "ইউৰো", display_name_other: "ইউৰো" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "ব্ৰিটিছ পাউণ্ড", display_name_other: "ব্ৰিটিছ পাউণ্ড" },
    CurrencyEntry { code: "JPY", symbol: "¥", narrow_symbol: "¥", display_name_one: "জাপানী য়েন", display_name_other: "জাপানী য়েন" },
];

static CURRENCIES_KO_KR: &[CurrencyEntry] = &[
    CurrencyEntry { code: "KRW", symbol: "₩", narrow_symbol: "₩", display_name_one: "대한민국 원", display_name_other: "대한민국 원" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "미국 달러", display_name_other: "미국 달러" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "유로", display_name_other: "유로" },
    CurrencyEntry { code: "JPY", symbol: "¥", narrow_symbol: "¥", display_name_one: "일본 엔화", display_name_other: "일본 엔화" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "인도 루피", display_name_other: "인도 루피" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "영국령 파운드 스털링", display_name_other: "영국령 파운드 스털링" },
];

static CURRENCIES_PT_BR: &[CurrencyEntry] = &[
    CurrencyEntry { code: "BRL", symbol: "R$", narrow_symbol: "R$", display_name_one: "real brasileiro", display_name_other: "reais brasileiros" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "dólar americano", display_name_other: "dólares americanos" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "euro", display_name_other: "euros" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "libra esterlina", display_name_other: "libras esterlinas" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "rupia indiana", display_name_other: "rupias indianas" },
    CurrencyEntry { code: "JPY", symbol: "JP¥", narrow_symbol: "¥", display_name_one: "iene japonês", display_name_other: "ienes japoneses" },
];

static CURRENCIES_IT_IT: &[CurrencyEntry] = &[
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "euro", display_name_other: "euro" },
    CurrencyEntry { code: "USD", symbol: "USD", narrow_symbol: "$", display_name_one: "dollaro statunitense", display_name_other: "dollari statunitensi" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "sterlina britannica", display_name_other: "sterline britanniche" },
    CurrencyEntry { code: "CHF", symbol: "CHF", narrow_symbol: "CHF", display_name_one: "franco svizzero", display_name_other: "franchi svizzeri" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "rupia indiana", display_name_other: "rupie indiane" },
    CurrencyEntry { code: "JPY", symbol: "JPY", narrow_symbol: "¥", display_name_one: "yen giapponese", display_name_other: "yen giapponesi" },
];

static CURRENCIES_NL_NL: &[CurrencyEntry] = &[
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "euro", display_name_other: "euro" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "Amerikaanse dollar", display_name_other: "Amerikaanse dollar" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "Brits pond", display_name_other: "Brits pond" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "Indiase roepie", display_name_other: "Indiase roepie" },
    CurrencyEntry { code: "JPY", symbol: "JP¥", narrow_symbol: "¥", display_name_one: "Japanse yen", display_name_other: "Japanse yen" },
];

static CURRENCIES_TR_TR: &[CurrencyEntry] = &[
    CurrencyEntry { code: "TRY", symbol: "₺", narrow_symbol: "₺", display_name_one: "Türk lirası", display_name_other: "Türk lirası" },
    CurrencyEntry { code: "USD", symbol: "$", narrow_symbol: "$", display_name_one: "ABD doları", display_name_other: "ABD doları" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "euro", display_name_other: "euro" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "İngiliz sterlini", display_name_other: "İngiliz sterlini" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "Hindistan rupisi", display_name_other: "Hindistan rupisi" },
];

static CURRENCIES_VI_VN: &[CurrencyEntry] = &[
    CurrencyEntry { code: "VND", symbol: "₫", narrow_symbol: "₫", display_name_one: "Đồng Việt Nam", display_name_other: "Đồng Việt Nam" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "Đô la Mỹ", display_name_other: "Đô la Mỹ" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "Euro", display_name_other: "Euro" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "Bảng Anh", display_name_other: "Bảng Anh" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "Rupee Ấn Độ", display_name_other: "Rupee Ấn Độ" },
    CurrencyEntry { code: "JPY", symbol: "JP¥", narrow_symbol: "¥", display_name_one: "Yên Nhật", display_name_other: "Yên Nhật" },
];

static CURRENCIES_TH_TH: &[CurrencyEntry] = &[
    CurrencyEntry { code: "THB", symbol: "฿", narrow_symbol: "฿", display_name_one: "บาทไทย", display_name_other: "บาทไทย" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "ดอลลาร์สหรัฐ", display_name_other: "ดอลลาร์สหรัฐ" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "ยูโร", display_name_other: "ยูโร" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "ปอนด์สเตอร์ลิง", display_name_other: "ปอนด์สเตอร์ลิง" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "รูปีอินเดีย", display_name_other: "รูปีอินเดีย" },
    CurrencyEntry { code: "JPY", symbol: "¥", narrow_symbol: "¥", display_name_one: "เยนญี่ปุ่น", display_name_other: "เยนญี่ปุ่น" },
];

static CURRENCIES_ID_ID: &[CurrencyEntry] = &[
    CurrencyEntry { code: "IDR", symbol: "Rp", narrow_symbol: "Rp", display_name_one: "Rupiah Indonesia", display_name_other: "Rupiah Indonesia" },
    CurrencyEntry { code: "USD", symbol: "US$", narrow_symbol: "$", display_name_one: "Dolar Amerika Serikat", display_name_other: "Dolar Amerika Serikat" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "Euro", display_name_other: "Euro" },
    CurrencyEntry { code: "GBP", symbol: "£", narrow_symbol: "£", display_name_one: "Pound Inggris", display_name_other: "Pound Inggris" },
    CurrencyEntry { code: "INR", symbol: "₹", narrow_symbol: "₹", display_name_one: "Rupee India", display_name_other: "Rupee India" },
    CurrencyEntry { code: "SGD", symbol: "SGD", narrow_symbol: "$", display_name_one: "Dolar Singapura", display_name_other: "Dolar Singapura" },
];

static CURRENCIES_PL_PL: &[CurrencyEntry] = &[
    CurrencyEntry { code: "PLN", symbol: "zł", narrow_symbol: "zł", display_name_one: "złoty polski", display_name_other: "złotych polskich" },
    CurrencyEntry { code: "EUR", symbol: "€", narrow_symbol: "€", display_name_one: "euro", display_name_other: "euro" },
    CurrencyEntry { code: "USD", symbol: "USD", narrow_symbol: "$", display_name_one: "dolar amerykański", display_name_other: "dolarów amerykańskich" },
    CurrencyEntry { code: "GBP", symbol: "GBP", narrow_symbol: "£", display_name_one: "funt szterling", display_name_other: "funtów szterlingów" },
    CurrencyEntry { code: "INR", symbol: "INR", narrow_symbol: "₹", display_name_one: "rupia indyjska", display_name_other: "rupii indyjskich" },
];

// ----------------------------------------------------------------------------
// The 12 Embedded CLDR Extended Locales

pub static EXTRA_LOCALES: [ExtraLocaleBundle; 12] = [
    // 1. ur-PK (Urdu - Pakistan)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "ur-PK",
            language: "ur",
            script: "Arab",
            region: "PK",
            default_numbering: "latn",
            decimal_sep: ".",
            group_sep: ",",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "PKR",
            currency_prefix: true,
            currency_space: true,
            default_hour12: true,
            compact_scales: COMPACT_UR_PK,
            months_long: [
                "جنوری", "فروری", "مارچ", "اپریل", "مئی", "جون",
                "جولائی", "اگست", "ستمبر", "اکتوبر", "نومبر", "دسمبر",
            ],
            months_short: [
                "جنوری", "فروری", "مارچ", "اپریل", "مئی", "جون",
                "جولائی", "اگست", "ستمبر", "اکتوبر", "نومبر", "دسمبر",
            ],
            months_narrow: ["ج", "ف", "م", "ا", "م", "ج", "ج", "ا", "س", "ا", "ن", "د"],
            weekdays_long: ["اتوار", "پیر", "منگل", "بدھ", "جمعرات", "جمعہ", "ہفتہ"],
            weekdays_short: ["اتوار", "پیر", "منگل", "بدھ", "جمعرات", "جمعہ", "ہفتہ"],
            weekdays_narrow: ["ا", "پ", "م", "ب", "ج", "ج", "ہ"],
            am_pm: ["صبح", "شام"],
            eras_short: ["قبل مسیح", "عیسوی"],
            date_order: "dmy",
            date_sep: "/",
            list_and: " اور ",
            list_or: " یا ",
            list_sep: "، ",
            list_two_and: " اور ",
            list_two_or: " یا ",
        },
        native_name: "اردو (پاکستان)",
        english_name: "Urdu (Pakistan)",
        direction_rtl: true,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: Some(['۰', '۱', '۲', '۳', '۴', '۵', '۶', '۷', '۸', '۹']),
        day_periods: DayPeriods {
            midnight: "آدھی رات",
            noon: "دوپہر",
            morning: "صبح",
            afternoon: "دوپہر",
            evening: "شام",
            night: "رات",
            am: "AM",
            pm: "PM",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "{0} سال میں",
                other_future: "{0} سالوں میں",
                one_past: "{0} سال قبل",
                other_past: "{0} سال قبل",
                prev_auto: "پچھلے سال",
                curr_auto: "اس سال",
                next_auto: "اگلے سال",
            },
            quarter: RelativeUnitForms {
                one_future: "{0} سہ ماہی میں",
                other_future: "{0} سہ ماہیوں میں",
                one_past: "{0} سہ ماہی قبل",
                other_past: "{0} سہ ماہی قبل",
                prev_auto: "پچھلی سہ ماہی",
                curr_auto: "اس سہ ماہی",
                next_auto: "اگلی سہ ماہی",
            },
            month: RelativeUnitForms {
                one_future: "{0} مہینے میں",
                other_future: "{0} مہینوں میں",
                one_past: "{0} مہینے قبل",
                other_past: "{0} مہینوں قبل",
                prev_auto: "پچھلے مہینے",
                curr_auto: "اس مہینے",
                next_auto: "اگلے مہینے",
            },
            week: RelativeUnitForms {
                one_future: "{0} ہفتے میں",
                other_future: "{0} ہفتوں میں",
                one_past: "{0} ہفتے قبل",
                other_past: "{0} ہفتوں قبل",
                prev_auto: "پچھلے ہفتے",
                curr_auto: "اس ہفتے",
                next_auto: "اگلے ہفتے",
            },
            day: RelativeUnitForms {
                one_future: "{0} دن میں",
                other_future: "{0} دنوں میں",
                one_past: "{0} دن قبل",
                other_past: "{0} دن قبل",
                prev_auto: "گزشتہ کل",
                curr_auto: "آج",
                next_auto: "آنے والا کل",
            },
            hour: RelativeUnitForms {
                one_future: "{0} گھنٹے میں",
                other_future: "{0} گھنٹوں میں",
                one_past: "{0} گھنٹے قبل",
                other_past: "{0} گھنٹوں قبل",
                prev_auto: "پچھلا گھنٹہ",
                curr_auto: "اس گھنٹے",
                next_auto: "اگلا گھنٹہ",
            },
            minute: RelativeUnitForms {
                one_future: "{0} منٹ میں",
                other_future: "{0} منٹوں میں",
                one_past: "{0} منٹ قبل",
                other_past: "{0} منٹ قبل",
                prev_auto: "پچھلا منٹ",
                curr_auto: "اس منٹ",
                next_auto: "اگلا منٹ",
            },
            second: RelativeUnitForms {
                one_future: "{0} سیکنڈ میں",
                other_future: "{0} سیکنڈوں میں",
                one_past: "{0} سیکنڈ قبل",
                other_past: "{0} سیکنڈ قبل",
                prev_auto: "پچھلا سیکنڈ",
                curr_auto: "ابھی",
                next_auto: "اگلا سیکنڈ",
            },
        },
        currencies: CURRENCIES_UR_PK,
    },
    // 2. or-IN (Odia - India)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "or-IN",
            language: "or",
            script: "Orya",
            region: "IN",
            default_numbering: "latn",
            decimal_sep: ".",
            group_sep: ",",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Indian,
            default_currency: "INR",
            currency_prefix: true,
            currency_space: false,
            default_hour12: true,
            compact_scales: COMPACT_OR_IN,
            months_long: [
                "ଜାନୁଆରୀ", "ଫେବୃଆରୀ", "ମାର୍ଚ୍ଚ", "ଅପ୍ରେଲ", "ମଇ", "ଜୁନ",
                "ଜୁଲାଇ", "ଅଗଷ୍ଟ", "ସେପ୍ଟେମ୍ବର", "ଅକ୍ଟୋବର", "ନଭେମ୍ବର", "ଡିସେମ୍ବର",
            ],
            months_short: [
                "ଜାନୁ", "ଫେବୃ", "ମାର୍ଚ୍ଚ", "ଅପ୍ରେଲ", "ମଇ", "ଜୁନ",
                "ଜୁଲାଇ", "ଅଗଷ୍ଟ", "ସେପ୍ଟେ", "ଅକ୍ଟୋ", "ନଭେ", "ଡିସେ",
            ],
            months_narrow: ["ଜା", "ଫେ", "ମା", "ଅ", "ମ", "ଜୁ", "ଜୁ", "ଅ", "ସେ", "ଅ", "ନ", "ଡି"],
            weekdays_long: ["ରବିବାର", "ସୋମବାର", "ମଙ୍ଗଳବାର", "ବୁଧବାର", "ଗୁରୁବାର", "ଶୁକ୍ରବାର", "ଶନିବାର"],
            weekdays_short: ["ରବି", "ସୋମ", "ମଙ୍ଗଳ", "ବୁଧ", "ଗୁରୁ", "ଶୁକ୍ର", "ଶନି"],
            weekdays_narrow: ["ର", "ସୋ", "ମ", "ବୁ", "ଗୁ", "ଶୁ", "ଶ"],
            am_pm: ["AM", "PM"],
            eras_short: ["ଖ୍ରୀ.ପୂ.", "ଖ୍ରୀ.ଅ."],
            date_order: "dmy",
            date_sep: "-",
            list_and: " ଏବଂ ",
            list_or: " କିମ୍ବା ",
            list_sep: ", ",
            list_two_and: " ଏବଂ ",
            list_two_or: " କିମ୍ବା ",
        },
        native_name: "ଓଡ଼ିଆ (ଭାରତ)",
        english_name: "Odia (India)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [0, 0],
        script_digits: Some(['୦', '୧', '୨', '୩', '୪', '୫', '୬', '୭', '୮', '୯']),
        day_periods: DayPeriods {
            midnight: "ମଧ୍ୟରାତ୍ରି",
            noon: "ମଧ୍ୟାହ୍ନ",
            morning: "ସକାଳ",
            afternoon: "ଅପରାହ୍ନ",
            evening: "ସନ୍ଧ୍ୟା",
            night: "ରାତି",
            am: "ପୂର୍ବାହ୍ନ",
            pm: "ଅପରାହ୍ନ",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "{0} ବର୍ଷରେ",
                other_future: "{0} ବର୍ଷରେ",
                one_past: "{0} ବର୍ଷ ପୂର୍ବେ",
                other_past: "{0} ବର୍ଷ ପୂର୍ବେ",
                prev_auto: "ଗତ ବର୍ଷ",
                curr_auto: "ଏହି ବର୍ଷ",
                next_auto: "ଆସନ୍ତା ବର୍ଷ",
            },
            quarter: RelativeUnitForms {
                one_future: "{0} ତ୍ରୈମାସରେ",
                other_future: "{0} ତ୍ରୈମାସରେ",
                one_past: "{0} ତ୍ରୈମାସ ପୂର୍ବେ",
                other_past: "{0} ତ୍ରୈମାସ ପୂର୍ବେ",
                prev_auto: "ଗତ ତ୍ରୈମାସ",
                curr_auto: "ଏହି ତ୍ରୈମାସ",
                next_auto: "ଆସନ୍ତା ତ୍ରୈମାସ",
            },
            month: RelativeUnitForms {
                one_future: "{0} ମାସରେ",
                other_future: "{0} ମାସରେ",
                one_past: "{0} ମାସ ପୂର୍ବେ",
                other_past: "{0} ମାସ ପୂର୍ବେ",
                prev_auto: "ଗତ ମାସ",
                curr_auto: "ଏହି ମାସ",
                next_auto: "ଆସନ୍ତା ମାସ",
            },
            week: RelativeUnitForms {
                one_future: "{0} ସପ୍ତାହରେ",
                other_future: "{0} ସପ୍ତାହରେ",
                one_past: "{0} ସପ୍ତାହ ପୂର୍ବେ",
                other_past: "{0} ସପ୍ତାହ ପୂର୍ବେ",
                prev_auto: "ଗତ ସପ୍ତାହ",
                curr_auto: "ଏହି ସପ୍ତାହ",
                next_auto: "ଆସନ୍ତା ସପ୍ତାହ",
            },
            day: RelativeUnitForms {
                one_future: "{0} ଦିନରେ",
                other_future: "{0} ଦିନରେ",
                one_past: "{0} ଦିନ ପୂର୍ବେ",
                other_past: "{0} ଦିନ ପୂର୍ବେ",
                prev_auto: "ଗତକାଲି",
                curr_auto: "ଆଜି",
                next_auto: "ଆସନ୍ତାକାଲି",
            },
            hour: RelativeUnitForms {
                one_future: "{0} ଘଣ୍ଟାରେ",
                other_future: "{0} ଘଣ୍ଟାରେ",
                one_past: "{0} ଘଣ୍ଟା ପୂର୍ବେ",
                other_past: "{0} ଘଣ୍ଟା ପୂର୍ବେ",
                prev_auto: "ଗତ ଘଣ୍ଟା",
                curr_auto: "ଏହି ଘଣ୍ଟା",
                next_auto: "ଆସନ୍ତା ଘଣ୍ଟା",
            },
            minute: RelativeUnitForms {
                one_future: "{0} ମିନିଟରେ",
                other_future: "{0} ମିନିଟରେ",
                one_past: "{0} ମିନିଟ୍ ପୂର୍ବେ",
                other_past: "{0} ମିନିଟ୍ ପୂର୍ବେ",
                prev_auto: "ଗତ ମିନିଟ୍",
                curr_auto: "ଏହି ମିନିଟ୍",
                next_auto: "ଆସନ୍ତା ମିନିଟ୍",
            },
            second: RelativeUnitForms {
                one_future: "{0} ସେକେଣ୍ଡରେ",
                other_future: "{0} ସେକେଣ୍ଡରେ",
                one_past: "{0} ସେକେଣ୍ଡ ପୂର୍ବେ",
                other_past: "{0} ସେକେଣ୍ଡ ପୂର୍ବେ",
                prev_auto: "ଗତ ସେକେଣ୍ଡ",
                curr_auto: "ବର୍ତ୍ତମାନ",
                next_auto: "ଆସନ୍ତା ସେକେଣ୍ଡ",
            },
        },
        currencies: CURRENCIES_OR_IN,
    },
    // 3. as-IN (Assamese - India)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "as-IN",
            language: "as",
            script: "Beng",
            region: "IN",
            default_numbering: "beng",
            decimal_sep: ".",
            group_sep: ",",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Indian,
            default_currency: "INR",
            currency_prefix: true,
            currency_space: true,
            default_hour12: true,
            compact_scales: COMPACT_AS_IN,
            months_long: [
                "জানুৱাৰী", "ফেব্ৰুৱাৰী", "মাৰ্চ", "এপ্ৰিল", "মে’", "জুন",
                "জুলাই", "আগষ্ট", "ছেপ্টেম্বৰ", "অক্টোবৰ", "নৱেম্বৰ", "ডিচেম্বৰ",
            ],
            months_short: [
                "জানু", "ফেব্ৰু", "মাৰ্চ", "এপ্ৰিল", "মে’", "জুন",
                "জুলাই", "আগ", "ছেপ্ট", "অক্টো", "নৱে", "ডিচে",
            ],
            months_narrow: ["জা", "ফে", "মা", "এ", "মে", "জু", "জু", "আ", "ছে", "অ", "ন", "ডি"],
            weekdays_long: ["দেওবাৰ", "সোমবাৰ", "মঙ্গলবাৰ", "বুধবাৰ", "বৃহস্পতিবাৰ", "শুক্ৰবাৰ", "শনিবাৰ"],
            weekdays_short: ["দেও", "সোম", "মঙ্গল", "বুধ", "বৃহ", "শুক্ৰ", "শনি"],
            weekdays_narrow: ["দে", "সো", "ম", "বু", "বৃ", "শু", "শ"],
            am_pm: ["পূৰ্বাহ্ন", "অপৰাহ্ন"],
            eras_short: ["খ্ৰী.পূ.", "খ্ৰী."],
            date_order: "dmy",
            date_sep: "-",
            list_and: " আৰু ",
            list_or: " বা ",
            list_sep: ", ",
            list_two_and: " আৰু ",
            list_two_or: " বা ",
        },
        native_name: "অসমীয়া (ভাৰত)",
        english_name: "Assamese (India)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [0, 0],
        script_digits: Some(['০', '১', '২', '৩', '৪', '৫', '৬', '৭', '৮', '৯']),
        day_periods: DayPeriods {
            midnight: "মাজনিশা",
            noon: "দুপৰীয়া",
            morning: "ৰাতিপুৱা",
            afternoon: "আবেলি",
            evening: "সন্ধিয়া",
            night: "ৰাতি",
            am: "পূৰ্বাহ্ন",
            pm: "অপৰাহ্ন",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "{0} বছৰত",
                other_future: "{0} বছৰত",
                one_past: "{0} বছৰ পূৰ্বে",
                other_past: "{0} বছৰ পূৰ্বে",
                prev_auto: "যোৱা বছৰ",
                curr_auto: "এই বছৰ",
                next_auto: "অহা বছৰ",
            },
            quarter: RelativeUnitForms {
                one_future: "{0} তিনিমাহত",
                other_future: "{0} তিনিমাহত",
                one_past: "{0} তিনিমাহ পূৰ্বে",
                other_past: "{0} তিনিমাহ পূৰ্বে",
                prev_auto: "যোৱা তিনিমাহ",
                curr_auto: "এই তিনিমাহ",
                next_auto: "অহা তিনিমাহ",
            },
            month: RelativeUnitForms {
                one_future: "{0} মাহত",
                other_future: "{0} মাহত",
                one_past: "{0} মাহ পূৰ্বে",
                other_past: "{0} মাহ পূৰ্বে",
                prev_auto: "যোৱা মাহ",
                curr_auto: "এই মাহ",
                next_auto: "অহা মাহ",
            },
            week: RelativeUnitForms {
                one_future: "{0} সপ্তাহত",
                other_future: "{0} সপ্তাহত",
                one_past: "{0} সপ্তাহ পূৰ্বে",
                other_past: "{0} সপ্তাহ পূৰ্বে",
                prev_auto: "যোৱা সপ্তাহ",
                curr_auto: "এই সপ্তাহ",
                next_auto: "অহা সপ্তাহ",
            },
            day: RelativeUnitForms {
                one_future: "{0} দিনত",
                other_future: "{0} দিনত",
                one_past: "{0} দিন পূৰ্বে",
                other_past: "{0} দিন পূৰ্বে",
                prev_auto: "কালি",
                curr_auto: "আজি",
                next_auto: "কাইলৈ",
            },
            hour: RelativeUnitForms {
                one_future: "{0} ঘণ্টাত",
                other_future: "{0} ঘণ্টাত",
                one_past: "{0} ঘণ্টা পূৰ্বে",
                other_past: "{0} ঘণ্টা পূৰ্বে",
                prev_auto: "যোৱা ঘণ্টা",
                curr_auto: "এই ঘণ্টা",
                next_auto: "অহা ঘণ্টা",
            },
            minute: RelativeUnitForms {
                one_future: "{0} মিনিটত",
                other_future: "{0} মিনিটত",
                one_past: "{0} মিনিট পূৰ্বে",
                other_past: "{0} মিনিট পূৰ্বে",
                prev_auto: "যোৱা মিনিট",
                curr_auto: "এই মিনিট",
                next_auto: "অহা মিনিট",
            },
            second: RelativeUnitForms {
                one_future: "{0} ছেকেণ্ডত",
                other_future: "{0} ছেকেণ্ডত",
                one_past: "{0} ছেকেণ্ড পূৰ্বে",
                other_past: "{0} ছেকেণ্ড পূৰ্বে",
                prev_auto: "যোৱা ছেকেণ্ড",
                curr_auto: "এতিয়া",
                next_auto: "অহা ছেকেণ্ড",
            },
        },
        currencies: CURRENCIES_AS_IN,
    },
    // 4. ko-KR (Korean - South Korea)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "ko-KR",
            language: "ko",
            script: "Kore",
            region: "KR",
            default_numbering: "latn",
            decimal_sep: ".",
            group_sep: ",",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::EastAsian,
            default_currency: "KRW",
            currency_prefix: true,
            currency_space: false,
            default_hour12: true,
            compact_scales: COMPACT_KO_KR,
            months_long: [
                "1월", "2월", "3월", "4월", "5월", "6월",
                "7월", "8월", "9월", "10월", "11월", "12월",
            ],
            months_short: [
                "1월", "2월", "3월", "4월", "5월", "6월",
                "7월", "8월", "9월", "10월", "11월", "12월",
            ],
            months_narrow: ["1월", "2월", "3월", "4월", "5월", "6월", "7월", "8월", "9월", "10월", "11월", "12월"],
            weekdays_long: ["일요일", "월요일", "화요일", "수요일", "목요일", "금요일", "토요일"],
            weekdays_short: ["일", "월", "화", "수", "목", "금", "토"],
            weekdays_narrow: ["일", "월", "화", "수", "목", "금", "토"],
            am_pm: ["오전", "오후"],
            eras_short: ["BC", "AD"],
            date_order: "ymd",
            date_sep: ". ",
            list_and: " 및 ",
            list_or: " 또는 ",
            list_sep: ", ",
            list_two_and: " 및 ",
            list_two_or: " 또는 ",
        },
        native_name: "한국어 (대한민국)",
        english_name: "Korean (South Korea)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "자정",
            noon: "정오",
            morning: "아침",
            afternoon: "오후",
            evening: "저녁",
            night: "밤",
            am: "오전",
            pm: "오후",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "{0}년 후",
                other_future: "{0}년 후",
                one_past: "{0}년 전",
                other_past: "{0}년 전",
                prev_auto: "작년",
                curr_auto: "올해",
                next_auto: "내년",
            },
            quarter: RelativeUnitForms {
                one_future: "{0}분기 후",
                other_future: "{0}분기 후",
                one_past: "{0}분기 전",
                other_past: "{0}분기 전",
                prev_auto: "지난 분기",
                curr_auto: "이번 분기",
                next_auto: "다음 분기",
            },
            month: RelativeUnitForms {
                one_future: "{0}개월 후",
                other_future: "{0}개월 후",
                one_past: "{0}개월 전",
                other_past: "{0}개월 전",
                prev_auto: "지난달",
                curr_auto: "이번 달",
                next_auto: "다음 달",
            },
            week: RelativeUnitForms {
                one_future: "{0}주 후",
                other_future: "{0}주 후",
                one_past: "{0}주 전",
                other_past: "{0}주 전",
                prev_auto: "지난주",
                curr_auto: "이번 주",
                next_auto: "다음 주",
            },
            day: RelativeUnitForms {
                one_future: "{0}일 후",
                other_future: "{0}일 후",
                one_past: "{0}일 전",
                other_past: "{0}일 전",
                prev_auto: "어제",
                curr_auto: "오늘",
                next_auto: "내일",
            },
            hour: RelativeUnitForms {
                one_future: "{0}시간 후",
                other_future: "{0}시간 후",
                one_past: "{0}시간 전",
                other_past: "{0}시간 전",
                prev_auto: "1시간 전",
                curr_auto: "현재 시간",
                next_auto: "1시간 후",
            },
            minute: RelativeUnitForms {
                one_future: "{0}분 후",
                other_future: "{0}분 후",
                one_past: "{0}분 전",
                other_past: "{0}분 전",
                prev_auto: "1분 전",
                curr_auto: "현재 분",
                next_auto: "1분 후",
            },
            second: RelativeUnitForms {
                one_future: "{0}초 후",
                other_future: "{0}초 후",
                one_past: "{0}초 전",
                other_past: "{0}초 전",
                prev_auto: "1초 전",
                curr_auto: "지금",
                next_auto: "1초 후",
            },
        },
        currencies: CURRENCIES_KO_KR,
    },
    // 5. pt-BR (Portuguese - Brazil)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "pt-BR",
            language: "pt",
            script: "Latn",
            region: "BR",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "BRL",
            currency_prefix: true,
            currency_space: true,
            default_hour12: false,
            compact_scales: COMPACT_PT_BR,
            months_long: [
                "janeiro", "fevereiro", "março", "abril", "maio", "junho",
                "julho", "agosto", "setembro", "outubro", "novembro", "dezembro",
            ],
            months_short: [
                "jan.", "fev.", "mar.", "abr.", "mai.", "jun.",
                "jul.", "ago.", "set.", "out.", "nov.", "dez.",
            ],
            months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
            weekdays_long: [
                "domingo", "segunda-feira", "terça-feira", "quarta-feira",
                "quinta-feira", "sexta-feira", "sábado",
            ],
            weekdays_short: ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."],
            weekdays_narrow: ["D", "S", "T", "Q", "Q", "S", "S"],
            am_pm: ["AM", "PM"],
            eras_short: ["a.C.", "d.C."],
            date_order: "dmy",
            date_sep: "/",
            list_and: " e ",
            list_or: " ou ",
            list_sep: ", ",
            list_two_and: " e ",
            list_two_or: " ou ",
        },
        native_name: "português (Brasil)",
        english_name: "Portuguese (Brazil)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "meia-noite",
            noon: "meio-dia",
            morning: "da manhã",
            afternoon: "da tarde",
            evening: "da noite",
            night: "da madrugada",
            am: "AM",
            pm: "PM",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "em {0} ano",
                other_future: "em {0} anos",
                one_past: "há {0} ano",
                other_past: "há {0} anos",
                prev_auto: "ano passado",
                curr_auto: "este ano",
                next_auto: "próximo ano",
            },
            quarter: RelativeUnitForms {
                one_future: "em {0} trimestre",
                other_future: "em {0} trimestres",
                one_past: "há {0} trimestre",
                other_past: "há {0} trimestres",
                prev_auto: "último trimestre",
                curr_auto: "este trimestre",
                next_auto: "próximo trimestre",
            },
            month: RelativeUnitForms {
                one_future: "em {0} mês",
                other_future: "em {0} meses",
                one_past: "há {0} mês",
                other_past: "há {0} meses",
                prev_auto: "mês passado",
                curr_auto: "este mês",
                next_auto: "próximo mês",
            },
            week: RelativeUnitForms {
                one_future: "em {0} semana",
                other_future: "em {0} semanas",
                one_past: "há {0} semana",
                other_past: "há {0} semanas",
                prev_auto: "semana passada",
                curr_auto: "esta semana",
                next_auto: "próxima semana",
            },
            day: RelativeUnitForms {
                one_future: "em {0} dia",
                other_future: "em {0} dias",
                one_past: "há {0} dia",
                other_past: "há {0} dias",
                prev_auto: "ontem",
                curr_auto: "hoje",
                next_auto: "amanhã",
            },
            hour: RelativeUnitForms {
                one_future: "em {0} hora",
                other_future: "em {0} horas",
                one_past: "há {0} hora",
                other_past: "há {0} horas",
                prev_auto: "há 1 hora",
                curr_auto: "esta hora",
                next_auto: "em 1 hora",
            },
            minute: RelativeUnitForms {
                one_future: "em {0} minuto",
                other_future: "em {0} minutos",
                one_past: "há {0} minuto",
                other_past: "há {0} minutos",
                prev_auto: "há 1 minuto",
                curr_auto: "este minuto",
                next_auto: "em 1 minuto",
            },
            second: RelativeUnitForms {
                one_future: "em {0} segundo",
                other_future: "em {0} segundos",
                one_past: "há {0} segundo",
                other_past: "há {0} segundos",
                prev_auto: "há 1 segundo",
                curr_auto: "agora",
                next_auto: "em 1 segundo",
            },
        },
        currencies: CURRENCIES_PT_BR,
    },
    // 6. it-IT (Italian - Italy)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "it-IT",
            language: "it",
            script: "Latn",
            region: "IT",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "EUR",
            currency_prefix: false,
            currency_space: true,
            default_hour12: false,
            compact_scales: COMPACT_IT_IT,
            months_long: [
                "gennaio", "febbraio", "marzo", "aprile", "maggio", "giugno",
                "luglio", "agosto", "settembre", "ottobre", "novembre", "dicembre",
            ],
            months_short: [
                "gen", "feb", "mar", "apr", "mag", "giu",
                "lug", "ago", "set", "ott", "nov", "dic",
            ],
            months_narrow: ["G", "F", "M", "A", "M", "G", "L", "A", "S", "O", "N", "D"],
            weekdays_long: ["domenica", "lunedì", "martedì", "mercoledì", "giovedì", "venerdì", "sabato"],
            weekdays_short: ["dom", "lun", "mar", "mer", "gio", "ven", "sab"],
            weekdays_narrow: ["D", "L", "M", "M", "G", "V", "S"],
            am_pm: ["AM", "PM"],
            eras_short: ["a.C.", "d.C."],
            date_order: "dmy",
            date_sep: "/",
            list_and: " e ",
            list_or: " o ",
            list_sep: ", ",
            list_two_and: " e ",
            list_two_or: " o ",
        },
        native_name: "italiano (Italia)",
        english_name: "Italian (Italy)",
        direction_rtl: false,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "mezzanotte",
            noon: "mezzogiorno",
            morning: "di mattina",
            afternoon: "di pomeriggio",
            evening: "di sera",
            night: "di notte",
            am: "AM",
            pm: "PM",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "tra {0} anno",
                other_future: "tra {0} anni",
                one_past: "{0} anno fa",
                other_past: "{0} anni fa",
                prev_auto: "anno scorso",
                curr_auto: "quest'anno",
                next_auto: "anno prossimo",
            },
            quarter: RelativeUnitForms {
                one_future: "tra {0} trimestre",
                other_future: "tra {0} trimestri",
                one_past: "{0} trimestre fa",
                other_past: "{0} trimestri fa",
                prev_auto: "trimestre scorso",
                curr_auto: "questo trimestre",
                next_auto: "trimestre prossimo",
            },
            month: RelativeUnitForms {
                one_future: "tra {0} mese",
                other_future: "tra {0} mesi",
                one_past: "{0} mese fa",
                other_past: "{0} mesi fa",
                prev_auto: "mese scorso",
                curr_auto: "questo mese",
                next_auto: "mese prossimo",
            },
            week: RelativeUnitForms {
                one_future: "tra {0} settimana",
                other_future: "tra {0} settimane",
                one_past: "{0} settimana fa",
                other_past: "{0} settimane fa",
                prev_auto: "settimana scorsa",
                curr_auto: "questa settimana",
                next_auto: "settimana prossima",
            },
            day: RelativeUnitForms {
                one_future: "tra {0} giorno",
                other_future: "tra {0} giorni",
                one_past: "{0} giorno fa",
                other_past: "{0} giorni fa",
                prev_auto: "ieri",
                curr_auto: "oggi",
                next_auto: "domani",
            },
            hour: RelativeUnitForms {
                one_future: "tra {0} ora",
                other_future: "tra {0} ore",
                one_past: "{0} ora fa",
                other_past: "{0} ore fa",
                prev_auto: "1 ora fa",
                curr_auto: "quest'ora",
                next_auto: "tra 1 ora",
            },
            minute: RelativeUnitForms {
                one_future: "tra {0} minuto",
                other_future: "tra {0} minuti",
                one_past: "{0} minuto fa",
                other_past: "{0} minuti fa",
                prev_auto: "1 minuto fa",
                curr_auto: "questo minuto",
                next_auto: "tra 1 minuto",
            },
            second: RelativeUnitForms {
                one_future: "tra {0} secondo",
                other_future: "tra {0} secondi",
                one_past: "{0} secondo fa",
                other_past: "{0} secondi fa",
                prev_auto: "1 secondo fa",
                curr_auto: "ora",
                next_auto: "tra 1 secondo",
            },
        },
        currencies: CURRENCIES_IT_IT,
    },
    // 7. nl-NL (Dutch - Netherlands)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "nl-NL",
            language: "nl",
            script: "Latn",
            region: "NL",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "EUR",
            currency_prefix: true,
            currency_space: true,
            default_hour12: false,
            compact_scales: COMPACT_NL_NL,
            months_long: [
                "januari", "februari", "maart", "april", "mei", "juni",
                "juli", "augustus", "september", "oktober", "november", "december",
            ],
            months_short: [
                "jan", "feb", "mrt", "apr", "mei", "jun",
                "jul", "aug", "sep", "okt", "nov", "dec",
            ],
            months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
            weekdays_long: ["zondag", "maandag", "dinsdag", "woensdag", "donderdag", "vrijdag", "zaterdag"],
            weekdays_short: ["zo", "ma", "di", "wo", "do", "vr", "za"],
            weekdays_narrow: ["Z", "M", "D", "W", "D", "V", "Z"],
            am_pm: ["a.m.", "p.m."],
            eras_short: ["v.Chr.", "n.Chr."],
            date_order: "dmy",
            date_sep: "-",
            list_and: " en ",
            list_or: " of ",
            list_sep: ", ",
            list_two_and: " en ",
            list_two_or: " of ",
        },
        native_name: "Nederlands (Nederland)",
        english_name: "Dutch (Netherlands)",
        direction_rtl: false,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "middernacht",
            noon: "12 uur 's middags",
            morning: "'s ochtends",
            afternoon: "'s middags",
            evening: "'s avonds",
            night: "'s nachts",
            am: "a.m.",
            pm: "p.m.",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "over {0} jaar",
                other_future: "over {0} jaar",
                one_past: "{0} jaar geleden",
                other_past: "{0} jaar geleden",
                prev_auto: "vorig jaar",
                curr_auto: "dit jaar",
                next_auto: "volgend jaar",
            },
            quarter: RelativeUnitForms {
                one_future: "over {0} kwartaal",
                other_future: "over {0} kwartalen",
                one_past: "{0} kwartaal geleden",
                other_past: "{0} kwartalen geleden",
                prev_auto: "vorig kwartaal",
                curr_auto: "dit kwartaal",
                next_auto: "volgend kwartaal",
            },
            month: RelativeUnitForms {
                one_future: "over {0} maand",
                other_future: "over {0} maanden",
                one_past: "{0} maand geleden",
                other_past: "{0} maanden geleden",
                prev_auto: "vorige maand",
                curr_auto: "deze maand",
                next_auto: "volgende maand",
            },
            week: RelativeUnitForms {
                one_future: "over {0} week",
                other_future: "over {0} weken",
                one_past: "{0} week geleden",
                other_past: "{0} weken geleden",
                prev_auto: "vorige week",
                curr_auto: "deze week",
                next_auto: "volgende week",
            },
            day: RelativeUnitForms {
                one_future: "over {0} dag",
                other_future: "over {0} dagen",
                one_past: "{0} dag geleden",
                other_past: "{0} dagen geleden",
                prev_auto: "gisteren",
                curr_auto: "vandaag",
                next_auto: "morgen",
            },
            hour: RelativeUnitForms {
                one_future: "over {0} uur",
                other_future: "over {0} uur",
                one_past: "{0} uur geleden",
                other_past: "{0} uur geleden",
                prev_auto: "1 uur geleden",
                curr_auto: "binnen een uur",
                next_auto: "over 1 uur",
            },
            minute: RelativeUnitForms {
                one_future: "over {0} minuut",
                other_future: "over {0} minuten",
                one_past: "{0} minuut geleden",
                other_past: "{0} minuten geleden",
                prev_auto: "1 minuut geleden",
                curr_auto: "binnen een minuut",
                next_auto: "over 1 minuut",
            },
            second: RelativeUnitForms {
                one_future: "over {0} seconde",
                other_future: "over {0} seconden",
                one_past: "{0} seconde geleden",
                other_past: "{0} seconden geleden",
                prev_auto: "1 seconde geleden",
                curr_auto: "nu",
                next_auto: "over 1 seconde",
            },
        },
        currencies: CURRENCIES_NL_NL,
    },
    // 8. tr-TR (Turkish - Turkey)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "tr-TR",
            language: "tr",
            script: "Latn",
            region: "TR",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "TRY",
            currency_prefix: true,
            currency_space: false,
            default_hour12: false,
            compact_scales: COMPACT_TR_TR,
            months_long: [
                "Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran",
                "Temmuz", "Ağustos", "Eylül", "Ekim", "Kasım", "Aralık",
            ],
            months_short: [
                "Oca", "Şub", "Mar", "Nis", "May", "Haz",
                "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara",
            ],
            months_narrow: ["O", "Ş", "M", "N", "M", "H", "T", "A", "E", "E", "K", "A"],
            weekdays_long: ["Pazar", "Pazartesi", "Salı", "Çarşamba", "Perşembe", "Cuma", "Cumartesi"],
            weekdays_short: ["Paz", "Pzt", "Sal", "Çar", "Per", "Cum", "Cmt"],
            weekdays_narrow: ["P", "P", "S", "Ç", "P", "C", "C"],
            am_pm: ["ÖÖ", "ÖS"],
            eras_short: ["MÖ", "MS"],
            date_order: "dmy",
            date_sep: ".",
            list_and: " ve ",
            list_or: " veya ",
            list_sep: ", ",
            list_two_and: " ve ",
            list_two_or: " veya ",
        },
        native_name: "Türkçe (Türkiye)",
        english_name: "Turkish (Turkey)",
        direction_rtl: false,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "gece yarısı",
            noon: "öğle",
            morning: "sabah",
            afternoon: "öğleden sonra",
            evening: "akşam",
            night: "gece",
            am: "ÖÖ",
            pm: "ÖS",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "{0} yıl sonra",
                other_future: "{0} yıl sonra",
                one_past: "{0} yıl önce",
                other_past: "{0} yıl önce",
                prev_auto: "geçen yıl",
                curr_auto: "bu yıl",
                next_auto: "gelecek yıl",
            },
            quarter: RelativeUnitForms {
                one_future: "{0} çeyrek sonra",
                other_future: "{0} çeyrek sonra",
                one_past: "{0} çeyrek önce",
                other_past: "{0} çeyrek önce",
                prev_auto: "geçen çeyrek",
                curr_auto: "bu çeyrek",
                next_auto: "gelecek çeyrek",
            },
            month: RelativeUnitForms {
                one_future: "{0} ay sonra",
                other_future: "{0} ay sonra",
                one_past: "{0} ay önce",
                other_past: "{0} ay önce",
                prev_auto: "geçen ay",
                curr_auto: "bu ay",
                next_auto: "gelecek ay",
            },
            week: RelativeUnitForms {
                one_future: "{0} hafta sonra",
                other_future: "{0} hafta sonra",
                one_past: "{0} hafta önce",
                other_past: "{0} hafta önce",
                prev_auto: "geçen hafta",
                curr_auto: "bu hafta",
                next_auto: "gelecek hafta",
            },
            day: RelativeUnitForms {
                one_future: "{0} gün sonra",
                other_future: "{0} gün sonra",
                one_past: "{0} gün önce",
                other_past: "{0} gün önce",
                prev_auto: "dün",
                curr_auto: "bugün",
                next_auto: "yarın",
            },
            hour: RelativeUnitForms {
                one_future: "{0} saat sonra",
                other_future: "{0} saat sonra",
                one_past: "{0} saat önce",
                other_past: "{0} saat önce",
                prev_auto: "1 saat önce",
                curr_auto: "bu saat",
                next_auto: "1 saat sonra",
            },
            minute: RelativeUnitForms {
                one_future: "{0} dakika sonra",
                other_future: "{0} dakika sonra",
                one_past: "{0} dakika önce",
                other_past: "{0} dakika önce",
                prev_auto: "1 dakika önce",
                curr_auto: "bu dakika",
                next_auto: "1 dakika sonra",
            },
            second: RelativeUnitForms {
                one_future: "{0} saniye sonra",
                other_future: "{0} saniye sonra",
                one_past: "{0} saniye önce",
                other_past: "{0} saniye önce",
                prev_auto: "1 saniye önce",
                curr_auto: "şimdi",
                next_auto: "1 saniye sonra",
            },
        },
        currencies: CURRENCIES_TR_TR,
    },
    // 9. vi-VN (Vietnamese - Vietnam)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "vi-VN",
            language: "vi",
            script: "Latn",
            region: "VN",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "VND",
            currency_prefix: false,
            currency_space: true,
            default_hour12: false,
            compact_scales: COMPACT_VI_VN,
            months_long: [
                "tháng 1", "tháng 2", "tháng 3", "tháng 4", "tháng 5", "tháng 6",
                "tháng 7", "tháng 8", "tháng 9", "tháng 10", "tháng 11", "tháng 12",
            ],
            months_short: [
                "thg 1", "thg 2", "thg 3", "thg 4", "thg 5", "thg 6",
                "thg 7", "thg 8", "thg 9", "thg 10", "thg 11", "thg 12",
            ],
            months_narrow: ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12"],
            weekdays_long: ["Chủ Nhật", "Thứ Hai", "Thứ Ba", "Thứ Tư", "Thứ Năm", "Thứ Sáu", "Thứ Bảy"],
            weekdays_short: ["CN", "Th 2", "Th 3", "Th 4", "Th 5", "Th 6", "Th 7"],
            weekdays_narrow: ["CN", "T2", "T3", "T4", "T5", "T6", "T7"],
            am_pm: ["SA", "CH"],
            eras_short: ["Trước CN", "CN"],
            date_order: "dmy",
            date_sep: "/",
            list_and: " và ",
            list_or: " hoặc ",
            list_sep: ", ",
            list_two_and: " và ",
            list_two_or: " hoặc ",
        },
        native_name: "Tiếng Việt (Việt Nam)",
        english_name: "Vietnamese (Vietnam)",
        direction_rtl: false,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "nửa đêm",
            noon: "trưa",
            morning: "sáng",
            afternoon: "chiều",
            evening: "tối",
            night: "đêm",
            am: "SA",
            pm: "CH",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "sau {0} năm nữa",
                other_future: "sau {0} năm nữa",
                one_past: "{0} năm trước",
                other_past: "{0} năm trước",
                prev_auto: "năm ngoái",
                curr_auto: "năm nay",
                next_auto: "năm sau",
            },
            quarter: RelativeUnitForms {
                one_future: "sau {0} quý nữa",
                other_future: "sau {0} quý nữa",
                one_past: "{0} quý trước",
                other_past: "{0} quý trước",
                prev_auto: "quý trước",
                curr_auto: "quý này",
                next_auto: "quý sau",
            },
            month: RelativeUnitForms {
                one_future: "sau {0} tháng nữa",
                other_future: "sau {0} tháng nữa",
                one_past: "{0} tháng trước",
                other_past: "{0} tháng trước",
                prev_auto: "tháng trước",
                curr_auto: "tháng này",
                next_auto: "tháng sau",
            },
            week: RelativeUnitForms {
                one_future: "sau {0} tuần nữa",
                other_future: "sau {0} tuần nữa",
                one_past: "{0} tuần trước",
                other_past: "{0} tuần trước",
                prev_auto: "tuần trước",
                curr_auto: "tuần này",
                next_auto: "tuần sau",
            },
            day: RelativeUnitForms {
                one_future: "sau {0} ngày nữa",
                other_future: "sau {0} ngày nữa",
                one_past: "{0} ngày trước",
                other_past: "{0} ngày trước",
                prev_auto: "Hôm qua",
                curr_auto: "Hôm nay",
                next_auto: "Ngày mai",
            },
            hour: RelativeUnitForms {
                one_future: "sau {0} giờ nữa",
                other_future: "sau {0} giờ nữa",
                one_past: "{0} giờ trước",
                other_past: "{0} giờ trước",
                prev_auto: "1 giờ trước",
                curr_auto: "giờ này",
                next_auto: "sau 1 giờ nữa",
            },
            minute: RelativeUnitForms {
                one_future: "sau {0} phút nữa",
                other_future: "sau {0} phút nữa",
                one_past: "{0} phút trước",
                other_past: "{0} phút trước",
                prev_auto: "1 phút trước",
                curr_auto: "phút này",
                next_auto: "sau 1 phút nữa",
            },
            second: RelativeUnitForms {
                one_future: "sau {0} giây nữa",
                other_future: "sau {0} giây nữa",
                one_past: "{0} giây trước",
                other_past: "{0} giây trước",
                prev_auto: "1 giây trước",
                curr_auto: "bây giờ",
                next_auto: "sau 1 giây nữa",
            },
        },
        currencies: CURRENCIES_VI_VN,
    },
    // 10. th-TH (Thai - Thailand)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "th-TH",
            language: "th",
            script: "Thai",
            region: "TH",
            default_numbering: "latn",
            decimal_sep: ".",
            group_sep: ",",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "THB",
            currency_prefix: true,
            currency_space: false,
            default_hour12: false,
            compact_scales: COMPACT_TH_TH,
            months_long: [
                "มกราคม", "กุมภาพันธ์", "มีนาคม", "เมษายน", "พฤษภาคม", "มิถุนายน",
                "กรกฎาคม", "สิงหาคม", "กันยายน", "ตุลาคม", "พฤศจิกายน", "ธันวาคม",
            ],
            months_short: [
                "ม.ค.", "ก.พ.", "มี.ค.", "เม.ย.", "พ.ค.", "มิ.ย.",
                "ก.ค.", "ส.ค.", "ก.ย.", "ต.ค.", "พ.ย.", "ธ.ค.",
            ],
            months_narrow: ["ม.ค.", "ก.พ.", "มี.ค.", "เม.ย.", "พ.ค.", "มิ.ย.", "ก.ค.", "ส.ค.", "ก.ย.", "ต.ค.", "พ.ย.", "ธ.ค."],
            weekdays_long: ["วันอาทิตย์", "วันจันทร์", "วันอังคาร", "วันพุธ", "วันพฤหัสบดี", "วันศุกร์", "วันเสาร์"],
            weekdays_short: ["อา.", "จ.", "อ.", "พ.", "พฤ.", "ศ.", "ส."],
            weekdays_narrow: ["อา", "จ", "อ", "พ", "พฤ", "ศ", "ส"],
            am_pm: ["ก่อนเที่ยง", "หลังเที่ยง"],
            eras_short: ["ก่อน ค.ศ.", "ค.ศ."],
            date_order: "dmy",
            date_sep: "/",
            list_and: " และ",
            list_or: " หรือ",
            list_sep: " ",
            list_two_and: "และ",
            list_two_or: "หรือ",
        },
        native_name: "ไทย (ไทย)",
        english_name: "Thai (Thailand)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [6, 0],
        script_digits: Some(['๐', '๑', '๒', '๓', '๔', '๕', '๖', '๗', '๘', '๙']),
        day_periods: DayPeriods {
            midnight: "เที่ยงคืน",
            noon: "เที่ยง",
            morning: "ในตอนเช้า",
            afternoon: "ในตอนบ่าย",
            evening: "ในตอนเย็น",
            night: "กลางคืน",
            am: "ก่อนเที่ยง",
            pm: "หลังเที่ยง",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "ในอีก {0} ปี",
                other_future: "ในอีก {0} ปี",
                one_past: "{0} ปีที่ผ่านมา",
                other_past: "{0} ปีที่ผ่านมา",
                prev_auto: "ปีที่แล้ว",
                curr_auto: "ปีนี้",
                next_auto: "ปีหน้า",
            },
            quarter: RelativeUnitForms {
                one_future: "ในอีก {0} ไตรมาส",
                other_future: "ในอีก {0} ไตรมาส",
                one_past: "{0} ไตรมาสที่ผ่านมา",
                other_past: "{0} ไตรมาสที่ผ่านมา",
                prev_auto: "ไตรมาสที่แล้ว",
                curr_auto: "ไตรมาสนี้",
                next_auto: "ไตรมาสหน้า",
            },
            month: RelativeUnitForms {
                one_future: "ในอีก {0} เดือน",
                other_future: "ในอีก {0} เดือน",
                one_past: "{0} เดือนที่ผ่านมา",
                other_past: "{0} เดือนที่ผ่านมา",
                prev_auto: "เดือนที่แล้ว",
                curr_auto: "เดือนนี้",
                next_auto: "เดือนหน้า",
            },
            week: RelativeUnitForms {
                one_future: "ในอีก {0} สัปดาห์",
                other_future: "ในอีก {0} สัปดาห์",
                one_past: "{0} สัปดาห์ที่ผ่านมา",
                other_past: "{0} สัปดาห์ที่ผ่านมา",
                prev_auto: "สัปดาห์ที่แล้ว",
                curr_auto: "สัปดาห์นี้",
                next_auto: "สัปดาห์หน้า",
            },
            day: RelativeUnitForms {
                one_future: "ในอีก {0} วัน",
                other_future: "ในอีก {0} วัน",
                one_past: "{0} วันที่ผ่านมา",
                other_past: "{0} วันที่ผ่านมา",
                prev_auto: "เมื่อวาน",
                curr_auto: "วันนี้",
                next_auto: "พรุ่งนี้",
            },
            hour: RelativeUnitForms {
                one_future: "ในอีก {0} ชั่วโมง",
                other_future: "ในอีก {0} ชั่วโมง",
                one_past: "{0} ชั่วโมงที่ผ่านมา",
                other_past: "{0} ชั่วโมงที่ผ่านมา",
                prev_auto: "1 ชั่วโมงที่ผ่านมา",
                curr_auto: "ชั่วโมงนี้",
                next_auto: "ในอีก 1 ชั่วโมง",
            },
            minute: RelativeUnitForms {
                one_future: "ในอีก {0} นาที",
                other_future: "ในอีก {0} นาที",
                one_past: "{0} นาทีที่ผ่านมา",
                other_past: "{0} นาทีที่ผ่านมา",
                prev_auto: "1 นาทีที่ผ่านมา",
                curr_auto: "นาทีนี้",
                next_auto: "ในอีก 1 นาที",
            },
            second: RelativeUnitForms {
                one_future: "ในอีก {0} วินาที",
                other_future: "ในอีก {0} วินาที",
                one_past: "{0} วินาทีที่ผ่านมา",
                other_past: "{0} วินาทีที่ผ่านมา",
                prev_auto: "1 วินาทีที่ผ่านมา",
                curr_auto: "ขณะนี้",
                next_auto: "ในอีก 1 วินาที",
            },
        },
        currencies: CURRENCIES_TH_TH,
    },
    // 11. id-ID (Indonesian - Indonesia)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "id-ID",
            language: "id",
            script: "Latn",
            region: "ID",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: ".",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "IDR",
            currency_prefix: true,
            currency_space: false,
            default_hour12: false,
            compact_scales: COMPACT_ID_ID,
            months_long: [
                "Januari", "Februari", "Maret", "April", "Mei", "Juni",
                "Juli", "Agustus", "September", "Oktober", "November", "Desember",
            ],
            months_short: [
                "Jan", "Feb", "Mar", "Apr", "Mei", "Jun",
                "Jul", "Agu", "Sep", "Okt", "Nov", "Des",
            ],
            months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
            weekdays_long: ["Minggu", "Senin", "Selasa", "Rabu", "Kamis", "Jumat", "Sabtu"],
            weekdays_short: ["Min", "Sen", "Sel", "Rab", "Kam", "Jum", "Sab"],
            weekdays_narrow: ["M", "S", "S", "R", "K", "J", "S"],
            am_pm: ["AM", "PM"],
            eras_short: ["SM", "M"],
            date_order: "dmy",
            date_sep: "/",
            list_and: ", dan ",
            list_or: ", atau ",
            list_sep: ", ",
            list_two_and: " dan ",
            list_two_or: " atau ",
        },
        native_name: "Bahasa Indonesia (Indonesia)",
        english_name: "Indonesian (Indonesia)",
        direction_rtl: false,
        first_day_of_week: 0,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "tengah malam",
            noon: "tengah hari",
            morning: "pagi",
            afternoon: "siang",
            evening: "sore",
            night: "malam",
            am: "AM",
            pm: "PM",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "dalam {0} tahun",
                other_future: "dalam {0} tahun",
                one_past: "{0} tahun yang lalu",
                other_past: "{0} tahun yang lalu",
                prev_auto: "tahun lalu",
                curr_auto: "tahun ini",
                next_auto: "tahun depan",
            },
            quarter: RelativeUnitForms {
                one_future: "dalam {0} kuartal",
                other_future: "dalam {0} kuartal",
                one_past: "{0} kuartal yang lalu",
                other_past: "{0} kuartal yang lalu",
                prev_auto: "kuartal lalu",
                curr_auto: "kuartal ini",
                next_auto: "kuartal berikutnya",
            },
            month: RelativeUnitForms {
                one_future: "dalam {0} bulan",
                other_future: "dalam {0} bulan",
                one_past: "{0} bulan yang lalu",
                other_past: "{0} bulan yang lalu",
                prev_auto: "bulan lalu",
                curr_auto: "bulan ini",
                next_auto: "bulan berikutnya",
            },
            week: RelativeUnitForms {
                one_future: "dalam {0} minggu",
                other_future: "dalam {0} minggu",
                one_past: "{0} minggu yang lalu",
                other_past: "{0} minggu yang lalu",
                prev_auto: "minggu lalu",
                curr_auto: "minggu ini",
                next_auto: "minggu depan",
            },
            day: RelativeUnitForms {
                one_future: "dalam {0} hari",
                other_future: "dalam {0} hari",
                one_past: "{0} hari yang lalu",
                other_past: "{0} hari yang lalu",
                prev_auto: "kemarin",
                curr_auto: "hari ini",
                next_auto: "besok",
            },
            hour: RelativeUnitForms {
                one_future: "dalam {0} jam",
                other_future: "dalam {0} jam",
                one_past: "{0} jam yang lalu",
                other_past: "{0} jam yang lalu",
                prev_auto: "1 jam yang lalu",
                curr_auto: "jam ini",
                next_auto: "dalam 1 jam",
            },
            minute: RelativeUnitForms {
                one_future: "dalam {0} menit",
                other_future: "dalam {0} menit",
                one_past: "{0} menit yang lalu",
                other_past: "{0} menit yang lalu",
                prev_auto: "1 menit yang lalu",
                curr_auto: "menit ini",
                next_auto: "dalam 1 menit",
            },
            second: RelativeUnitForms {
                one_future: "dalam {0} detik",
                other_future: "dalam {0} detik",
                one_past: "{0} detik yang lalu",
                other_past: "{0} detik yang lalu",
                prev_auto: "1 detik yang lalu",
                curr_auto: "sekarang",
                next_auto: "dalam 1 detik",
            },
        },
        currencies: CURRENCIES_ID_ID,
    },
    // 12. pl-PL (Polish - Poland)
    ExtraLocaleBundle {
        core: LocaleData {
            tag: "pl-PL",
            language: "pl",
            script: "Latn",
            region: "PL",
            default_numbering: "latn",
            decimal_sep: ",",
            group_sep: "\u{00A0}",
            percent_sign: "%",
            minus_sign: "-",
            grouping: GroupingStyle::Western,
            default_currency: "PLN",
            currency_prefix: false,
            currency_space: true,
            default_hour12: false,
            compact_scales: COMPACT_PL_PL,
            months_long: [
                "stycznia", "lutego", "marca", "kwietnia", "maja", "czerwca",
                "lipca", "sierpnia", "września", "października", "listopada", "grudnia",
            ],
            months_short: [
                "sty", "lut", "mar", "kwi", "maj", "cze",
                "lip", "sie", "wrz", "paź", "lis", "gru",
            ],
            months_narrow: ["s", "l", "m", "k", "m", "c", "l", "s", "w", "p", "l", "g"],
            weekdays_long: ["niedziela", "poniedziałek", "wtorek", "środa", "czwartek", "piątek", "sobota"],
            weekdays_short: ["niedz.", "pon.", "wt.", "śr.", "czw.", "pt.", "sob."],
            weekdays_narrow: ["N", "P", "W", "Ś", "C", "P", "S"],
            am_pm: ["AM", "PM"],
            eras_short: ["p.n.e.", "n.e."],
            date_order: "dmy",
            date_sep: ".",
            list_and: " i ",
            list_or: " lub ",
            list_sep: ", ",
            list_two_and: " i ",
            list_two_or: " lub ",
        },
        native_name: "polski (Polska)",
        english_name: "Polish (Poland)",
        direction_rtl: false,
        first_day_of_week: 1,
        weekend_days: [6, 0],
        script_digits: None,
        day_periods: DayPeriods {
            midnight: "o północy",
            noon: "w południe",
            morning: "rano",
            afternoon: "po południu",
            evening: "wieczorem",
            night: "w nocy",
            am: "AM",
            pm: "PM",
        },
        relative: RelativeTimeTable {
            year: RelativeUnitForms {
                one_future: "za {0} rok",
                other_future: "za {0} lat",
                one_past: "{0} rok temu",
                other_past: "{0} lat temu",
                prev_auto: "w zeszłym roku",
                curr_auto: "w tym roku",
                next_auto: "w przyszłym roku",
            },
            quarter: RelativeUnitForms {
                one_future: "za {0} kwartał",
                other_future: "za {0} kwartałów",
                one_past: "{0} kwartał temu",
                other_past: "{0} kwartałów temu",
                prev_auto: "w zeszłym kwartale",
                curr_auto: "w tym kwartale",
                next_auto: "w przyszłym kwartale",
            },
            month: RelativeUnitForms {
                one_future: "za {0} miesiąc",
                other_future: "za {0} miesięcy",
                one_past: "{0} miesiąc temu",
                other_past: "{0} miesięcy temu",
                prev_auto: "w zeszłym miesiącu",
                curr_auto: "w tym miesiącu",
                next_auto: "w przyszłym miesiącu",
            },
            week: RelativeUnitForms {
                one_future: "za {0} tydzień",
                other_future: "za {0} tygodni",
                one_past: "{0} tydzień temu",
                other_past: "{0} tygodni temu",
                prev_auto: "w zeszłym tygodniu",
                curr_auto: "w tym tygodniu",
                next_auto: "w przyszłym tygodniu",
            },
            day: RelativeUnitForms {
                one_future: "za {0} dzień",
                other_future: "za {0} dni",
                one_past: "{0} dzień temu",
                other_past: "{0} dni temu",
                prev_auto: "wczoraj",
                curr_auto: "dzisiaj",
                next_auto: "jutro",
            },
            hour: RelativeUnitForms {
                one_future: "za {0} godzinę",
                other_future: "za {0} godzin",
                one_past: "{0} godzinę temu",
                other_past: "{0} godzin temu",
                prev_auto: "godzinę temu",
                curr_auto: "ta godzina",
                next_auto: "za godzinę",
            },
            minute: RelativeUnitForms {
                one_future: "za {0} minutę",
                other_future: "za {0} minut",
                one_past: "{0} minutę temu",
                other_past: "{0} minut temu",
                prev_auto: "minutę temu",
                curr_auto: "ta minuta",
                next_auto: "za minutę",
            },
            second: RelativeUnitForms {
                one_future: "za {0} sekundę",
                other_future: "za {0} sekund",
                one_past: "{0} sekundę temu",
                other_past: "{0} sekund temu",
                prev_auto: "sekundę temu",
                curr_auto: "teraz",
                next_auto: "za sekundę",
            },
        },
        currencies: CURRENCIES_PL_PL,
    },
];

/// Returns the canonical BCP-47 tags of all 12 extended CLDR locales.
pub fn all_extra_locale_tags() -> [&'static str; 12] {
    [
        "ur-PK", "or-IN", "as-IN", "ko-KR", "pt-BR", "it-IT",
        "nl-NL", "tr-TR", "vi-VN", "th-TH", "id-ID", "pl-PL",
    ]
}

/// Resolves a BCP-47 tag (exact, language+region, or language-only) to one of the 12 extended locales.
pub fn resolve_extra_locale(tag: &str) -> Option<&'static ExtraLocaleBundle> {
    let parsed = ParsedLocale::parse(tag).ok()?;
    let base = parsed.base_name();
    if let Some(b) = EXTRA_LOCALES.iter().find(|b| b.core.tag.eq_ignore_ascii_case(&base)) {
        return Some(b);
    }
    if let Some(ref reg) = parsed.region
        && let Some(b) = EXTRA_LOCALES
            .iter()
            .find(|b| b.core.language == parsed.language && b.core.region.eq_ignore_ascii_case(reg))
    {
        return Some(b);
    }
    EXTRA_LOCALES.iter().find(|b| b.core.language == parsed.language)
}

/// Evaluates CLDR cardinal and ordinal plural rules for the 12 extended locales.
pub fn select_extra_plural(lang: &str, ordinal: bool, n: f64) -> PluralCategory {
    if !n.is_finite() {
        return PluralCategory::Other;
    }
    let abs = n.abs();
    let is_int = abs.fract() == 0.0;
    let i = abs.trunc() as u64;

    if ordinal {
        return match lang {
            "it" => match i {
                8 | 11 | 80 | 800 => PluralCategory::Many,
                _ => PluralCategory::Other,
            },
            "as" => match i {
                1 | 5 | 7 | 8 | 9 | 10 => PluralCategory::One,
                2 | 3 => PluralCategory::Two,
                4 => PluralCategory::Few,
                6 => PluralCategory::Many,
                _ => PluralCategory::Other,
            },
            "or" => match i {
                1 | 5 | 7 | 8 | 9 => PluralCategory::One,
                2 | 3 => PluralCategory::Two,
                4 => PluralCategory::Few,
                6 => PluralCategory::Many,
                _ => PluralCategory::Other,
            },
            "vi" => {
                if i == 1 {
                    PluralCategory::One
                } else {
                    PluralCategory::Other
                }
            }
            _ => PluralCategory::Other,
        };
    }

    match lang {
        // Polish cardinal: exact CLDR rule (one / few / many / other).
        "pl" => {
            if !is_int {
                PluralCategory::Other
            } else if i == 1 {
                PluralCategory::One
            } else {
                let m10 = i % 10;
                let m100 = i % 100;
                if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
                    PluralCategory::Few
                } else {
                    PluralCategory::Many
                }
            }
        }
        // Assamese & Brazilian Portuguese: 0..=1 -> one.
        "as" | "pt" => {
            if abs >= 0.0 && abs <= 1.0 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        // Korean, Vietnamese, Thai, Indonesian: no grammatical plural distinction.
        "ko" | "vi" | "th" | "id" => PluralCategory::Other,
        // Urdu, Odia, Italian, Dutch, Turkish: exact integer 1 -> one.
        "ur" | "or" | "it" | "nl" | "tr" => {
            if is_int && i == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
        _ => {
            if is_int && i == 1 {
                PluralCategory::One
            } else {
                PluralCategory::Other
            }
        }
    }
}

/// Applies locale-appropriate digit grouping (`3,3,3` Western/EastAsian or `3,2,2` Indian)
/// and optional native script digit transliteration.
pub fn format_extra_number(bundle: &ExtraLocaleBundle, value: f64, frac_digits: usize, use_native_digits: bool) -> String {
    if !value.is_finite() {
        return if value.is_nan() { "NaN".into() } else if value.is_sign_negative() { "-∞".into() } else { "∞".into() };
    }
    let negative = value.is_sign_negative() && value != 0.0;
    let abs = value.abs();
    let formatted = format!("{abs:.prec$}", prec = frac_digits);
    let (int_part, frac_part) = match formatted.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (formatted.as_str(), None),
    };

    let grouped = group_digits(int_part, bundle.core.grouping, bundle.core.group_sep);
    let mut out = String::with_capacity(grouped.len() + frac_digits + 4);
    if negative {
        out.push_str(bundle.core.minus_sign);
    }
    out.push_str(&grouped);
    if let Some(fp) = frac_part
        && !fp.is_empty()
    {
        out.push_str(bundle.core.decimal_sep);
        out.push_str(fp);
    }

    if use_native_digits && let Some(digits) = bundle.script_digits {
        transliterate_with_table(&out, &digits)
    } else {
        out
    }
}

fn group_digits(digits: &str, style: GroupingStyle, sep: &str) -> String {
    let bytes = digits.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return digits.to_string();
    }
    let mut parts: Vec<&str> = Vec::new();
    match style {
        GroupingStyle::Western | GroupingStyle::EastAsian => {
            let mut end = len;
            while end > 3 {
                parts.push(&digits[end - 3..end]);
                end -= 3;
            }
            parts.push(&digits[..end]);
        }
        GroupingStyle::Indian => {
            let mut end = len;
            parts.push(&digits[end - 3..end]);
            end -= 3;
            while end > 2 {
                parts.push(&digits[end - 2..end]);
                end -= 2;
            }
            if end > 0 {
                parts.push(&digits[..end]);
            }
        }
    }
    parts.reverse();
    parts.join(sep)
}

fn transliterate_with_table(s: &str, digits: &[char; 10]) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            out.push(digits[(ch as u8 - b'0') as usize]);
        } else {
            out.push(ch);
        }
    }
    out
}

/// Formats a currency amount using the extended locale's symbol, spacing, and grouping rules.
pub fn format_extra_currency(
    bundle: &ExtraLocaleBundle,
    amount: f64,
    currency_code: Option<&str>,
    use_native_digits: bool,
) -> String {
    let code = currency_code.unwrap_or(bundle.core.default_currency);
    let sym = bundle
        .currencies
        .iter()
        .find(|c| c.code.eq_ignore_ascii_case(code))
        .map(|c| c.symbol)
        .unwrap_or(code);
    let frac = match code {
        "KRW" | "VND" | "JPY" | "IDR" => 0,
        _ => 2,
    };
    let negative = amount.is_sign_negative() && amount != 0.0;
    let num_str = format_extra_number(bundle, amount.abs(), frac, use_native_digits);
    let sp = if bundle.core.currency_space { "\u{00A0}" } else { "" };
    let sign = if negative { bundle.core.minus_sign } else { "" };
    if bundle.core.currency_prefix {
        format!("{sign}{sym}{sp}{num_str}")
    } else {
        format!("{sign}{num_str}{sp}{sym}")
    }
}

/// Formats a relative time expression using one of the 12 extended CLDR bundles.
pub fn format_extra_relative_time(
    bundle: &ExtraLocaleBundle,
    value: f64,
    unit: &str,
    numeric_auto: bool,
) -> String {
    let u = unit.trim_end_matches('s');
    let forms = match u {
        "year" => &bundle.relative.year,
        "quarter" => &bundle.relative.quarter,
        "month" => &bundle.relative.month,
        "week" => &bundle.relative.week,
        "day" => &bundle.relative.day,
        "hour" => &bundle.relative.hour,
        "minute" => &bundle.relative.minute,
        "second" => &bundle.relative.second,
        _ => &bundle.relative.day,
    };
    if numeric_auto {
        if value == -1.0 {
            return forms.prev_auto.to_string();
        }
        if value == 0.0 {
            return forms.curr_auto.to_string();
        }
        if value == 1.0 {
            return forms.next_auto.to_string();
        }
    }
    let abs = value.abs();
    let plural = select_extra_plural(bundle.core.language, false, abs);
    let is_one = plural == PluralCategory::One;
    let tmpl = if value < 0.0 {
        if is_one { forms.one_past } else { forms.other_past }
    } else if is_one {
        forms.one_future
    } else {
        forms.other_future
    };
    let frac = if abs.fract() == 0.0 { 0 } else { 1 };
    let mag = format_extra_number(bundle, abs, frac, false);
    tmpl.replace("{0}", &mag)
}

/// Resolves the CLDR day period for a 24-hour clock time (`hour`: 0..23, `minute`: 0..59).
pub fn day_period_for_hour(bundle: &ExtraLocaleBundle, hour: u8, minute: u8) -> &'static str {
    match (hour, minute) {
        (0, 0) => bundle.day_periods.midnight,
        (12, 0) => bundle.day_periods.noon,
        (5..=11, _) => bundle.day_periods.morning,
        (12..=16, _) => bundle.day_periods.afternoon,
        (17..=20, _) => bundle.day_periods.evening,
        _ => bundle.day_periods.night,
    }
}

/// Formats a long localized calendar date using an extended locale bundle.
pub fn format_extra_date_long(
    bundle: &ExtraLocaleBundle,
    year: i32,
    month: u8,
    day: u8,
    weekday: u8,
) -> String {
    let m_idx = (month.saturating_sub(1) as usize).min(11);
    let w_idx = (weekday as usize).min(6);
    let w_name = bundle.core.weekdays_long[w_idx];
    let m_name = bundle.core.months_long[m_idx];
    match bundle.core.tag {
        "ko-KR" => format!("{year}년 {m_name} {day}일 {w_name}"),
        "ur-PK" => format!("{w_name}، {day} {m_name} {year}"),
        _ => format!("{w_name}, {day} {m_name} {year}"),
    }
}

// ============================================================================
// PART 2: TC39 STAGE 4 `Intl.DurationFormat`
// ============================================================================

/// The 10 duration units defined by TC39 Stage 4 `Intl.DurationFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DurationUnit {
    Years,
    Months,
    Weeks,
    Days,
    Hours,
    Minutes,
    Seconds,
    Milliseconds,
    Microseconds,
    Nanoseconds,
}

impl DurationUnit {
    pub const ALL: [DurationUnit; 10] = [
        DurationUnit::Years,
        DurationUnit::Months,
        DurationUnit::Weeks,
        DurationUnit::Days,
        DurationUnit::Hours,
        DurationUnit::Minutes,
        DurationUnit::Seconds,
        DurationUnit::Milliseconds,
        DurationUnit::Microseconds,
        DurationUnit::Nanoseconds,
    ];

    /// Singular ECMA-402 unit identifier emitted in `formatToParts().unit`.
    pub const fn singular_name(self) -> &'static str {
        match self {
            Self::Years => "year",
            Self::Months => "month",
            Self::Weeks => "week",
            Self::Days => "day",
            Self::Hours => "hour",
            Self::Minutes => "minute",
            Self::Seconds => "second",
            Self::Milliseconds => "millisecond",
            Self::Microseconds => "microsecond",
            Self::Nanoseconds => "nanosecond",
        }
    }

    /// Plural property name used in JS duration records (`{ hours: 2, minutes: 30 }`).
    pub const fn plural_name(self) -> &'static str {
        match self {
            Self::Years => "years",
            Self::Months => "months",
            Self::Weeks => "weeks",
            Self::Days => "days",
            Self::Hours => "hours",
            Self::Minutes => "minutes",
            Self::Seconds => "seconds",
            Self::Milliseconds => "milliseconds",
            Self::Microseconds => "microseconds",
            Self::Nanoseconds => "nanoseconds",
        }
    }
}

/// Overall or per-unit formatting style for `Intl.DurationFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationStyle {
    Long,
    Short,
    Narrow,
    Digital,
}

impl DurationStyle {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "long" => Some(Self::Long),
            "short" => Some(Self::Short),
            "narrow" => Some(Self::Narrow),
            "digital" => Some(Self::Digital),
            _ => None,
        }
    }
}

/// Per-unit display policy (`"auto"` hides zero units, `"always"` forces display).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitDisplay {
    Auto,
    Always,
}

impl UnitDisplay {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// Duration record input for `Intl.DurationFormat.prototype.format` / `formatToParts`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DurationInput {
    pub years: f64,
    pub months: f64,
    pub weeks: f64,
    pub days: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub milliseconds: f64,
    pub microseconds: f64,
    pub nanoseconds: f64,
}

impl DurationInput {
    /// Returns the value for a specific [`DurationUnit`].
    pub fn get(&self, unit: DurationUnit) -> f64 {
        match unit {
            DurationUnit::Years => self.years,
            DurationUnit::Months => self.months,
            DurationUnit::Weeks => self.weeks,
            DurationUnit::Days => self.days,
            DurationUnit::Hours => self.hours,
            DurationUnit::Minutes => self.minutes,
            DurationUnit::Seconds => self.seconds,
            DurationUnit::Milliseconds => self.milliseconds,
            DurationUnit::Microseconds => self.microseconds,
            DurationUnit::Nanoseconds => self.nanoseconds,
        }
    }

    /// Validates a duration record per ECMA-402 `IsValidDurationRecord`:
    /// - All fields must be finite integers (or zero).
    /// - Non-zero fields must not have mixed positive and negative signs.
    /// Returns `Ok(sign)` where `sign` is `-1`, `0`, or `1`.
    pub fn validate(&self) -> Result<i8, String> {
        let fields = [
            self.years,
            self.months,
            self.weeks,
            self.days,
            self.hours,
            self.minutes,
            self.seconds,
            self.milliseconds,
            self.microseconds,
            self.nanoseconds,
        ];
        let mut sign: i8 = 0;
        for (idx, &v) in fields.iter().enumerate() {
            if !v.is_finite() {
                return Err(format!(
                    "Invalid duration field '{}': must be finite",
                    DurationUnit::ALL[idx].plural_name()
                ));
            }
            if v.fract() != 0.0 {
                return Err(format!(
                    "Invalid duration field '{}': must be an integer",
                    DurationUnit::ALL[idx].plural_name()
                ));
            }
            if v > 0.0 {
                if sign < 0 {
                    return Err("Duration fields must not have mixed signs".into());
                }
                sign = 1;
            } else if v < 0.0 {
                if sign > 0 {
                    return Err("Duration fields must not have mixed signs".into());
                }
                sign = -1;
            }
        }
        Ok(sign)
    }

    /// Returns `true` if all 10 fields are zero.
    pub fn is_zero(&self) -> bool {
        DurationUnit::ALL.iter().all(|&u| self.get(u) == 0.0)
    }
}

/// Configuration options for [`DurationFormatter`].
#[derive(Clone, Debug)]
pub struct DurationFormatOptions {
    pub locale: String,
    pub style: DurationStyle,
    pub years: Option<DurationStyle>,
    pub years_display: Option<UnitDisplay>,
    pub months: Option<DurationStyle>,
    pub months_display: Option<UnitDisplay>,
    pub weeks: Option<DurationStyle>,
    pub weeks_display: Option<UnitDisplay>,
    pub days: Option<DurationStyle>,
    pub days_display: Option<UnitDisplay>,
    pub hours: Option<DurationStyle>,
    pub hours_display: Option<UnitDisplay>,
    pub minutes: Option<DurationStyle>,
    pub minutes_display: Option<UnitDisplay>,
    pub seconds: Option<DurationStyle>,
    pub seconds_display: Option<UnitDisplay>,
    pub milliseconds: Option<DurationStyle>,
    pub milliseconds_display: Option<UnitDisplay>,
    pub microseconds: Option<DurationStyle>,
    pub microseconds_display: Option<UnitDisplay>,
    pub nanoseconds: Option<DurationStyle>,
    pub nanoseconds_display: Option<UnitDisplay>,
    /// Optional fractional digits (0..=9) for sub-second folding in digital/numeric style.
    pub fractional_digits: Option<u8>,
}

impl Default for DurationFormatOptions {
    fn default() -> Self {
        Self::new("en-US", DurationStyle::Short)
    }
}

impl DurationFormatOptions {
    pub fn new(locale: impl Into<String>, style: DurationStyle) -> Self {
        Self {
            locale: locale.into(),
            style,
            years: None,
            years_display: None,
            months: None,
            months_display: None,
            weeks: None,
            weeks_display: None,
            days: None,
            days_display: None,
            hours: None,
            hours_display: None,
            minutes: None,
            minutes_display: None,
            seconds: None,
            seconds_display: None,
            milliseconds: None,
            milliseconds_display: None,
            microseconds: None,
            microseconds_display: None,
            nanoseconds: None,
            nanoseconds_display: None,
            fractional_digits: None,
        }
    }

    fn unit_style(&self, unit: DurationUnit) -> DurationStyle {
        let override_s = match unit {
            DurationUnit::Years => self.years,
            DurationUnit::Months => self.months,
            DurationUnit::Weeks => self.weeks,
            DurationUnit::Days => self.days,
            DurationUnit::Hours => self.hours,
            DurationUnit::Minutes => self.minutes,
            DurationUnit::Seconds => self.seconds,
            DurationUnit::Milliseconds => self.milliseconds,
            DurationUnit::Microseconds => self.microseconds,
            DurationUnit::Nanoseconds => self.nanoseconds,
        };
        if let Some(s) = override_s {
            return s;
        }
        if self.style == DurationStyle::Digital {
            match unit {
                DurationUnit::Years
                | DurationUnit::Months
                | DurationUnit::Weeks
                | DurationUnit::Days => DurationStyle::Short,
                _ => DurationStyle::Digital,
            }
        } else {
            self.style
        }
    }

    fn unit_display(&self, unit: DurationUnit) -> UnitDisplay {
        let override_d = match unit {
            DurationUnit::Years => self.years_display,
            DurationUnit::Months => self.months_display,
            DurationUnit::Weeks => self.weeks_display,
            DurationUnit::Days => self.days_display,
            DurationUnit::Hours => self.hours_display,
            DurationUnit::Minutes => self.minutes_display,
            DurationUnit::Seconds => self.seconds_display,
            DurationUnit::Milliseconds => self.milliseconds_display,
            DurationUnit::Microseconds => self.microseconds_display,
            DurationUnit::Nanoseconds => self.nanoseconds_display,
        };
        if let Some(d) = override_d {
            return d;
        }
        if self.style == DurationStyle::Digital {
            match unit {
                DurationUnit::Hours | DurationUnit::Minutes | DurationUnit::Seconds => {
                    UnitDisplay::Always
                }
                _ => UnitDisplay::Auto,
            }
        } else {
            UnitDisplay::Auto
        }
    }
}

/// One typed token emitted by `Intl.DurationFormat.prototype.formatToParts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationPart {
    pub kind: &'static str,
    pub value: String,
    pub unit: Option<&'static str>,
}

/// Localized unit label quadruplet `(long_one, long_other, short, narrow)`.
#[derive(Clone, Copy, Debug)]
struct UnitLabels {
    long_one: &'static str,
    long_other: &'static str,
    short: &'static str,
    narrow: &'static str,
    space_short: bool,
}

/// Complete 10-unit duration label table for one language.
#[derive(Clone, Copy, Debug)]
struct DurationUnitTable {
    lang: &'static str,
    decimal_sep: &'static str,
    group_sep: &'static str,
    grouping: GroupingStyle,
    list_sep: &'static str,
    list_and: &'static str,
    time_sep: &'static str,
    units: [UnitLabels; 10],
}

const fn ul(
    long_one: &'static str,
    long_other: &'static str,
    short: &'static str,
    narrow: &'static str,
    space_short: bool,
) -> UnitLabels {
    UnitLabels { long_one, long_other, short, narrow, space_short }
}

static DURATION_TABLES: &[DurationUnitTable] = &[
    // English (default)
    DurationUnitTable {
        lang: "en",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: ", ",
        time_sep: ":",
        units: [
            ul("year", "years", "yrs", "y", true),
            ul("month", "months", "mths", "m", true),
            ul("week", "weeks", "wks", "w", true),
            ul("day", "days", "days", "d", true),
            ul("hour", "hours", "hr", "h", true),
            ul("minute", "minutes", "min", "m", true),
            ul("second", "seconds", "sec", "s", true),
            ul("millisecond", "milliseconds", "ms", "ms", true),
            ul("microsecond", "microseconds", "μs", "μs", true),
            ul("nanosecond", "nanoseconds", "ns", "ns", true),
        ],
    },
    // Hindi
    DurationUnitTable {
        lang: "hi",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Indian,
        list_sep: ", ",
        list_and: " और ",
        time_sep: ":",
        units: [
            ul("वर्ष", "वर्ष", "वर्ष", "व", true),
            ul("माह", "माह", "माह", "म", true),
            ul("सप्ताह", "सप्ताह", "सप्ताह", "स", true),
            ul("दिन", "दिन", "दिन", "दि", true),
            ul("घंटा", "घंटे", "घं॰", "घं", true),
            ul("मिनट", "मिनट", "मि॰", "मि", true),
            ul("सेकंड", "सेकंड", "से॰", "से", true),
            ul("मिलीसेकंड", "मिलीसेकंड", "मि॰से॰", "मिसे", true),
            ul("माइक्रोसेकंड", "माइक्रोसेकंड", "मा॰से॰", "μs", true),
            ul("नैनोसेकंड", "नैनोसेकंड", "नै॰से॰", "ns", true),
        ],
    },
    // Urdu
    DurationUnitTable {
        lang: "ur",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Western,
        list_sep: "، ",
        list_and: " اور ",
        time_sep: ":",
        units: [
            ul("سال", "سال", "سال", "سال", true),
            ul("مہینہ", "مہینے", "ماہ", "ماہ", true),
            ul("ہفتہ", "ہفتے", "ہفتے", "ہفتہ", true),
            ul("دن", "دن", "دن", "دن", true),
            ul("گھنٹہ", "گھنٹے", "گھنٹے", "گھنٹہ", true),
            ul("منٹ", "منٹ", "منٹ", "منٹ", true),
            ul("سیکنڈ", "سیکنڈ", "سیکنڈ", "سیکنڈ", true),
            ul("ملی سیکنڈ", "ملی سیکنڈ", "ms", "ms", true),
            ul("مائیکرو سیکنڈ", "مائیکرو سیکنڈ", "μs", "μs", true),
            ul("نینو سیکنڈ", "نینو سیکنڈ", "ns", "ns", true),
        ],
    },
    // Odia
    DurationUnitTable {
        lang: "or",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Indian,
        list_sep: ", ",
        list_and: " ଏବଂ ",
        time_sep: ":",
        units: [
            ul("ବର୍ଷ", "ବର୍ଷ", "ବର୍ଷ", "ବ", true),
            ul("ମାସ", "ମାସ", "ମାସ", "ମା", true),
            ul("ସପ୍ତାହ", "ସପ୍ତାହ", "ସପ୍ତାହ", "ସ", true),
            ul("ଦିନ", "ଦିନ", "ଦିନ", "ଦି", true),
            ul("ଘଣ୍ଟା", "ଘଣ୍ଟା", "ଘଣ୍ଟା", "ଘ", true),
            ul("ମିନିଟ୍", "ମିନିଟ୍", "ମି.", "ମି", true),
            ul("ସେକେଣ୍ଡ", "ସେକେଣ୍ଡ", "ସେ.", "ସେ", true),
            ul("ମିଲିସେକେଣ୍ଡ", "ମିଲିସେକେଣ୍ଡ", "ମି.ସେ.", "ms", true),
            ul("ମାଇକ୍ରୋସେକେଣ୍ଡ", "ମାଇକ୍ରୋସେକେଣ୍ଡ", "μs", "μs", true),
            ul("ନାନୋସେକେଣ୍ଡ", "ନାନୋସେକେଣ୍ଡ", "ns", "ns", true),
        ],
    },
    // Assamese
    DurationUnitTable {
        lang: "as",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Indian,
        list_sep: ", ",
        list_and: " আৰু ",
        time_sep: ":",
        units: [
            ul("বছৰ", "বছৰ", "বছৰ", "ব", true),
            ul("মাহ", "মাহ", "মাহ", "মা", true),
            ul("সপ্তাহ", "সপ্তাহ", "সপ্তাহ", "স", true),
            ul("দিন", "দিন", "দিন", "দি", true),
            ul("ঘণ্টা", "ঘণ্টা", "ঘণ্টা", "ঘ", true),
            ul("মিনিট", "মিনিট", "মি.", "মি", true),
            ul("ছেকেণ্ড", "ছেকেণ্ড", "ছে.", "ছে", true),
            ul("মিলিছেকেণ্ড", "মিলিছেকেণ্ড", "মি.ছে.", "ms", true),
            ul("মাইক্ৰ’ছেকেণ্ড", "মাইক্ৰ’ছেকেণ্ড", "μs", "μs", true),
            ul("নেনোছেকেণ্ড", "নেনোছেকেণ্ড", "ns", "ns", true),
        ],
    },
    // Korean
    DurationUnitTable {
        lang: "ko",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::EastAsian,
        list_sep: " ",
        list_and: " ",
        time_sep: ":",
        units: [
            ul("년", "년", "년", "년", false),
            ul("개월", "개월", "개월", "개월", false),
            ul("주", "주", "주", "주", false),
            ul("일", "일", "일", "일", false),
            ul("시간", "시간", "시간", "시간", false),
            ul("분", "분", "분", "분", false),
            ul("초", "초", "초", "초", false),
            ul("밀리초", "밀리초", "ms", "ms", false),
            ul("마이크로초", "마이크로초", "μs", "μs", false),
            ul("나노초", "나노초", "ns", "ns", false),
        ],
    },
    // Portuguese (Brazil)
    DurationUnitTable {
        lang: "pt",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " e ",
        time_sep: ":",
        units: [
            ul("ano", "anos", "anos", "a", true),
            ul("mês", "meses", "meses", "m", true),
            ul("semana", "semanas", "sem.", "sem.", true),
            ul("dia", "dias", "dias", "d", true),
            ul("hora", "horas", "h", "h", true),
            ul("minuto", "minutos", "min", "min", true),
            ul("segundo", "segundos", "s", "s", true),
            ul("milissegundo", "milissegundos", "ms", "ms", true),
            ul("microssegundo", "microssegundos", "μs", "μs", true),
            ul("nanossegundo", "nanossegundos", "ns", "ns", true),
        ],
    },
    // Italian
    DurationUnitTable {
        lang: "it",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " e ",
        time_sep: ":",
        units: [
            ul("anno", "anni", "anni", "a", true),
            ul("mese", "mesi", "mesi", "m", true),
            ul("settimana", "settimane", "sett.", "sett.", true),
            ul("giorno", "giorni", "gg", "g", true),
            ul("ora", "ore", "h", "h", true),
            ul("minuto", "minuti", "min", "min", true),
            ul("secondo", "secondi", "s", "s", true),
            ul("millisecondo", "millisecondi", "ms", "ms", true),
            ul("microsecondo", "microsecondi", "μs", "μs", true),
            ul("nanosecondo", "nanosecondi", "ns", "ns", true),
        ],
    },
    // Dutch
    DurationUnitTable {
        lang: "nl",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " en ",
        time_sep: ":",
        units: [
            ul("jaar", "jaar", "jr", "jr", true),
            ul("maand", "maanden", "mnd", "m", true),
            ul("week", "weken", "wk", "w", true),
            ul("dag", "dagen", "dgn", "d", true),
            ul("uur", "uur", "uur", "u", true),
            ul("minuut", "minuten", "min", "m", true),
            ul("seconde", "seconden", "sec", "s", true),
            ul("milliseconde", "milliseconden", "ms", "ms", true),
            ul("microseconde", "microseconden", "μs", "μs", true),
            ul("nanoseconde", "nanoseconden", "ns", "ns", true),
        ],
    },
    // Turkish
    DurationUnitTable {
        lang: "tr",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " ve ",
        time_sep: ":",
        units: [
            ul("yıl", "yıl", "yıl", "y", true),
            ul("ay", "ay", "ay", "ay", true),
            ul("hafta", "hafta", "hf.", "h", true),
            ul("gün", "gün", "gün", "g", true),
            ul("saat", "saat", "sa.", "sa", true),
            ul("dakika", "dakika", "dk.", "dk", true),
            ul("saniye", "saniye", "sn.", "sn", true),
            ul("milisaniye", "milisaniye", "ms", "ms", true),
            ul("mikrosaniye", "mikrosaniye", "μs", "μs", true),
            ul("nanosaniye", "nanosaniye", "ns", "ns", true),
        ],
    },
    // Vietnamese
    DurationUnitTable {
        lang: "vi",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " và ",
        time_sep: ":",
        units: [
            ul("năm", "năm", "năm", "năm", true),
            ul("tháng", "tháng", "tháng", "th", true),
            ul("tuần", "tuần", "tuần", "t", true),
            ul("ngày", "ngày", "ngày", "ng", true),
            ul("giờ", "giờ", "giờ", "g", true),
            ul("phút", "phút", "phút", "p", true),
            ul("giây", "giây", "giây", "gi", true),
            ul("mili giây", "mili giây", "ms", "ms", true),
            ul("micrô giây", "micrô giây", "μs", "μs", true),
            ul("nano giây", "nano giây", "ns", "ns", true),
        ],
    },
    // Thai
    DurationUnitTable {
        lang: "th",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::Western,
        list_sep: " ",
        list_and: " ",
        time_sep: ":",
        units: [
            ul("ปี", "ปี", "ปี", "ปี", true),
            ul("เดือน", "เดือน", "เดือน", "ด.", true),
            ul("สัปดาห์", "สัปดาห์", "สัปดาห์", "สัปดาห์", true),
            ul("วัน", "วัน", "วัน", "วัน", true),
            ul("ชั่วโมง", "ชั่วโมง", "ชม.", "ชม.", true),
            ul("นาที", "นาที", "นาที", "น.", true),
            ul("วินาที", "วินาที", "วิ", "วิ", true),
            ul("มิลลิวินาที", "มิลลิวินาที", "มิลลิวินาที", "ms", true),
            ul("ไมโครวินาที", "ไมโครวินาที", "μs", "μs", true),
            ul("นาโนวินาที", "นาโนวินาที", "ns", "ns", true),
        ],
    },
    // Indonesian
    DurationUnitTable {
        lang: "id",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " dan ",
        time_sep: ".",
        units: [
            ul("tahun", "tahun", "thn", "thn", true),
            ul("bulan", "bulan", "bln", "bln", true),
            ul("minggu", "minggu", "mgg", "mgg", true),
            ul("hari", "hari", "hr", "hr", true),
            ul("jam", "jam", "j", "j", true),
            ul("menit", "menit", "mnt", "mnt", true),
            ul("detik", "detik", "dtk", "dtk", true),
            ul("milidetik", "milidetik", "mdtk", "ms", true),
            ul("mikrodetik", "mikrodetik", "μdtk", "μs", true),
            ul("nanodetik", "nanodetik", "ndtk", "ns", true),
        ],
    },
    // Polish
    DurationUnitTable {
        lang: "pl",
        decimal_sep: ",",
        group_sep: "\u{00A0}",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " i ",
        time_sep: ":",
        units: [
            ul("rok", "lat", "lat", "r.", true),
            ul("miesiąc", "miesięcy", "mies.", "mies.", true),
            ul("tydzień", "tygodni", "tyg.", "tyg.", true),
            ul("dzień", "dni", "dni", "dn.", true),
            ul("godzina", "godzin", "godz.", "g.", true),
            ul("minuta", "minut", "min", "min", true),
            ul("sekunda", "sekund", "sek.", "s", true),
            ul("milisekunda", "milisekund", "ms", "ms", true),
            ul("mikrosekunda", "mikrosekund", "μs", "μs", true),
            ul("nanosekunda", "nanosekund", "ns", "ns", true),
        ],
    },
    // French
    DurationUnitTable {
        lang: "fr",
        decimal_sep: ",",
        group_sep: "\u{202F}",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " et ",
        time_sep: ":",
        units: [
            ul("an", "ans", "ans", "a", true),
            ul("mois", "mois", "mois", "m", true),
            ul("semaine", "semaines", "sem.", "sem.", true),
            ul("jour", "jours", "j", "j", true),
            ul("heure", "heures", "h", "h", true),
            ul("minute", "minutes", "min", "min", true),
            ul("seconde", "secondes", "s", "s", true),
            ul("milliseconde", "millisecondes", "ms", "ms", true),
            ul("microseconde", "microsecondes", "μs", "μs", true),
            ul("nanoseconde", "nanosecondes", "ns", "ns", true),
        ],
    },
    // German
    DurationUnitTable {
        lang: "de",
        decimal_sep: ",",
        group_sep: ".",
        grouping: GroupingStyle::Western,
        list_sep: ", ",
        list_and: " und ",
        time_sep: ":",
        units: [
            ul("Jahr", "Jahre", "J.", "J", true),
            ul("Monat", "Monate", "Mon.", "M", true),
            ul("Woche", "Wochen", "Wo.", "W", true),
            ul("Tag", "Tage", "Tg.", "T", true),
            ul("Stunde", "Stunden", "Std.", "Std.", true),
            ul("Minute", "Minuten", "Min.", "Min.", true),
            ul("Sekunde", "Sekunden", "Sek.", "Sek.", true),
            ul("Millisekunde", "Millisekunden", "ms", "ms", true),
            ul("Mikrosekunde", "Mikrosekunden", "μs", "μs", true),
            ul("Nanosekunde", "Nanosekunden", "ns", "ns", true),
        ],
    },
    // Japanese
    DurationUnitTable {
        lang: "ja",
        decimal_sep: ".",
        group_sep: ",",
        grouping: GroupingStyle::EastAsian,
        list_sep: "",
        list_and: "",
        time_sep: ":",
        units: [
            ul("年", "年", "年", "年", false),
            ul("か月", "か月", "か月", "か月", false),
            ul("週間", "週間", "週間", "週間", false),
            ul("日", "日", "日", "日", false),
            ul("時間", "時間", "時間", "時間", false),
            ul("分", "分", "分", "分", false),
            ul("秒", "秒", "秒", "秒", false),
            ul("ミリ秒", "ミリ秒", "ms", "ms", false),
            ul("マイクロ秒", "マイクロ秒", "μs", "μs", false),
            ul("ナノ秒", "ナノ秒", "ns", "ns", false),
        ],
    },
];

fn resolve_duration_table(locale: &str) -> &'static DurationUnitTable {
    let lang = ParsedLocale::parse(locale)
        .map(|p| p.language)
        .unwrap_or_else(|_| "en".to_string());
    DURATION_TABLES
        .iter()
        .find(|t| t.lang == lang)
        .unwrap_or(&DURATION_TABLES[0])
}

/// TC39 Stage 4 `Intl.DurationFormat` formatter.
#[derive(Clone, Debug)]
pub struct DurationFormatter {
    options: DurationFormatOptions,
    table: &'static DurationUnitTable,
}

impl DurationFormatter {
    /// Constructs and validates a new [`DurationFormatter`].
    pub fn new(options: DurationFormatOptions) -> Result<Self, String> {
        if let Some(fd) = options.fractional_digits
            && fd > 9
        {
            return Err(format!("fractionalDigits out of range (0..=9): {fd}"));
        }
        let table = resolve_duration_table(&options.locale);
        Ok(Self { options, table })
    }

    /// Formats a [`DurationInput`] into a localized string.
    pub fn format(&self, input: &DurationInput) -> Result<String, String> {
        let parts = self.format_to_parts(input)?;
        let mut out = String::new();
        for p in parts {
            out.push_str(&p.value);
        }
        Ok(out)
    }

    /// Formats a [`DurationInput`] into typed [`DurationPart`] tokens (`formatToParts`).
    pub fn format_to_parts(&self, input: &DurationInput) -> Result<Vec<DurationPart>, String> {
        let sign = input.validate()?;

        if self.options.style == DurationStyle::Digital {
            return Ok(self.format_digital_parts(input, sign));
        }

        let mut unit_groups: Vec<Vec<DurationPart>> = Vec::new();
        let mut emitted_sign = false;

        for (idx, &unit) in DurationUnit::ALL.iter().enumerate() {
            let val = input.get(unit);
            let display = self.options.unit_display(unit);
            if val == 0.0 && display == UnitDisplay::Auto {
                continue;
            }
            let style = self.options.unit_style(unit);
            let show_minus = sign < 0 && !emitted_sign;
            if show_minus {
                emitted_sign = true;
            }
            let group = self.format_single_unit_parts(idx, unit, val.abs(), style, show_minus);
            unit_groups.push(group);
        }

        // If all units were zero and none had `display: "always"`, emit `0 seconds` (or locale equivalent).
        if unit_groups.is_empty() {
            let sec_idx = 6usize;
            let style = self.options.unit_style(DurationUnit::Seconds);
            unit_groups.push(self.format_single_unit_parts(
                sec_idx,
                DurationUnit::Seconds,
                0.0,
                style,
                false,
            ));
        }

        Ok(self.join_unit_groups(unit_groups))
    }

    fn format_single_unit_parts(
        &self,
        unit_idx: usize,
        unit: DurationUnit,
        abs_val: f64,
        style: DurationStyle,
        show_minus: bool,
    ) -> Vec<DurationPart> {
        let mut parts = Vec::new();
        let u_name = Some(unit.singular_name());
        if show_minus {
            parts.push(DurationPart { kind: "minusSign", value: "-".into(), unit: u_name });
        }

        let int_str = format!("{:.0}", abs_val);
        let grouped = group_digits(&int_str, self.table.grouping, self.table.group_sep);
        if grouped.contains(self.table.group_sep) && !self.table.group_sep.is_empty() {
            for (i, chunk) in grouped.split(self.table.group_sep).enumerate() {
                if i > 0 {
                    parts.push(DurationPart {
                        kind: "group",
                        value: self.table.group_sep.into(),
                        unit: u_name,
                    });
                }
                parts.push(DurationPart { kind: "integer", value: chunk.into(), unit: u_name });
            }
        } else {
            parts.push(DurationPart { kind: "integer", value: grouped, unit: u_name });
        }

        let labels = &self.table.units[unit_idx];
        let is_one = select_extra_plural(self.table.lang, false, abs_val) == PluralCategory::One;
        let (sep, label) = match style {
            DurationStyle::Long => {
                let l = if is_one { labels.long_one } else { labels.long_other };
                let s = if labels.space_short { " " } else { "" };
                (s, l)
            }
            DurationStyle::Short => {
                let s = if labels.space_short { " " } else { "" };
                (s, labels.short)
            }
            DurationStyle::Narrow => ("", labels.narrow),
            DurationStyle::Digital => ("", labels.narrow),
        };

        if !sep.is_empty() {
            parts.push(DurationPart { kind: "literal", value: sep.into(), unit: u_name });
        }
        parts.push(DurationPart { kind: "unit", value: label.into(), unit: u_name });
        parts
    }

    fn format_digital_parts(&self, input: &DurationInput, sign: i8) -> Vec<DurationPart> {
        let mut groups: Vec<Vec<DurationPart>> = Vec::new();
        let mut emitted_sign = false;

        // Date-like prefix units (years, months, weeks, days) rendered in short style if non-zero or always.
        for (idx, &unit) in [
            DurationUnit::Years,
            DurationUnit::Months,
            DurationUnit::Weeks,
            DurationUnit::Days,
        ]
        .iter()
        .enumerate()
        {
            let v = input.get(unit);
            if v != 0.0 || self.options.unit_display(unit) == UnitDisplay::Always {
                let show_minus = sign < 0 && !emitted_sign;
                if show_minus {
                    emitted_sign = true;
                }
                groups.push(self.format_single_unit_parts(
                    idx,
                    unit,
                    v.abs(),
                    self.options.unit_style(unit),
                    show_minus,
                ));
            }
        }

        // Digital clock block: HH:MM:SS[.fff]
        let mut clock_parts: Vec<DurationPart> = Vec::new();
        if sign < 0 && !emitted_sign {
            clock_parts.push(DurationPart {
                kind: "minusSign",
                value: "-".into(),
                unit: Some("hour"),
            });
        }

        let hrs = input.hours.abs() as u64;
        let mins = input.minutes.abs() as u64;
        let secs = input.seconds.abs() as u64;
        let sub_ns: u64 = (input.milliseconds.abs() as u64) * 1_000_000
            + (input.microseconds.abs() as u64) * 1_000
            + (input.nanoseconds.abs() as u64);

        let extra_secs = sub_ns / 1_000_000_000;
        let rem_ns = sub_ns % 1_000_000_000;
        let total_secs = secs + extra_secs;

        let show_hours = hrs > 0 || self.options.unit_display(DurationUnit::Hours) == UnitDisplay::Always;
        if show_hours {
            clock_parts.push(DurationPart {
                kind: "integer",
                value: hrs.to_string(),
                unit: Some("hour"),
            });
            clock_parts.push(DurationPart {
                kind: "literal",
                value: self.table.time_sep.into(),
                unit: None,
            });
        }

        let min_str = if show_hours { format!("{mins:02}") } else { mins.to_string() };
        clock_parts.push(DurationPart {
            kind: "integer",
            value: min_str,
            unit: Some("minute"),
        });
        clock_parts.push(DurationPart {
            kind: "literal",
            value: self.table.time_sep.into(),
            unit: None,
        });
        clock_parts.push(DurationPart {
            kind: "integer",
            value: format!("{total_secs:02}"),
            unit: Some("second"),
        });

        let frac_digits = self.options.fractional_digits.unwrap_or_else(|| {
            if rem_ns == 0 {
                0
            } else if rem_ns % 1_000_000 == 0 {
                3
            } else if rem_ns % 1_000 == 0 {
                6
            } else {
                9
            }
        });

        if frac_digits > 0 {
            let full9 = format!("{rem_ns:09}");
            let sliced = &full9[..frac_digits as usize];
            clock_parts.push(DurationPart {
                kind: "decimal",
                value: self.table.decimal_sep.into(),
                unit: Some("second"),
            });
            clock_parts.push(DurationPart {
                kind: "fraction",
                value: sliced.to_string(),
                unit: Some("second"),
            });
        }

        groups.push(clock_parts);
        self.join_unit_groups(groups)
    }

    fn join_unit_groups(&self, groups: Vec<Vec<DurationPart>>) -> Vec<DurationPart> {
        let len = groups.len();
        let mut out = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            if i > 0 {
                let sep = match self.options.style {
                    DurationStyle::Narrow => " ",
                    DurationStyle::Long if i + 1 == len => self.table.list_and,
                    _ => self.table.list_sep,
                };
                if !sep.is_empty() {
                    out.push(DurationPart { kind: "literal", value: sep.into(), unit: None });
                }
            }
            out.extend(group);
        }
        out
    }
}

// ============================================================================
// PART 3: EMBEDDED IANA TIMEZONE DATABASE (~65 GLOBAL ZONES + DST EVALUATOR)
// ============================================================================

/// DST observation rule family used by the embedded IANA timezone evaluator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DstRuleKind {
    /// Fixed UTC offset year-round (no Daylight Saving Time).
    None,
    /// North American DST: 2nd Sunday of March 02:00 local -> 1st Sunday of November 02:00 local.
    UsNorthAmerica,
    /// European Union / UK / Switzerland DST: last Sunday of March 01:00 UTC -> last Sunday of October 01:00 UTC.
    EuropeEu,
    /// Southern Australia (NSW, VIC, SA, TAS, ACT): 1st Sunday of October 02:00 local -> 1st Sunday of April 03:00 local.
    AustraliaSouth,
    /// New Zealand: last Sunday of September 02:00 local -> 1st Sunday of April 03:00 local.
    NewZealand,
    /// Chile (Santiago): 1st Sunday of September 00:00 local -> 1st Sunday of April 00:00 local.
    Chile,
    /// Israel: Friday before last Sunday of March 02:00 local -> last Sunday of October 02:00 local.
    Israel,
    /// Egypt: last Friday of April 00:00 local -> last Thursday of October 24:00 local.
    Egypt,
    /// Cuba: 2nd Sunday of March 00:00 local -> 1st Sunday of November 01:00 local.
    Cuba,
}

/// Embedded IANA timezone descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IanaTimezone {
    pub id: &'static str,
    pub region: &'static str,
    pub country_code: &'static str,
    pub std_offset_secs: i32,
    pub dst_offset_secs: i32,
    pub std_abbr: &'static str,
    pub dst_abbr: &'static str,
    pub dst_rule: DstRuleKind,
}

const fn tz(
    id: &'static str,
    region: &'static str,
    country_code: &'static str,
    std_mins: i32,
    dst_mins: i32,
    std_abbr: &'static str,
    dst_abbr: &'static str,
    dst_rule: DstRuleKind,
) -> IanaTimezone {
    IanaTimezone {
        id,
        region,
        country_code,
        std_offset_secs: std_mins * 60,
        dst_offset_secs: dst_mins * 60,
        std_abbr,
        dst_abbr,
        dst_rule,
    }
}

/// 65 major global IANA timezones covering Asia, Europe, Americas, Africa, Oceania, and UTC.
pub static IANA_TIMEZONES: &[IanaTimezone] = &[
    // --- UTC / Etc (1) ---
    tz("Etc/UTC", "Etc", "00", 0, 0, "UTC", "UTC", DstRuleKind::None),

    // --- Asia (21) ---
    tz("Asia/Kolkata", "Asia", "IN", 330, 330, "IST", "IST", DstRuleKind::None),
    tz("Asia/Kathmandu", "Asia", "NP", 345, 345, "NPT", "NPT", DstRuleKind::None),
    tz("Asia/Colombo", "Asia", "LK", 330, 330, "IST", "IST", DstRuleKind::None),
    tz("Asia/Dhaka", "Asia", "BD", 360, 360, "BST", "BST", DstRuleKind::None),
    tz("Asia/Karachi", "Asia", "PK", 300, 300, "PKT", "PKT", DstRuleKind::None),
    tz("Asia/Kabul", "Asia", "AF", 270, 270, "AFT", "AFT", DstRuleKind::None),
    tz("Asia/Yangon", "Asia", "MM", 390, 390, "MMT", "MMT", DstRuleKind::None),
    tz("Asia/Bangkok", "Asia", "TH", 420, 420, "ICT", "ICT", DstRuleKind::None),
    tz("Asia/Ho_Chi_Minh", "Asia", "VN", 420, 420, "ICT", "ICT", DstRuleKind::None),
    tz("Asia/Jakarta", "Asia", "ID", 420, 420, "WIB", "WIB", DstRuleKind::None),
    tz("Asia/Makassar", "Asia", "ID", 480, 480, "WITA", "WITA", DstRuleKind::None),
    tz("Asia/Singapore", "Asia", "SG", 480, 480, "SGT", "SGT", DstRuleKind::None),
    tz("Asia/Kuala_Lumpur", "Asia", "MY", 480, 480, "MYT", "MYT", DstRuleKind::None),
    tz("Asia/Manila", "Asia", "PH", 480, 480, "PST", "PST", DstRuleKind::None),
    tz("Asia/Shanghai", "Asia", "CN", 480, 480, "CST", "CST", DstRuleKind::None),
    tz("Asia/Hong_Kong", "Asia", "HK", 480, 480, "HKT", "HKT", DstRuleKind::None),
    tz("Asia/Taipei", "Asia", "TW", 480, 480, "CST", "CST", DstRuleKind::None),
    tz("Asia/Seoul", "Asia", "KR", 540, 540, "KST", "KST", DstRuleKind::None),
    tz("Asia/Tokyo", "Asia", "JP", 540, 540, "JST", "JST", DstRuleKind::None),
    tz("Asia/Dubai", "Asia", "AE", 240, 240, "GST", "GST", DstRuleKind::None),
    tz("Asia/Riyadh", "Asia", "SA", 180, 180, "AST", "AST", DstRuleKind::None),
    tz("Asia/Jerusalem", "Asia", "IL", 120, 180, "IST", "IDT", DstRuleKind::Israel),
    tz("Asia/Tehran", "Asia", "IR", 210, 210, "IRST", "IRST", DstRuleKind::None),
    tz("Asia/Tashkent", "Asia", "UZ", 300, 300, "UZT", "UZT", DstRuleKind::None),
    tz("Asia/Almaty", "Asia", "KZ", 300, 300, "QYZT", "QYZT", DstRuleKind::None),

    // --- Europe (15) ---
    tz("Europe/London", "Europe", "GB", 0, 60, "GMT", "BST", DstRuleKind::EuropeEu),
    tz("Europe/Dublin", "Europe", "IE", 0, 60, "GMT", "IST", DstRuleKind::EuropeEu),
    tz("Europe/Lisbon", "Europe", "PT", 0, 60, "WET", "WEST", DstRuleKind::EuropeEu),
    tz("Europe/Paris", "Europe", "FR", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Berlin", "Europe", "DE", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Madrid", "Europe", "ES", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Rome", "Europe", "IT", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Amsterdam", "Europe", "NL", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Zurich", "Europe", "CH", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Warsaw", "Europe", "PL", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Stockholm", "Europe", "SE", 60, 120, "CET", "CEST", DstRuleKind::EuropeEu),
    tz("Europe/Athens", "Europe", "GR", 120, 180, "EET", "EEST", DstRuleKind::EuropeEu),
    tz("Europe/Helsinki", "Europe", "FI", 120, 180, "EET", "EEST", DstRuleKind::EuropeEu),
    tz("Europe/Kyiv", "Europe", "UA", 120, 180, "EET", "EEST", DstRuleKind::EuropeEu),
    tz("Europe/Istanbul", "Europe", "TR", 180, 180, "TRT", "TRT", DstRuleKind::None),
    tz("Europe/Moscow", "Europe", "RU", 180, 180, "MSK", "MSK", DstRuleKind::None),

    // --- Americas (16) ---
    tz("America/New_York", "America", "US", -300, -240, "EST", "EDT", DstRuleKind::UsNorthAmerica),
    tz("America/Chicago", "America", "US", -360, -300, "CST", "CDT", DstRuleKind::UsNorthAmerica),
    tz("America/Denver", "America", "US", -420, -360, "MST", "MDT", DstRuleKind::UsNorthAmerica),
    tz("America/Phoenix", "America", "US", -420, -420, "MST", "MST", DstRuleKind::None),
    tz("America/Los_Angeles", "America", "US", -480, -420, "PST", "PDT", DstRuleKind::UsNorthAmerica),
    tz("America/Anchorage", "America", "US", -540, -480, "AKST", "AKDT", DstRuleKind::UsNorthAmerica),
    tz("America/Toronto", "America", "CA", -300, -240, "EST", "EDT", DstRuleKind::UsNorthAmerica),
    tz("America/Vancouver", "America", "CA", -480, -420, "PST", "PDT", DstRuleKind::UsNorthAmerica),
    tz("America/St_Johns", "America", "CA", -210, -150, "NST", "NDT", DstRuleKind::UsNorthAmerica),
    tz("America/Mexico_City", "America", "MX", -360, -360, "CST", "CST", DstRuleKind::None),
    tz("America/Havana", "America", "CU", -300, -240, "CST", "CDT", DstRuleKind::Cuba),
    tz("America/Bogota", "America", "CO", -300, -300, "COT", "COT", DstRuleKind::None),
    tz("America/Lima", "America", "PE", -300, -300, "PET", "PET", DstRuleKind::None),
    tz("America/Santiago", "America", "CL", -240, -180, "CLT", "CLST", DstRuleKind::Chile),
    tz("America/Sao_Paulo", "America", "BR", -180, -180, "BRT", "BRT", DstRuleKind::None),
    tz("America/Argentina/Buenos_Aires", "America", "AR", -180, -180, "ART", "ART", DstRuleKind::None),

    // --- Africa (7) ---
    tz("Africa/Cairo", "Africa", "EG", 120, 180, "EET", "EEST", DstRuleKind::Egypt),
    tz("Africa/Johannesburg", "Africa", "ZA", 120, 120, "SAST", "SAST", DstRuleKind::None),
    tz("Africa/Lagos", "Africa", "NG", 60, 60, "WAT", "WAT", DstRuleKind::None),
    tz("Africa/Nairobi", "Africa", "KE", 180, 180, "EAT", "EAT", DstRuleKind::None),
    tz("Africa/Casablanca", "Africa", "MA", 60, 60, "WEST", "WEST", DstRuleKind::None),
    tz("Africa/Accra", "Africa", "GH", 0, 0, "GMT", "GMT", DstRuleKind::None),
    tz("Africa/Addis_Ababa", "Africa", "ET", 180, 180, "EAT", "EAT", DstRuleKind::None),

    // --- Oceania / Pacific (6) ---
    tz("Australia/Sydney", "Australia", "AU", 600, 660, "AEST", "AEDT", DstRuleKind::AustraliaSouth),
    tz("Australia/Melbourne", "Australia", "AU", 600, 660, "AEST", "AEDT", DstRuleKind::AustraliaSouth),
    tz("Australia/Brisbane", "Australia", "AU", 600, 600, "AEST", "AEST", DstRuleKind::None),
    tz("Australia/Adelaide", "Australia", "AU", 570, 630, "ACST", "ACDT", DstRuleKind::AustraliaSouth),
    tz("Australia/Perth", "Australia", "AU", 480, 480, "AWST", "AWST", DstRuleKind::None),
    tz("Pacific/Auckland", "Pacific", "NZ", 720, 780, "NZST", "NZDT", DstRuleKind::NewZealand),
    tz("Pacific/Honolulu", "Pacific", "US", -600, -600, "HST", "HST", DstRuleKind::None),
];

/// Canonical IANA Link aliases (legacy / shorthand ID -> canonical IANA ID).
pub static IANA_LINKS: &[(&str, &str)] = &[
    ("UTC", "Etc/UTC"),
    ("GMT", "Etc/UTC"),
    ("Etc/GMT", "Etc/UTC"),
    ("Z", "Etc/UTC"),
    ("Asia/Calcutta", "Asia/Kolkata"),
    ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
    ("Asia/Katmandu", "Asia/Kathmandu"),
    ("Asia/Dacca", "Asia/Dhaka"),
    ("Asia/Rangoon", "Asia/Yangon"),
    ("Asia/Tel_Aviv", "Asia/Jerusalem"),
    ("Asia/Chongqing", "Asia/Shanghai"),
    ("Europe/Kiev", "Europe/Kyiv"),
    ("GB", "Europe/London"),
    ("US/Eastern", "America/New_York"),
    ("US/Central", "America/Chicago"),
    ("US/Mountain", "America/Denver"),
    ("US/Pacific", "America/Los_Angeles"),
    ("US/Alaska", "America/Anchorage"),
    ("US/Hawaii", "Pacific/Honolulu"),
    ("Canada/Eastern", "America/Toronto"),
    ("Canada/Pacific", "America/Vancouver"),
    ("Brazil/East", "America/Sao_Paulo"),
    ("Australia/Canberra", "Australia/Sydney"),
    ("NZ", "Pacific/Auckland"),
    ("Japan", "Asia/Tokyo"),
    ("ROK", "Asia/Seoul"),
    ("Singapore", "Asia/Singapore"),
    ("Turkey", "Europe/Istanbul"),
    ("Egypt", "Africa/Cairo"),
    ("Israel", "Asia/Jerusalem"),
];

/// Looks up an [`IanaTimezone`] by canonical ID or legacy alias (case-insensitive).
pub fn lookup_timezone(id: &str) -> Option<&'static IanaTimezone> {
    let trimmed = id.trim();
    if let Some(found) = IANA_TIMEZONES.iter().find(|t| t.id.eq_ignore_ascii_case(trimmed)) {
        return Some(found);
    }
    if let Some((_, canonical)) = IANA_LINKS.iter().find(|(alias, _)| alias.eq_ignore_ascii_case(trimmed)) {
        return IANA_TIMEZONES.iter().find(|t| t.id == *canonical);
    }
    None
}

/// Lists all embedded IANA timezones in a given region (e.g. `"Asia"`, `"Europe"`, `"America"`).
pub fn list_timezones_by_region(region: &str) -> Vec<&'static IanaTimezone> {
    IANA_TIMEZONES
        .iter()
        .filter(|t| t.region.eq_ignore_ascii_case(region))
        .collect()
}

// ----------------------------------------------------------------------------
// Civil Date <-> Unix Epoch Math (Howard Hinnant's proleptic Gregorian algorithm)

/// Returns `true` if `year` is a Gregorian leap year.
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Number of days in `month` (1..=12) of `year`.
pub const fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Converts a civil Gregorian date `(year, month: 1..=12, day: 1..=31)` into days since 1970-01-01.
pub const fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let y = (year as i64) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Converts days since 1970-01-01 into `(year, month: 1..=12, day: 1..=31)`.
pub const fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m as u8, d as u8)
}

/// Day of week from days since 1970-01-01: `0` = Sunday, `1` = Monday, ..., `6` = Saturday.
pub const fn weekday_from_days(days: i64) -> u8 {
    // 1970-01-01 was a Thursday (4).
    let rem = (days + 4).rem_euclid(7);
    rem as u8
}

/// Computes the day-of-month (1..=31) of the `nth` occurrence (1-based) of `target_wd` (0=Sun..6=Sat).
pub const fn nth_weekday_of_month(year: i32, month: u8, target_wd: u8, nth: u8) -> u8 {
    let first_wd = weekday_from_days(days_from_civil(year, month, 1));
    let delta = (target_wd + 7 - first_wd) % 7;
    1 + delta + (nth - 1) * 7
}

/// Computes the day-of-month (1..=31) of the last occurrence of `target_wd` (0=Sun..6=Sat) in `month`.
pub const fn last_weekday_of_month(year: i32, month: u8, target_wd: u8) -> u8 {
    let dim = days_in_month(year, month);
    let last_wd = weekday_from_days(days_from_civil(year, month, dim));
    let back = (last_wd + 7 - target_wd) % 7;
    dim - back
}

/// Converts a UTC civil date/time to Unix epoch seconds.
pub const fn utc_epoch_secs(year: i32, month: u8, day: u8, hour: u8, min: u8, sec: u8) -> i64 {
    days_from_civil(year, month, day) * 86_400
        + (hour as i64) * 3_600
        + (min as i64) * 60
        + (sec as i64)
}

/// Computes the `(dst_start_utc_secs, dst_end_utc_secs)` transition pair for `tz` in `year`.
/// Note: For Southern Hemisphere zones, `dst_end_utc_secs < dst_start_utc_secs` within a calendar year.
pub fn dst_transitions_for_year(tz: &IanaTimezone, year: i32) -> Option<(i64, i64)> {
    let std = tz.std_offset_secs as i64;
    let dst = tz.dst_offset_secs as i64;
    match tz.dst_rule {
        DstRuleKind::None => None,
        DstRuleKind::UsNorthAmerica => {
            let start_day = nth_weekday_of_month(year, 3, 0, 2);
            let end_day = nth_weekday_of_month(year, 11, 0, 1);
            // 02:00 local standard -> UTC, 02:00 local DST -> UTC
            let start_utc = utc_epoch_secs(year, 3, start_day, 2, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 11, end_day, 2, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::EuropeEu => {
            let start_day = last_weekday_of_month(year, 3, 0);
            let end_day = last_weekday_of_month(year, 10, 0);
            // EU transitions happen simultaneously at 01:00 UTC.
            let start_utc = utc_epoch_secs(year, 3, start_day, 1, 0, 0);
            let end_utc = utc_epoch_secs(year, 10, end_day, 1, 0, 0);
            Some((start_utc, end_utc))
        }
        DstRuleKind::AustraliaSouth => {
            let start_day = nth_weekday_of_month(year, 10, 0, 1);
            let end_day = nth_weekday_of_month(year, 4, 0, 1);
            let start_utc = utc_epoch_secs(year, 10, start_day, 2, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 4, end_day, 3, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::NewZealand => {
            let start_day = last_weekday_of_month(year, 9, 0);
            let end_day = nth_weekday_of_month(year, 4, 0, 1);
            let start_utc = utc_epoch_secs(year, 9, start_day, 2, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 4, end_day, 3, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::Chile => {
            let start_day = nth_weekday_of_month(year, 9, 0, 1);
            let end_day = nth_weekday_of_month(year, 4, 0, 1);
            let start_utc = utc_epoch_secs(year, 9, start_day, 0, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 4, end_day, 0, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::Israel => {
            let last_sun_mar = last_weekday_of_month(year, 3, 0);
            let start_day = last_sun_mar.saturating_sub(2);
            let end_day = last_weekday_of_month(year, 10, 0);
            let start_utc = utc_epoch_secs(year, 3, start_day, 2, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 10, end_day, 2, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::Egypt => {
            let start_day = last_weekday_of_month(year, 4, 5);
            let end_day = last_weekday_of_month(year, 10, 4);
            let start_utc = utc_epoch_secs(year, 4, start_day, 0, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 10, end_day, 23, 59, 59) + 1 - dst;
            Some((start_utc, end_utc))
        }
        DstRuleKind::Cuba => {
            let start_day = nth_weekday_of_month(year, 3, 0, 2);
            let end_day = nth_weekday_of_month(year, 11, 0, 1);
            let start_utc = utc_epoch_secs(year, 3, start_day, 0, 0, 0) - std;
            let end_utc = utc_epoch_secs(year, 11, end_day, 1, 0, 0) - dst;
            Some((start_utc, end_utc))
        }
    }
}

/// Evaluates the active UTC offset in seconds and whether DST is active at `epoch_secs`.
pub fn resolve_utc_offset_secs(tz: &IanaTimezone, epoch_secs: i64) -> (i32, bool) {
    if tz.dst_rule == DstRuleKind::None {
        return (tz.std_offset_secs, false);
    }
    let approx_days = (epoch_secs + tz.std_offset_secs as i64).div_euclid(86_400);
    let (year, _, _) = civil_from_days(approx_days);
    let Some((start_utc, end_utc)) = dst_transitions_for_year(tz, year) else {
        return (tz.std_offset_secs, false);
    };
    let in_dst = if start_utc < end_utc {
        // Northern Hemisphere: spring start <= t < autumn end
        epoch_secs >= start_utc && epoch_secs < end_utc
    } else {
        // Southern Hemisphere: DST wraps across Jan 1 (t < april_end || t >= oct_start)
        epoch_secs < end_utc || epoch_secs >= start_utc
    };
    if in_dst {
        (tz.dst_offset_secs, true)
    } else {
        (tz.std_offset_secs, false)
    }
}

/// Resolved local wall-clock date/time for a given IANA timezone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZonedDateTimeInfo {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// `0` = Sunday .. `6` = Saturday.
    pub weekday: u8,
    pub utc_offset_secs: i32,
    pub is_dst: bool,
    pub abbreviation: &'static str,
    pub iana_id: &'static str,
}

/// Converts a Unix timestamp (seconds) into a [`ZonedDateTimeInfo`] in `tz`.
pub fn epoch_secs_to_zoned(tz: &IanaTimezone, epoch_secs: i64) -> ZonedDateTimeInfo {
    let (offset, is_dst) = resolve_utc_offset_secs(tz, epoch_secs);
    let local_secs = epoch_secs + offset as i64;
    let days = local_secs.div_euclid(86_400);
    let sod = local_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let weekday = weekday_from_days(days);
    let hour = (sod / 3_600) as u8;
    let minute = ((sod % 3_600) / 60) as u8;
    let second = (sod % 60) as u8;
    ZonedDateTimeInfo {
        year,
        month,
        day,
        hour,
        minute,
        second,
        weekday,
        utc_offset_secs: offset,
        is_dst,
        abbreviation: if is_dst { tz.dst_abbr } else { tz.std_abbr },
        iana_id: tz.id,
    }
}

/// Formats a UTC offset in seconds as ISO-8601 `±HH:MM` (e.g. `"+05:30"`, `"-04:00"`).
pub fn format_utc_offset(offset_secs: i32) -> String {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let hours = abs / 3_600;
    let mins = (abs % 3_600) / 60;
    format!("{sign}{hours:02}:{mins:02}")
}

/// Finds the next DST transition strictly after `epoch_secs` as `(transition_utc_secs, new_offset_secs, enters_dst)`.
pub fn next_dst_transition(tz: &IanaTimezone, epoch_secs: i64) -> Option<(i64, i32, bool)> {
    if tz.dst_rule == DstRuleKind::None {
        return None;
    }
    let approx_days = epoch_secs.div_euclid(86_400);
    let (year, _, _) = civil_from_days(approx_days);
    let mut candidates: Vec<(i64, i32, bool)> = Vec::with_capacity(6);
    for y in year..=year + 1 {
        if let Some((start_utc, end_utc)) = dst_transitions_for_year(tz, y) {
            if start_utc > epoch_secs {
                candidates.push((start_utc, tz.dst_offset_secs, true));
            }
            if end_utc > epoch_secs {
                candidates.push((end_utc, tz.std_offset_secs, false));
            }
        }
    }
    candidates.sort_by_key(|c| c.0);
    candidates.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_12_extra_locales_resolve_and_have_valid_tables() {
        for tag in all_extra_locale_tags() {
            let b = resolve_extra_locale(tag).unwrap_or_else(|| panic!("missing {tag}"));
            assert_eq!(b.core.tag, tag);
            assert_eq!(b.core.months_long.len(), 12);
            assert_eq!(b.core.weekdays_long.len(), 7);
            assert!(!b.currencies.is_empty());
            assert!(!b.day_periods.morning.is_empty());
            assert!(!b.relative.day.next_auto.is_empty());
        }
    }

    #[test]
    fn duration_format_styles_and_parts() {
        let input = DurationInput { hours: 1.0, minutes: 30.0, seconds: 45.0, milliseconds: 250.0, ..Default::default() };
        let short_fmt = DurationFormatter::new(DurationFormatOptions::new("en-US", DurationStyle::Short)).unwrap();
        assert_eq!(short_fmt.format(&input).unwrap(), "1 hr, 30 min, 45 sec, 250 ms");

        let dig_fmt = DurationFormatter::new(DurationFormatOptions::new("en-US", DurationStyle::Digital)).unwrap();
        assert_eq!(dig_fmt.format(&input).unwrap(), "1:30:45.250");
    }

    #[test]
    fn iana_timezone_dst_and_aliases() {
        let kolkata = lookup_timezone("Asia/Calcutta").unwrap();
        assert_eq!(kolkata.id, "Asia/Kolkata");
        assert_eq!(format_utc_offset(kolkata.std_offset_secs), "+05:30");

        let ny = lookup_timezone("US/Eastern").unwrap();
        assert_eq!(ny.id, "America/New_York");
        // Jan 15, 2026 -> EST (-05:00)
        let winter = epoch_secs_to_zoned(ny, utc_epoch_secs(2026, 1, 15, 12, 0, 0));
        assert!(!winter.is_dst);
        assert_eq!(winter.abbreviation, "EST");
        assert_eq!(winter.hour, 7);
        // Jul 15, 2026 -> EDT (-04:00)
        let summer = epoch_secs_to_zoned(ny, utc_epoch_secs(2026, 7, 15, 12, 0, 0));
        assert!(summer.is_dst);
        assert_eq!(summer.abbreviation, "EDT");
        assert_eq!(summer.hour, 8);
    }
}
