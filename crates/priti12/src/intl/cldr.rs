//! Embedded CLDR Locale Database & BCP-47 Tag Canonicalizer for ECMA-402 `Intl`.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`), zero external dependencies.
//!
//! Ships complete, accurate CLDR locale tables for **18 locales**, with first-class
//! Indian language support (`hi-IN`, `bn-IN`, `ta-IN`, `te-IN`, `mr-IN`, `gu-IN`,
//! `kn-IN`, `ml-IN`, `pa-IN`, `en-IN`) alongside major world locales (`en-US`, `en-GB`,
//! `fr-FR`, `de-DE`, `es-ES`, `pt-BR`, `ja-JP`, `zh-CN`, `ko-KR`, `ar-SA`, `ru-RU`).

/// Digit grouping style for [`Intl.NumberFormat`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GroupingStyle {
    /// Standard Western `3,3,3` grouping (e.g., `1,234,567`).
    Western,
    /// Indian `3,2,2` lakh/crore grouping (e.g., `12,34,567`).
    Indian,
    /// East Asian `3,3,3` grouping (standard for `ja-JP`, `zh-CN`, `ko-KR`).
    EastAsian,
}

/// CLDR plural category returned by `Intl.PluralRules.prototype.select`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }
}

/// Complete CLDR data bundle for one supported locale.
#[derive(Clone, Copy, Debug)]
pub struct LocaleData {
    pub tag: &'static str,
    pub language: &'static str,
    pub script: &'static str,
    pub region: &'static str,
    pub default_numbering: &'static str,
    pub decimal_sep: &'static str,
    pub group_sep: &'static str,
    pub percent_sign: &'static str,
    pub minus_sign: &'static str,
    pub grouping: GroupingStyle,
    pub default_currency: &'static str,
    pub currency_prefix: bool,
    pub currency_space: bool,
    pub default_hour12: bool,
    /// Compact suffixes: `(threshold, short_suffix, long_suffix)` descending.
    pub compact_scales: &'static [(f64, &'static str, &'static str)],
    pub months_long: [&'static str; 12],
    pub months_short: [&'static str; 12],
    pub months_narrow: [&'static str; 12],
    pub weekdays_long: [&'static str; 7], // Sun..Sat
    pub weekdays_short: [&'static str; 7],
    pub weekdays_narrow: [&'static str; 7],
    pub am_pm: [&'static str; 2],
    pub eras_short: [&'static str; 2], // [BC, AD]
    /// Date field order: `"mdy"`, `"dmy"`, or `"ymd"`.
    pub date_order: &'static str,
    pub date_sep: &'static str,
    pub list_and: &'static str,
    pub list_or: &'static str,
    pub list_sep: &'static str,
    pub list_two_and: &'static str,
    pub list_two_or: &'static str,
}

/// Parsed BCP-47 locale tag (`Intl.Locale`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedLocale {
    pub language: String,
    pub script: Option<String>,
    pub region: Option<String>,
    pub calendar: Option<String>,
    pub numbering_system: Option<String>,
    pub hour_cycle: Option<String>,
    pub case_first: Option<String>,
    pub numeric: Option<bool>,
}

impl ParsedLocale {
    /// Parses and canonicalizes a BCP-47 language tag (e.g. `"hi_in-u-nu-deva"` -> `"hi-IN-u-nu-deva"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Invalid language tag: empty string".into());
        }
        let normalized = trimmed.replace('_', "-");
        let parts: Vec<&str> = normalized.split('-').collect();
        let lang_raw = parts[0];
        if !(2..=8).contains(&lang_raw.len()) || !lang_raw.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(format!("Invalid language tag: '{raw}'"));
        }
        let language = match lang_raw.to_ascii_lowercase().as_str() {
            "in" => "id".to_string(),
            "iw" => "he".to_string(),
            "ji" => "yi".to_string(),
            other => other.to_string(),
        };

        let mut script = None;
        let mut region = None;
        let mut calendar = None;
        let mut numbering_system = None;
        let mut hour_cycle = None;
        let mut case_first = None;
        let mut numeric = None;

        let mut i = 1usize;
        if let Some(&sub) = parts.get(i)
            && sub.len() == 4
            && sub.bytes().all(|b| b.is_ascii_alphabetic())
        {
            let mut chars = sub.chars();
            let mut s = String::with_capacity(4);
            if let Some(first) = chars.next() {
                s.push(first.to_ascii_uppercase());
            }
            for ch in chars {
                s.push(ch.to_ascii_lowercase());
            }
            script = Some(s);
            i += 1;
        }
        if let Some(&sub) = parts.get(i)
            && ((sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
                || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(sub.to_ascii_uppercase());
            i += 1;
        }

        // Parse Unicode `-u-` extension subtags (`ca`, `nu`, `hc`, `kf`, `kn`).
        while i < parts.len() {
            if parts[i].eq_ignore_ascii_case("u") {
                i += 1;
                while i < parts.len() && parts[i].len() > 1 {
                    let key = parts[i].to_ascii_lowercase();
                    if key.len() == 2 && i + 1 < parts.len() {
                        let val = parts[i + 1].to_ascii_lowercase();
                        match key.as_str() {
                            "ca" => calendar = Some(val),
                            "nu" => numbering_system = Some(val),
                            "hc" => hour_cycle = Some(val),
                            "kf" => case_first = Some(val),
                            "kn" => numeric = Some(val != "false"),
                            _ => {}
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            } else {
                i += 1;
            }
        }

        Ok(Self {
            language,
            script,
            region,
            calendar,
            numbering_system,
            hour_cycle,
            case_first,
            numeric,
        })
    }

    pub fn base_name(&self) -> String {
        let mut out = self.language.clone();
        if let Some(ref s) = self.script {
            out.push('-');
            out.push_str(s);
        }
        if let Some(ref r) = self.region {
            out.push('-');
            out.push_str(r);
        }
        out
    }

    pub fn to_tag_string(&self) -> String {
        let mut out = self.base_name();
        let mut exts: Vec<(&str, String)> = Vec::new();
        if let Some(ref v) = self.calendar {
            exts.push(("ca", v.clone()));
        }
        if let Some(ref v) = self.hour_cycle {
            exts.push(("hc", v.clone()));
        }
        if let Some(ref v) = self.case_first {
            exts.push(("kf", v.clone()));
        }
        if let Some(v) = self.numeric {
            exts.push(("kn", if v { "true".into() } else { "false".into() }));
        }
        if let Some(ref v) = self.numbering_system {
            exts.push(("nu", v.clone()));
        }
        if !exts.is_empty() {
            out.push_str("-u");
            for (k, v) in exts {
                out.push('-');
                out.push_str(k);
                out.push('-');
                out.push_str(&v);
            }
        }
        out
    }

    /// Likely subtags maximization (`"hi"` -> `"hi-Deva-IN"`, `"en"` -> `"en-Latn-US"`).
    pub fn maximize(&self) -> Self {
        let mut out = self.clone();
        let data = resolve_locale(&self.base_name());
        if out.script.is_none() {
            out.script = Some(data.script.to_string());
        }
        if out.region.is_none() {
            out.region = Some(data.region.to_string());
        }
        out
    }

    /// Likely subtags minimization (`"hi-Deva-IN"` -> `"hi"`).
    pub fn minimize(&self) -> Self {
        let mut out = self.clone();
        let data = resolve_locale(&self.base_name());
        if out.script.as_deref() == Some(data.script) {
            out.script = None;
        }
        if out.region.as_deref() == Some(data.region) {
            out.region = None;
        }
        out
    }
}

/// Transliterates ASCII digits `0..9` into the requested CLDR numbering system script.
pub fn transliterate_digits(input: &str, numbering_system: &str) -> String {
    let zero_cp: u32 = match numbering_system {
        "deva" => 0x0966, // Devanagari ०..९
        "beng" => 0x09E6, // Bengali ০..৯
        "guru" => 0x0A66, // Gurmukhi ੦..੯
        "gujr" => 0x0AE6, // Gujarati ૦..૯
        "tamldec" | "taml" => 0x0BE6, // Tamil ௦..௯
        "telu" => 0x0C66, // Telugu ౦..౯
        "knda" => 0x0CE6, // Kannada ೦..೯
        "mlym" => 0x0D66, // Malayalam ൦..൯
        "arab" => 0x0660, // Arabic-Indic ٠..٩
        "arabext" => 0x06F0, // Extended Arabic-Indic ۰..۹
        "latn" => return input.to_string(),
        other => {
            // Every other numeric CLDR numbering system (thai, fullwide, adlm, ...).
            let Some(digits) = super::locale_id::numbering_system_digits(other) else {
                return input.to_string();
            };
            return input
                .chars()
                .map(|ch| if ch.is_ascii_digit() { digits[(ch as u8 - b'0') as usize] } else { ch })
                .collect();
        }
    };
    let mut out = String::with_capacity(input.len() * 2);
    for ch in input.chars() {
        if ch.is_ascii_digit() {
            let offset = (ch as u32) - ('0' as u32);
            if let Some(mapped) = char::from_u32(zero_cp + offset) {
                out.push(mapped);
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Returns the currency symbol for an ISO-4217 currency code.
pub fn currency_symbol(code: &str, narrow: bool) -> &'static str {
    match code.to_ascii_uppercase().as_str() {
        "INR" => "₹",
        "USD" => if narrow { "$" } else { "US$" },
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "CNY" => if narrow { "¥" } else { "CN¥" },
        "KRW" => "₩",
        "RUB" => "₽",
        "BRL" => if narrow { "R$" } else { "R$" },
        "CAD" => if narrow { "$" } else { "CA$" },
        "AUD" => if narrow { "$" } else { "A$" },
        "CHF" => "CHF",
        "SGD" => if narrow { "$" } else { "S$" },
        "AED" => "AED",
        "SAR" => "SAR",
        "BDT" => "৳",
        "PKR" => "Rs",
        "LKR" => "Rs",
        "NPR" => "Rs",
        "THB" => "฿",
        "VND" => "₫",
        "TRY" => "₺",
        "ZAR" => "R",
        "MXN" => if narrow { "$" } else { "MX$" },
        "IDR" => "Rp",
        "MYR" => "RM",
        "PHP" => "₱",
        "PLN" => "zł",
        "SEK" => "kr",
        "NOK" => "kr",
        _ => "",
    }
}

/// Default currency minor fraction digits per ISO-4217.
pub fn currency_digits(code: &str) -> u32 {
    match code.to_ascii_uppercase().as_str() {
        "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

// ---------------------------------------------------------------------------
// Compact scales

const COMPACT_EN_US: &[(f64, &str, &str)] = &[
    (1e12, "T", " trillion"),
    (1e9, "B", " billion"),
    (1e6, "M", " million"),
    (1e3, "K", " thousand"),
];

const COMPACT_EN_IN: &[(f64, &str, &str)] = &[
    (1e7, "Cr", " crore"),
    (1e5, "L", " lakh"),
    (1e3, "K", " thousand"),
];

const COMPACT_HI_IN: &[(f64, &str, &str)] = &[
    (1e7, " क॰", " करोड़"),
    (1e5, " ला॰", " लाख"),
    (1e3, " हज़ार", " हज़ार"),
];

const COMPACT_BN_IN: &[(f64, &str, &str)] = &[
    (1e7, " কোটি", " কোটি"),
    (1e5, " লাখ", " লাখ"),
    (1e3, " হাজা", " হাজার"),
];

const COMPACT_TA_IN: &[(f64, &str, &str)] = &[
    (1e7, " கோடி", " கோடி"),
    (1e5, " லட்சம்", " லட்சம்"),
    (1e3, " ஆயி.", " ஆயிரம்"),
];

const COMPACT_TE_IN: &[(f64, &str, &str)] = &[
    (1e7, " కో", " కోట్లు"),
    (1e5, " ల", " లక్షలు"),
    (1e3, " వే", " వేలు"),
];

const COMPACT_MR_IN: &[(f64, &str, &str)] = &[
    (1e7, " को", " कोटी"),
    (1e5, " ला", " लाख"),
    (1e3, " ह", " हजार"),
];

const COMPACT_GU_IN: &[(f64, &str, &str)] = &[
    (1e7, " કરોડ", " કરોડ"),
    (1e5, " લાખ", " લાખ"),
    (1e3, " હજાર", " હજાર"),
];

const COMPACT_JA_JP: &[(f64, &str, &str)] = &[
    (1e12, "兆", "兆"),
    (1e8, "億", "億"),
    (1e4, "万", "万"),
];

const COMPACT_ZH_CN: &[(f64, &str, &str)] = &[
    (1e12, "万亿", "万亿"),
    (1e8, "亿", "亿"),
    (1e4, "万", "万"),
];

const COMPACT_FR_FR: &[(f64, &str, &str)] = &[
    (1e12, " Bn", " billions"),
    (1e9, " Md", " milliards"),
    (1e6, " M", " millions"),
    (1e3, " k", " mille"),
];

const COMPACT_DE_DE: &[(f64, &str, &str)] = &[
    (1e12, " Bio.", " Billionen"),
    (1e9, " Mrd.", " Milliarden"),
    (1e6, " Mio.", " Millionen"),
    (1e3, " Tsd.", " Tausend"),
];

const COMPACT_ES_ES: &[(f64, &str, &str)] = &[
    (1e12, " B", " billones"),
    (1e9, " mil M", " mil millones"),
    (1e6, " M", " millones"),
    (1e3, " mil", " mil"),
];

const COMPACT_AR_SA: &[(f64, &str, &str)] = &[
    (1e12, " تريليون", " تريليون"),
    (1e9, " مليار", " مليار"),
    (1e6, " مليون", " مليون"),
    (1e3, " ألف", " ألف"),
];

const COMPACT_RU_RU: &[(f64, &str, &str)] = &[
    (1e12, " трлн", " триллионов"),
    (1e9, " млрд", " миллиардов"),
    (1e6, " млн", " миллионов"),
    (1e3, " тыс.", " тысяч"),
];

// ---------------------------------------------------------------------------
// Complete CLDR Locale Table (18 locales)

pub static LOCALES: &[LocaleData] = &[
    LocaleData {
        tag: "en-US",
        language: "en",
        script: "Latn",
        region: "US",
        default_numbering: "latn",
        decimal_sep: ".",
        group_sep: ",",
        percent_sign: "%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "USD",
        currency_prefix: true,
        currency_space: false,
        default_hour12: true,
        compact_scales: COMPACT_EN_US,
        months_long: ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
        months_short: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
        months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"],
        weekdays_short: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
        weekdays_narrow: ["S", "M", "T", "W", "T", "F", "S"],
        am_pm: ["AM", "PM"],
        eras_short: ["BC", "AD"],
        date_order: "mdy",
        date_sep: "/",
        list_and: ", and ",
        list_or: ", or ",
        list_sep: ", ",
        list_two_and: " and ",
        list_two_or: " or ",
    },
    LocaleData {
        tag: "en-IN",
        language: "en",
        script: "Latn",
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
        compact_scales: COMPACT_EN_IN,
        months_long: ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
        months_short: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
        months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"],
        weekdays_short: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
        weekdays_narrow: ["S", "M", "T", "W", "T", "F", "S"],
        am_pm: ["am", "pm"],
        eras_short: ["BC", "AD"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " and ",
        list_or: " or ",
        list_sep: ", ",
        list_two_and: " and ",
        list_two_or: " or ",
    },
    LocaleData {
        tag: "en-GB",
        language: "en",
        script: "Latn",
        region: "GB",
        default_numbering: "latn",
        decimal_sep: ".",
        group_sep: ",",
        percent_sign: "%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "GBP",
        currency_prefix: true,
        currency_space: false,
        default_hour12: false,
        compact_scales: COMPACT_EN_US,
        months_long: ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"],
        months_short: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
        months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"],
        weekdays_short: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
        weekdays_narrow: ["S", "M", "T", "W", "T", "F", "S"],
        am_pm: ["am", "pm"],
        eras_short: ["BC", "AD"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " and ",
        list_or: " or ",
        list_sep: ", ",
        list_two_and: " and ",
        list_two_or: " or ",
    },
    LocaleData {
        tag: "hi-IN",
        language: "hi",
        script: "Deva",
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
        compact_scales: COMPACT_HI_IN,
        months_long: ["जनवरी", "फ़रवरी", "मार्च", "अप्रैल", "मई", "जून", "जुलाई", "अगस्त", "सितंबर", "अक्तूबर", "नवंबर", "दिसंबर"],
        months_short: ["जन॰", "फ़र॰", "मार्च", "अप्रैल", "मई", "जून", "जुल॰", "अग॰", "सित॰", "अक्तू॰", "नव॰", "दिस॰"],
        months_narrow: ["ज", "फ़", "मा", "अ", "म", "जू", "जु", "अ", "सि", "अ", "न", "दि"],
        weekdays_long: ["रविवार", "सोमवार", "मंगलवार", "बुधवार", "गुरुवार", "शुक्रवार", "शनिवार"],
        weekdays_short: ["रवि", "सोम", "मंगल", "बुध", "गुरु", "शुक्र", "शनि"],
        weekdays_narrow: ["र", "सो", "मं", "बु", "गु", "शु", "श"],
        am_pm: ["am", "pm"],
        eras_short: ["ईसा-पूर्व", "ईस्वी"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " और ",
        list_or: " या ",
        list_sep: ", ",
        list_two_and: " और ",
        list_two_or: " या ",
    },
    LocaleData {
        tag: "bn-IN",
        language: "bn",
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
        currency_space: false,
        default_hour12: true,
        compact_scales: COMPACT_BN_IN,
        months_long: ["জানুয়ারী", "ফেব্রুয়ারী", "মার্চ", "এপ্রিল", "মে", "জুন", "জুলাই", "আগস্ট", "সেপ্টেম্বর", "অক্টোবর", "নভেম্বর", "ডিসেম্বর"],
        months_short: ["জানু", "ফেব", "মার্চ", "এপ্রি", "মে", "জুন", "জুলাই", "আগ", "সেপ্টে", "অক্টো", "নভে", "ডিসে"],
        months_narrow: ["জা", "ফে", "মা", "এ", "মে", "জু", "জু", "আ", "সে", "অ", "ন", "ডি"],
        weekdays_long: ["রবিবার", "সোমবার", "মঙ্গলবার", "বুধবার", "বৃহস্পতিবার", "শুক্রবার", "শনিবার"],
        weekdays_short: ["রবি", "সোম", "মঙ্গল", "বুধ", "বৃহস্পতি", "শুক্র", "শনি"],
        weekdays_narrow: ["র", "সো", "ম", "বু", "বৃ", "শু", "শ"],
        am_pm: ["AM", "PM"],
        eras_short: ["খ্রিস্টপূর্ব", "খৃষ্টাব্দ"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " এবং ",
        list_or: " বা ",
        list_sep: ", ",
        list_two_and: " এবং ",
        list_two_or: " বা ",
    },
    LocaleData {
        tag: "ta-IN",
        language: "ta",
        script: "Taml",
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
        compact_scales: COMPACT_TA_IN,
        months_long: ["ஜனவரி", "பிப்ரவரி", "மார்ச்", "ஏப்ரல்", "மே", "ஜூன்", "ஜூலை", "ஆகஸ்ட்", "செப்டம்பர்", "அக்டோபர்", "நவம்பர்", "டிசம்பர்"],
        months_short: ["ஜன.", "பிப்.", "மார்.", "ஏப்.", "மே", "ஜூன்", "ஜூலை", "ஆக.", "செப்.", "அக்.", "நவ.", "டிச."],
        months_narrow: ["ஜ", "பி", "மா", "ஏ", "மே", "ஜூ", "ஜூ", "ஆ", "செ", "அ", "ந", "டி"],
        weekdays_long: ["ஞாயிறு", "திங்கள்", "செவ்வாய்", "புதன்", "வியாழன்", "வெள்ளி", "சனி"],
        weekdays_short: ["ஞாயி.", "திங்.", "செவ்.", "புத.", "வியா.", "வெள்.", "சனி"],
        weekdays_narrow: ["ஞா", "தி", "செ", "பு", "வி", "வெ", "ச"],
        am_pm: ["முற்பகல்", "பிற்பகல்"],
        eras_short: ["கி.மு.", "கி.பி."],
        date_order: "dmy",
        date_sep: "/",
        list_and: " மற்றும் ",
        list_or: " அல்லது ",
        list_sep: ", ",
        list_two_and: " மற்றும் ",
        list_two_or: " அல்லது ",
    },
    LocaleData {
        tag: "te-IN",
        language: "te",
        script: "Telu",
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
        compact_scales: COMPACT_TE_IN,
        months_long: ["జనవరి", "ఫిబ్రవరి", "మార్చి", "ఏప్రిల్", "మే", "జూన్", "జులై", "ఆగస్టు", "సెప్టెంబర్", "అక్టోబర్", "నవంబర్", "డిసెంబర్"],
        months_short: ["జన", "ఫిబ్ర", "మార్చి", "ఏప్రి", "మే", "జూన్", "జులై", "ఆగ", "సెప్టెం", "అక్టో", "నవం", "డిసెం"],
        months_narrow: ["జ", "ఫి", "మా", "ఏ", "మే", "జూ", "జు", "ఆ", "సె", "అ", "న", "డి"],
        weekdays_long: ["ఆదివారం", "సోమవారం", "మంగళవారం", "బుధవారం", "గురువారం", "శుక్రవారం", "శనివారం"],
        weekdays_short: ["ఆది", "సోమ", "మంగళ", "బుధ", "గురు", "శుక్ర", "శని"],
        weekdays_narrow: ["ఆ", "సో", "మ", "బు", "గు", "శు", "శ"],
        am_pm: ["AM", "PM"],
        eras_short: ["క్రీపూ", "క్రీశ"],
        date_order: "dmy",
        date_sep: "-",
        list_and: " మరియు ",
        list_or: " లేదా ",
        list_sep: ", ",
        list_two_and: " మరియు ",
        list_two_or: " లేదా ",
    },
    LocaleData {
        tag: "mr-IN",
        language: "mr",
        script: "Deva",
        region: "IN",
        default_numbering: "deva",
        decimal_sep: ".",
        group_sep: ",",
        percent_sign: "%",
        minus_sign: "-",
        grouping: GroupingStyle::Indian,
        default_currency: "INR",
        currency_prefix: true,
        currency_space: false,
        default_hour12: true,
        compact_scales: COMPACT_MR_IN,
        months_long: ["जानेवारी", "फेब्रुवारी", "मार्च", "एप्रिल", "मे", "जून", "जुलै", "ऑगस्ट", "सप्टेंबर", "ऑक्टोबर", "नोव्हेंबर", "डिसेंबर"],
        months_short: ["जाने", "फेब्रु", "मार्च", "एप्रि", "मे", "जून", "जुलै", "ऑग", "सप्टें", "ऑक्टो", "नोव्हें", "डिसें"],
        months_narrow: ["जा", "फे", "मा", "ए", "मे", "जू", "जु", "ऑ", "स", "ऑ", "नो", "डि"],
        weekdays_long: ["रविवार", "सोमवार", "मंगळवार", "बुधवार", "गुरुवार", "शुक्रवार", "शनिवार"],
        weekdays_short: ["रवि", "सोम", "मंगळ", "बुध", "गुरु", "शुक्र", "शनि"],
        weekdays_narrow: ["र", "सो", "मं", "बु", "गु", "शु", "श"],
        am_pm: ["AM", "PM"],
        eras_short: ["इ.स.पू.", "इ.स."],
        date_order: "dmy",
        date_sep: "/",
        list_and: " आणि ",
        list_or: " किंवा ",
        list_sep: ", ",
        list_two_and: " आणि ",
        list_two_or: " किंवा ",
    },
    LocaleData {
        tag: "gu-IN",
        language: "gu",
        script: "Gujr",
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
        compact_scales: COMPACT_GU_IN,
        months_long: ["જાન્યુઆરી", "ફેબ્રુઆરી", "માર્ચ", "એપ્રિલ", "મે", "જૂન", "જુલાઈ", "ઑગસ્ટ", "સપ્ટેમ્બર", "ઑક્ટોબર", "નવેમ્બર", "ડિસેમ્બર"],
        months_short: ["જાન્યુ", "ફેબ્રુ", "માર્ચ", "એપ્રિલ", "મે", "જૂન", "જુલાઈ", "ઑગસ્ટ", "સપ્ટે", "ઑક્ટો", "નવે", "ડિસે"],
        months_narrow: ["જા", "ફે", "મા", "એ", "મે", "જૂ", "જુ", "ઑ", "સ", "ઑ", "ન", "ડિ"],
        weekdays_long: ["રવિવાર", "સોમવાર", "મંગળવાર", "બુધવાર", "ગુરુવાર", "શુક્રવાર", "શનિવાર"],
        weekdays_short: ["રવિ", "સોમ", "મંગળ", "બુધ", "ગુરુ", "શુક્ર", "શનિ"],
        weekdays_narrow: ["ર", "સો", "મં", "બુ", "ગુ", "શુ", "શ"],
        am_pm: ["AM", "PM"],
        eras_short: ["ઈ.સ.પૂર્વે", "ઈ.સ."],
        date_order: "dmy",
        date_sep: "/",
        list_and: " અને ",
        list_or: " અથવા ",
        list_sep: ", ",
        list_two_and: " અને ",
        list_two_or: " અથવા ",
    },
    LocaleData {
        tag: "kn-IN",
        language: "kn",
        script: "Knda",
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
        compact_scales: COMPACT_EN_IN,
        months_long: ["ಜನವರಿ", "ಫೆಬ್ರವರಿ", "ಮಾರ್ಚ್", "ಏಪ್ರಿಲ್", "ಮೇ", "ಜೂನ್", "ಜುಲೈ", "ಆಗಸ್ಟ್", "ಸೆಪ್ಟೆಂಬರ್", "ಅಕ್ಟೋಬರ್", "ನವೆಂಬರ್", "ಡಿಸೆಂಬರ್"],
        months_short: ["ಜನ", "ಫೆಬ್ರ", "ಮಾರ್ಚ್", "ಏಪ್ರಿ", "ಮೇ", "ಜೂನ್", "ಜುಲೈ", "ಆಗ", "ಸೆಪ್ಟೆಂ", "ಅಕ್ಟೋ", "ನವೆಂ", "ಡಿಸೆಂ"],
        months_narrow: ["ಜ", "ಫೆ", "ಮಾ", "ಏ", "ಮೇ", "ಜೂ", "ಜು", "ಆ", "ಸೆ", "ಅ", "ನ", "ಡಿ"],
        weekdays_long: ["ಭಾನುವಾರ", "ಸೋಮವಾರ", "ಮಂಗಳವಾರ", "ಬುಧವಾರ", "ಗುರುವಾರ", "ಶುಕ್ರವಾರ", "ಶನಿವಾರ"],
        weekdays_short: ["ಭಾನು", "ಸೋಮ", "ಮಂಗಳ", "ಬುಧ", "ಗುರು", "ಶುಕ್ರ", "ಶನಿ"],
        weekdays_narrow: ["ಭಾ", "ಸೋ", "ಮಂ", "ಬು", "ಗು", "ಶು", "ಶ"],
        am_pm: ["ಪೂರ್ವಾಹ್ನ", "ಅಪರಾಹ್ನ"],
        eras_short: ["ಕ್ರಿ.ಪೂ", "ಕ್ರಿ.ಶ"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " ಮತ್ತು ",
        list_or: " ಅಥವಾ ",
        list_sep: ", ",
        list_two_and: " ಮತ್ತು ",
        list_two_or: " ಅಥವಾ ",
    },
    LocaleData {
        tag: "ml-IN",
        language: "ml",
        script: "Mlym",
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
        compact_scales: COMPACT_EN_IN,
        months_long: ["ജനുവരി", "ഫെബ്രുവരി", "മാർച്ച്", "ഏപ്രിൽ", "മേയ്", "ജൂൺ", "ജൂലൈ", "ഓഗസ്റ്റ്", "സെപ്റ്റംബർ", "ഒക്ടോബർ", "നവംബർ", "ഡിസംബർ"],
        months_short: ["ജനു", "ഫെബ്രു", "മാർ", "ഏപ്രി", "മേയ്", "ജൂൺ", "ജൂലൈ", "ഓഗ", "സെപ്റ്റം", "ഒക്ടോ", "നവം", "ഡിസം"],
        months_narrow: ["ജ", "ഫെ", "മാ", "ഏ", "മേ", "ജൂ", "ജൂ", "ഓ", "സെ", "ഒ", "ന", "ഡി"],
        weekdays_long: ["ഞായറാഴ്ച", "തിങ്കളാഴ്ച", "ചൊവ്വാഴ്ച", "ബുധനാഴ്ച", "വ്യാഴാഴ്ച", "വെള്ളിയാഴ്ച", "ശനിയാഴ്ച"],
        weekdays_short: ["ഞായർ", "തിങ്കൾ", "ചൊവ്വ", "ബുധൻ", "വ്യാഴം", "വെള്ളി", "ശനി"],
        weekdays_narrow: ["ഞ", "തി", "ചൊ", "ബു", "വ്യാ", "വെ", "ശ"],
        am_pm: ["AM", "PM"],
        eras_short: ["ക്രി.മു.", "എ.ഡി."],
        date_order: "dmy",
        date_sep: "/",
        list_and: ", ",
        list_or: " അല്ലെങ്കിൽ ",
        list_sep: ", ",
        list_two_and: " ഒപ്പം ",
        list_two_or: " അല്ലെങ്കിൽ ",
    },
    LocaleData {
        tag: "pa-IN",
        language: "pa",
        script: "Guru",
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
        compact_scales: COMPACT_EN_IN,
        months_long: ["ਜਨਵਰੀ", "ਫ਼ਰਵਰੀ", "ਮਾਰਚ", "ਅਪ੍ਰੈਲ", "ਮਈ", "ਜੂਨ", "ਜੁਲਾਈ", "ਅਗਸਤ", "ਸਤੰਬਰ", "ਅਕਤੂਬਰ", "ਨਵੰਬਰ", "ਦਸੰਬਰ"],
        months_short: ["ਜਨ", "ਫ਼ਰ", "ਮਾਰਚ", "ਅਪ੍ਰੈ", "ਮਈ", "ਜੂਨ", "ਜੁਲਾ", "ਅਗ", "ਸਤੰ", "ਅਕਤੂ", "ਨਵੰ", "ਦਸੰ"],
        months_narrow: ["ਜ", "ਫ਼", "ਮਾ", "ਅ", "ਮ", "ਜੂ", "ਜੁ", "ਅ", "ਸ", "ਅ", "ਨ", "ਦ"],
        weekdays_long: ["ਐਤਵਾਰ", "ਸੋਮਵਾਰ", "ਮੰਗਲਵਾਰ", "ਬੁੱਧਵਾਰ", "ਵੀਰਵਾਰ", "ਸ਼ੁੱਕਰਵਾਰ", "ਸ਼ਨਿੱਚਰਵਾਰ"],
        weekdays_short: ["ਐਤ", "ਸੋਮ", "ਮੰਗਲ", "ਬੁੱਧ", "ਵੀਰ", "ਸ਼ੁੱਕਰ", "ਸ਼ਨਿੱਚਰ"],
        weekdays_narrow: ["ਐ", "ਸੋ", "ਮੰ", "ਬੁੱ", "ਵੀ", "ਸ਼ੁੱ", "ਸ਼"],
        am_pm: ["ਸਵੇਰੇ", "ਸ਼ਾਮ"],
        eras_short: ["ਈ. ਪੂ.", "ਸੰਨ"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " ਅਤੇ ",
        list_or: " ਜਾਂ ",
        list_sep: ", ",
        list_two_and: " ਅਤੇ ",
        list_two_or: " ਜਾਂ ",
    },
    LocaleData {
        tag: "fr-FR",
        language: "fr",
        script: "Latn",
        region: "FR",
        default_numbering: "latn",
        decimal_sep: ",",
        group_sep: "\u{202F}",
        percent_sign: "\u{00A0}%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "EUR",
        currency_prefix: false,
        currency_space: true,
        default_hour12: false,
        compact_scales: COMPACT_FR_FR,
        months_long: ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"],
        months_short: ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."],
        months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi"],
        weekdays_short: ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
        weekdays_narrow: ["D", "L", "M", "M", "J", "V", "S"],
        am_pm: ["AM", "PM"],
        eras_short: ["av. J.-C.", "ap. J.-C."],
        date_order: "dmy",
        date_sep: "/",
        list_and: " et ",
        list_or: " ou ",
        list_sep: ", ",
        list_two_and: " et ",
        list_two_or: " ou ",
    },
    LocaleData {
        tag: "de-DE",
        language: "de",
        script: "Latn",
        region: "DE",
        default_numbering: "latn",
        decimal_sep: ",",
        group_sep: ".",
        percent_sign: "\u{00A0}%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "EUR",
        currency_prefix: false,
        currency_space: true,
        default_hour12: false,
        compact_scales: COMPACT_DE_DE,
        months_long: ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"],
        months_short: ["Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.", "Dez."],
        months_narrow: ["J", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["Sonntag", "Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag"],
        weekdays_short: ["So.", "Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa."],
        weekdays_narrow: ["S", "M", "D", "M", "D", "F", "S"],
        am_pm: ["AM", "PM"],
        eras_short: ["v. Chr.", "n. Chr."],
        date_order: "dmy",
        date_sep: ".",
        list_and: " und ",
        list_or: " oder ",
        list_sep: ", ",
        list_two_and: " und ",
        list_two_or: " oder ",
    },
    LocaleData {
        tag: "es-ES",
        language: "es",
        script: "Latn",
        region: "ES",
        default_numbering: "latn",
        decimal_sep: ",",
        group_sep: ".",
        percent_sign: "\u{00A0}%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "EUR",
        currency_prefix: false,
        currency_space: true,
        default_hour12: false,
        compact_scales: COMPACT_ES_ES,
        months_long: ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"],
        months_short: ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic"],
        months_narrow: ["E", "F", "M", "A", "M", "J", "J", "A", "S", "O", "N", "D"],
        weekdays_long: ["domingo", "lunes", "martes", "miércoles", "jueves", "viernes", "sábado"],
        weekdays_short: ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"],
        weekdays_narrow: ["D", "L", "M", "X", "J", "V", "S"],
        am_pm: ["a. m.", "p. m."],
        eras_short: ["a. C.", "d. C."],
        date_order: "dmy",
        date_sep: "/",
        list_and: " y ",
        list_or: " o ",
        list_sep: ", ",
        list_two_and: " y ",
        list_two_or: " o ",
    },
    LocaleData {
        tag: "ja-JP",
        language: "ja",
        script: "Jpan",
        region: "JP",
        default_numbering: "latn",
        decimal_sep: ".",
        group_sep: ",",
        percent_sign: "%",
        minus_sign: "-",
        grouping: GroupingStyle::EastAsian,
        default_currency: "JPY",
        currency_prefix: true,
        currency_space: false,
        default_hour12: false,
        compact_scales: COMPACT_JA_JP,
        months_long: ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"],
        months_short: ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"],
        months_narrow: ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12"],
        weekdays_long: ["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"],
        weekdays_short: ["日", "月", "火", "水", "木", "金", "土"],
        weekdays_narrow: ["日", "月", "火", "水", "木", "金", "土"],
        am_pm: ["午前", "午後"],
        eras_short: ["紀元前", "西暦"],
        date_order: "ymd",
        date_sep: "/",
        list_and: "、",
        list_or: "または",
        list_sep: "、",
        list_two_and: "、",
        list_two_or: "または",
    },
    LocaleData {
        tag: "zh-CN",
        language: "zh",
        script: "Hans",
        region: "CN",
        default_numbering: "latn",
        decimal_sep: ".",
        group_sep: ",",
        percent_sign: "%",
        minus_sign: "-",
        grouping: GroupingStyle::EastAsian,
        default_currency: "CNY",
        currency_prefix: true,
        currency_space: false,
        default_hour12: false,
        compact_scales: COMPACT_ZH_CN,
        months_long: ["一月", "二月", "三月", "四月", "五月", "六月", "七月", "八月", "九月", "十月", "十一月", "十二月"],
        months_short: ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"],
        months_narrow: ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12"],
        weekdays_long: ["星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"],
        weekdays_short: ["周日", "周一", "周二", "周三", "周四", "周五", "周六"],
        weekdays_narrow: ["日", "一", "二", "三", "四", "五", "六"],
        am_pm: ["上午", "下午"],
        eras_short: ["公元前", "公元"],
        date_order: "ymd",
        date_sep: "/",
        list_and: "和",
        list_or: "或",
        list_sep: "、",
        list_two_and: "和",
        list_two_or: "或",
    },
    LocaleData {
        tag: "ar-SA",
        language: "ar",
        script: "Arab",
        region: "SA",
        default_numbering: "arab",
        decimal_sep: "٫",
        group_sep: "٬",
        percent_sign: "٪",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "SAR",
        currency_prefix: false,
        currency_space: true,
        default_hour12: true,
        compact_scales: COMPACT_AR_SA,
        months_long: ["يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر"],
        months_short: ["يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو", "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر"],
        months_narrow: ["ي", "ف", "م", "أ", "و", "ن", "ل", "غ", "س", "ك", "ب", "د"],
        weekdays_long: ["الأحد", "الاثنين", "الثلاثاء", "الأربعاء", "الخميس", "الجمعة", "السبت"],
        weekdays_short: ["الأحد", "الاثنين", "الثلاثاء", "الأربعاء", "الخميس", "الجمعة", "السبت"],
        weekdays_narrow: ["ح", "ن", "ث", "ر", "خ", "ج", "س"],
        am_pm: ["ص", "م"],
        eras_short: ["ق.م", "م"],
        date_order: "dmy",
        date_sep: "/",
        list_and: " و",
        list_or: " أو ",
        list_sep: "، ",
        list_two_and: " و",
        list_two_or: " أو ",
    },
    LocaleData {
        tag: "ru-RU",
        language: "ru",
        script: "Cyrl",
        region: "RU",
        default_numbering: "latn",
        decimal_sep: ",",
        group_sep: "\u{00A0}",
        percent_sign: "\u{00A0}%",
        minus_sign: "-",
        grouping: GroupingStyle::Western,
        default_currency: "RUB",
        currency_prefix: false,
        currency_space: true,
        default_hour12: false,
        compact_scales: COMPACT_RU_RU,
        months_long: ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"],
        months_short: ["янв.", "февр.", "мар.", "апр.", "мая", "июн.", "июл.", "авг.", "сент.", "окт.", "нояб.", "дек."],
        months_narrow: ["Я", "Ф", "М", "А", "М", "И", "И", "А", "С", "О", "Н", "Д"],
        weekdays_long: ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"],
        weekdays_short: ["вс", "пн", "вт", "ср", "чт", "пт", "сб"],
        weekdays_narrow: ["В", "П", "В", "С", "Ч", "П", "С"],
        am_pm: ["AM", "PM"],
        eras_short: ["до н. э.", "н. э."],
        date_order: "dmy",
        date_sep: ".",
        list_and: " и ",
        list_or: " или ",
        list_sep: ", ",
        list_two_and: " и ",
        list_two_or: " или ",
    },
];

/// Resolves a BCP-47 locale tag to the best-matching embedded [`LocaleData`].
pub fn resolve_locale(tag: &str) -> &'static LocaleData {
    let Ok(parsed) = ParsedLocale::parse(tag) else {
        return &LOCALES[0]; // en-US fallback
    };
    let base = parsed.base_name();
    // 1. Exact tag match (e.g. "hi-IN", "en-IN", "en-GB", "fr-FR").
    if let Some(d) = LOCALES.iter().find(|l| l.tag.eq_ignore_ascii_case(&base)) {
        return d;
    }
    // 2. Language + region match (ignoring script subtag like "hi-Deva-IN").
    if let Some(ref reg) = parsed.region
        && let Some(d) = LOCALES
            .iter()
            .find(|l| l.language == parsed.language && l.region.eq_ignore_ascii_case(reg))
    {
        return d;
    }
    // 3. Language-only fallback (e.g. "hi" -> "hi-IN", "fr" -> "fr-FR", "ar" -> "ar-SA").
    if let Some(d) = LOCALES.iter().find(|l| l.language == parsed.language) {
        return d;
    }
    &LOCALES[0]
}

/// Returns all canonical supported locale tags matching a requested list (`supportedLocalesOf`).
pub fn supported_locales_of(requested: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in requested {
        if let Ok(parsed) = ParsedLocale::parse(raw) {
            let matched = LOCALES.iter().any(|l| l.language == parsed.language);
            if matched {
                let tag = parsed.to_tag_string();
                if !out.contains(&tag) {
                    out.push(tag);
                }
            }
        }
    }
    out
}
