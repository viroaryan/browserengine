//! ECMA-402 `Intl.DisplayNames` fallbacks. (`Intl.Collator` lives in `collation`,
//! `Intl.Segmenter` in `segment`, `Intl.PluralRules` in `plural`, `Intl.RelativeTimeFormat` in
//! `relative`, `Intl.ListFormat` in `list`.)
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).


use super::cldr::resolve_locale;

// ---------------------------------------------------------------------------
// 5. Intl.DisplayNames (Regions, Languages, Scripts, Currencies)

pub fn display_name(locale_tag: &str, kind: &str, code: &str) -> Option<String> {
    let loc = resolve_locale(locale_tag);
    let hi = loc.language == "hi";
    match kind {
        "region" => {
            let name = match code.to_ascii_uppercase().as_str() {
                "IN" => if hi { "भारत" } else { "India" },
                "US" => if hi { "संयुक्त राज्य" } else { "United States" },
                "GB" => if hi { "यूनाइटेड किंगडम" } else { "United Kingdom" },
                "FR" => if hi { "फ़्रांस" } else { "France" },
                "DE" => if hi { "जर्मनी" } else { "Germany" },
                "ES" => if hi { "स्पेन" } else { "Spain" },
                "JP" => if hi { "जापान" } else { "Japan" },
                "CN" => if hi { "चीन" } else { "China" },
                "RU" => if hi { "रूस" } else { "Russia" },
                "SA" => if hi { "सऊदी अरब" } else { "Saudi Arabia" },
                "AE" => if hi { "संयुक्त अरब अमीरात" } else { "United Arab Emirates" },
                "BR" => if hi { "ब्राज़ील" } else { "Brazil" },
                "CA" => if hi { "कनाडा" } else { "Canada" },
                "AU" => if hi { "ऑस्ट्रेलिया" } else { "Australia" },
                "SG" => if hi { "सिंगापुर" } else { "Singapore" },
                "BD" => if hi { "बांग्लादेश" } else { "Bangladesh" },
                "NP" => if hi { "नेपाल" } else { "Nepal" },
                "LK" => if hi { "श्रीलंका" } else { "Sri Lanka" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "language" => {
            let base = code.split(['-', '_']).next().unwrap_or(code).to_ascii_lowercase();
            let name = match base.as_str() {
                "hi" => if hi { "हिन्दी" } else { "Hindi" },
                "en" => if hi { "अंग्रेज़ी" } else { "English" },
                "bn" => if hi { "बंगाली" } else { "Bangla" },
                "ta" => if hi { "तमिल" } else { "Tamil" },
                "te" => if hi { "तेलुगू" } else { "Telugu" },
                "mr" => if hi { "मराठी" } else { "Marathi" },
                "gu" => if hi { "गुजराती" } else { "Gujarati" },
                "kn" => if hi { "कन्नड़" } else { "Kannada" },
                "ml" => if hi { "मलयालम" } else { "Malayalam" },
                "pa" => if hi { "पंजाबी" } else { "Punjabi" },
                "fr" => if hi { "फ़्रेंच" } else { "French" },
                "de" => if hi { "जर्मन" } else { "German" },
                "es" => if hi { "स्पेनी" } else { "Spanish" },
                "ja" => if hi { "जापानी" } else { "Japanese" },
                "zh" => if hi { "चीनी" } else { "Chinese" },
                "ar" => if hi { "अरबी" } else { "Arabic" },
                "ru" => if hi { "रूसी" } else { "Russian" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "currency" => {
            let name = match code.to_ascii_uppercase().as_str() {
                "INR" => if hi { "भारतीय रुपया" } else { "Indian Rupee" },
                "USD" => if hi { "यूएस डॉलर" } else { "US Dollar" },
                "EUR" => if hi { "यूरो" } else { "Euro" },
                "GBP" => if hi { "ब्रिटिश पाउंड" } else { "British Pound" },
                "JPY" => if hi { "जापानी येन" } else { "Japanese Yen" },
                "CNY" => if hi { "चीनी युआन" } else { "Chinese Yuan" },
                _ => return None,
            };
            Some(name.to_string())
        }
        "script" => {
            let name = match code {
                "Deva" => if hi { "देवनागरी" } else { "Devanagari" },
                "Latn" => if hi { "लैटिन" } else { "Latin" },
                "Beng" => if hi { "बंगाली" } else { "Bangla" },
                "Taml" => if hi { "तमिल" } else { "Tamil" },
                "Telu" => if hi { "तेलुगू" } else { "Telugu" },
                "Gujr" => if hi { "गुजराती" } else { "Gujarati" },
                "Arab" => if hi { "अरबी" } else { "Arabic" },
                "Cyrl" => if hi { "सिरिलिक" } else { "Cyrillic" },
                _ => return None,
            };
            Some(name.to_string())
        }
        _ => None,
    }
}
