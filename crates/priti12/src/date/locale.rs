//! Locale-sensitive date and time formatting: `Date.prototype.toLocaleString`,
//! `toLocaleDateString`, `toLocaleTimeString`, and the formatter behind them, which
//! `Intl.DateTimeFormat` shares.
//!
//! This is a compact, self-contained subset of the CLDR data for widely used locales
//! (English variants, German, French, Spanish, Italian, Portuguese, Dutch, Russian,
//! Hindi, Japanese, Chinese and Korean). Patterns follow what major browsers print for
//! those locales; any other locale falls back to its language, then to `en-US`.

use super::time::{Fields, local_time};
use super::zone_names;
use crate::temporal::tz::TimeZone;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    Numeric,
    TwoDigit,
    Long,
    Short,
    Narrow,
}

impl Width {
    pub fn parse(s: &str, allow_text: bool, allow_num: bool) -> Option<Width> {
        Some(match s {
            "numeric" if allow_num => Width::Numeric,
            "2-digit" if allow_num => Width::TwoDigit,
            "long" if allow_text => Width::Long,
            "short" if allow_text => Width::Short,
            "narrow" if allow_text => Width::Narrow,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Width::Numeric => "numeric",
            Width::TwoDigit => "2-digit",
            Width::Long => "long",
            Width::Short => "short",
            Width::Narrow => "narrow",
        }
    }
    fn is_text(self) -> bool {
        matches!(self, Width::Long | Width::Short | Width::Narrow)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HourCycle {
    H11,
    H12,
    H23,
    H24,
}

impl HourCycle {
    pub fn parse(s: &str) -> Option<HourCycle> {
        Some(match s {
            "h11" => HourCycle::H11,
            "h12" => HourCycle::H12,
            "h23" => HourCycle::H23,
            "h24" => HourCycle::H24,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            HourCycle::H11 => "h11",
            HourCycle::H12 => "h12",
            HourCycle::H23 => "h23",
            HourCycle::H24 => "h24",
        }
    }
    fn twelve(self) -> bool {
        matches!(self, HourCycle::H11 | HourCycle::H12)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Full,
    Long,
    Medium,
    Short,
}

impl Style {
    pub fn parse(s: &str) -> Option<Style> {
        Some(match s {
            "full" => Style::Full,
            "long" => Style::Long,
            "medium" => Style::Medium,
            "short" => Style::Short,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Style::Full => "full",
            Style::Long => "long",
            Style::Medium => "medium",
            Style::Short => "short",
        }
    }
}

/// `timeZoneName` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoneName {
    Short,
    Long,
    ShortOffset,
    LongOffset,
    ShortGeneric,
    LongGeneric,
}

impl ZoneName {
    pub fn parse(s: &str) -> Option<ZoneName> {
        Some(match s {
            "short" => ZoneName::Short,
            "long" => ZoneName::Long,
            "shortOffset" => ZoneName::ShortOffset,
            "longOffset" => ZoneName::LongOffset,
            "shortGeneric" => ZoneName::ShortGeneric,
            "longGeneric" => ZoneName::LongGeneric,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            ZoneName::Short => "short",
            ZoneName::Long => "long",
            ZoneName::ShortOffset => "shortOffset",
            ZoneName::LongOffset => "longOffset",
            ZoneName::ShortGeneric => "shortGeneric",
            ZoneName::LongGeneric => "longGeneric",
        }
    }
}

/// Resolved formatting options (ECMA-402 §11.1.2 after ToDateTimeOptions).
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub weekday: Option<Width>,
    pub era: Option<Width>,
    pub year: Option<Width>,
    pub month: Option<Width>,
    pub day: Option<Width>,
    pub hour: Option<Width>,
    pub minute: Option<Width>,
    pub second: Option<Width>,
    pub fractional_digits: u8,
    pub time_zone_name: Option<ZoneName>,
    pub hour12: Option<bool>,
    pub hour_cycle: Option<HourCycle>,
    pub date_style: Option<Style>,
    pub time_style: Option<Style>,
}

/// Which defaults ToDateTimeOptions fills in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Required {
    Date,
    Time,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Defaults {
    Date,
    Time,
    All,
}

impl Options {
    fn has_date_fields(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }
    fn has_time_fields(&self) -> bool {
        self.hour.is_some() || self.minute.is_some() || self.second.is_some() || self.fractional_digits > 0
    }

    /// ToDateTimeOptions' defaults: numeric date and/or time fields when none was asked.
    pub fn apply_defaults(&mut self, required: Required, defaults: Defaults) {
        if self.date_style.is_some() || self.time_style.is_some() {
            return;
        }
        let mut need = true;
        if matches!(required, Required::Date | Required::Any) && self.has_date_fields() {
            need = false;
        }
        if matches!(required, Required::Time | Required::Any) && (self.has_time_fields() || self.day_period_only()) {
            need = false;
        }
        if need && matches!(defaults, Defaults::Date | Defaults::All) {
            self.year = Some(Width::Numeric);
            self.month = Some(Width::Numeric);
            self.day = Some(Width::Numeric);
        }
        if need && matches!(defaults, Defaults::Time | Defaults::All) {
            self.hour = Some(Width::Numeric);
            self.minute = Some(Width::Numeric);
            self.second = Some(Width::Numeric);
        }
    }

    fn day_period_only(&self) -> bool {
        false
    }

    /// Expands `dateStyle` / `timeStyle` into fields for `loc`.
    fn expanded(&self, loc: &Locale) -> Options {
        let mut o = self.clone();
        if let Some(ds) = self.date_style {
            match ds {
                Style::Full => {
                    o.weekday = Some(Width::Long);
                    o.month = Some(Width::Long);
                    o.day = Some(Width::Numeric);
                    o.year = Some(Width::Numeric);
                }
                Style::Long => {
                    o.month = Some(Width::Long);
                    o.day = Some(Width::Numeric);
                    o.year = Some(Width::Numeric);
                }
                Style::Medium => {
                    o.month = Some(Width::Short);
                    o.day = Some(Width::Numeric);
                    o.year = Some(Width::Numeric);
                }
                Style::Short => {
                    o.month = Some(if loc.short_pad { Width::TwoDigit } else { Width::Numeric });
                    o.day = Some(if loc.short_pad { Width::TwoDigit } else { Width::Numeric });
                    o.year = Some(if loc.short_full_year { Width::Numeric } else { Width::TwoDigit });
                }
            }
        }
        if let Some(ts) = self.time_style {
            o.hour = Some(Width::Numeric);
            o.minute = Some(Width::TwoDigit);
            if ts != Style::Short {
                o.second = Some(Width::TwoDigit);
            }
            match ts {
                Style::Full => o.time_zone_name = Some(ZoneName::Long),
                Style::Long => o.time_zone_name = Some(ZoneName::Short),
                _ => {}
            }
        }
        o
    }
}

/// How a locale writes a date with a month name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextOrder {
    /// `Thursday, January 2, 2020`
    EnUs,
    /// `Thursday 2 January 2020`
    EnGb,
    /// `Donnerstag, 2. Januar 2020`
    De,
    /// `jeudi 2 janvier 2020`
    Fr,
    /// `jueves, 2 de enero de 2020`
    Es,
    /// `четверг, 2 января 2020 г.`
    Ru,
    /// `2020年1月2日木曜日`
    Ja,
    /// `2020年1月2日星期四`
    Zh,
    /// `2020년 1월 2일 목요일`
    Ko,
    /// `गुरुवार, 2 जनवरी 2020`
    Hi,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumOrder {
    Mdy,
    Dmy,
    Ymd,
}

/// The data for one locale.
pub struct Locale {
    pub tag: &'static str,
    months_long: [&'static str; 12],
    /// Month names inside a full date where the language inflects them (Russian).
    months_long_in_date: Option<[&'static str; 12]>,
    months_short: [&'static str; 12],
    days_long: [&'static str; 7],
    days_short: [&'static str; 7],
    am: &'static str,
    pm: &'static str,
    hour12: bool,
    /// `오후 3:00` rather than `3:00 PM`.
    period_first: bool,
    /// Pad the hour to two digits on a 24-hour clock.
    pad_hour24: bool,
    num_order: NumOrder,
    num_sep: &'static str,
    /// Two-digit day and month in the default numeric date (`02/01/2020`).
    num_pad: bool,
    /// Text after the numeric date (`2020. 1. 2.`).
    num_end: &'static str,
    /// The `short` date style pads, and keeps a four-digit year.
    short_pad: bool,
    short_full_year: bool,
    text: TextOrder,
    /// Between the date and the time.
    date_time_sep: &'static str,
}

const EN_MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const EN_MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const EN_DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const EN_DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const CJK_MONTHS: [&str; 12] = ["1月", "2月", "3月", "4月", "5月", "6月", "7月", "8月", "9月", "10月", "11月", "12月"];
const KO_MONTHS: [&str; 12] = ["1월", "2월", "3월", "4월", "5월", "6월", "7월", "8월", "9월", "10월", "11월", "12월"];

const fn en(tag: &'static str, order: NumOrder, pad: bool, text: TextOrder, hour12: bool) -> Locale {
    Locale {
        tag,
        months_long: EN_MONTHS,
        months_long_in_date: None,
        months_short: EN_MONTHS_SHORT,
        days_long: EN_DAYS,
        days_short: EN_DAYS_SHORT,
        am: if hour12 && matches!(text, TextOrder::EnGb) { "am" } else { "AM" },
        pm: if hour12 && matches!(text, TextOrder::EnGb) { "pm" } else { "PM" },
        hour12,
        period_first: false,
        pad_hour24: true,
        num_order: order,
        num_sep: "/",
        num_pad: pad,
        num_end: "",
        short_pad: pad,
        short_full_year: pad,
        text,
        date_time_sep: ", ",
    }
}

static LOCALES: &[Locale] = &[
    en("en-US", NumOrder::Mdy, false, TextOrder::EnUs, true),
    en("en-GB", NumOrder::Dmy, true, TextOrder::EnGb, false),
    en("en-IN", NumOrder::Dmy, false, TextOrder::EnGb, true),
    en("en-AU", NumOrder::Dmy, true, TextOrder::EnGb, true),
    en("en-NZ", NumOrder::Dmy, true, TextOrder::EnGb, true),
    en("en-IE", NumOrder::Dmy, false, TextOrder::EnGb, false),
    en("en-ZA", NumOrder::Ymd, true, TextOrder::EnGb, false),
    en("en-CA", NumOrder::Ymd, true, TextOrder::EnUs, true),
    Locale {
        tag: "de-DE",
        months_long: ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"],
        months_long_in_date: None,
        months_short: ["Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sept.", "Okt.", "Nov.", "Dez."],
        days_long: ["Sonntag", "Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag"],
        days_short: ["So.", "Mo.", "Di.", "Mi.", "Do.", "Fr.", "Sa."],
        am: "AM",
        pm: "PM",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: ".",
        num_pad: false,
        num_end: "",
        short_pad: true,
        short_full_year: false,
        text: TextOrder::De,
        date_time_sep: ", ",
    },
    Locale {
        tag: "fr-FR",
        months_long: ["janvier", "février", "mars", "avril", "mai", "juin", "juillet", "août", "septembre", "octobre", "novembre", "décembre"],
        months_long_in_date: None,
        months_short: ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."],
        days_long: ["dimanche", "lundi", "mardi", "mercredi", "jeudi", "vendredi", "samedi"],
        days_short: ["dim.", "lun.", "mar.", "mer.", "jeu.", "ven.", "sam."],
        am: "AM",
        pm: "PM",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: "/",
        num_pad: true,
        num_end: "",
        short_pad: true,
        short_full_year: true,
        text: TextOrder::Fr,
        date_time_sep: " ",
    },
    Locale {
        tag: "es-ES",
        months_long: ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"],
        months_long_in_date: None,
        months_short: ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic"],
        days_long: ["domingo", "lunes", "martes", "miércoles", "jueves", "viernes", "sábado"],
        days_short: ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"],
        am: "a. m.",
        pm: "p. m.",
        hour12: false,
        period_first: false,
        pad_hour24: false,
        num_order: NumOrder::Dmy,
        num_sep: "/",
        num_pad: false,
        num_end: "",
        short_pad: false,
        short_full_year: false,
        text: TextOrder::Es,
        date_time_sep: ", ",
    },
    Locale {
        tag: "it-IT",
        months_long: ["gennaio", "febbraio", "marzo", "aprile", "maggio", "giugno", "luglio", "agosto", "settembre", "ottobre", "novembre", "dicembre"],
        months_long_in_date: None,
        months_short: ["gen", "feb", "mar", "apr", "mag", "giu", "lug", "ago", "set", "ott", "nov", "dic"],
        days_long: ["domenica", "lunedì", "martedì", "mercoledì", "giovedì", "venerdì", "sabato"],
        days_short: ["dom", "lun", "mar", "mer", "gio", "ven", "sab"],
        am: "AM",
        pm: "PM",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: "/",
        num_pad: false,
        num_end: "",
        short_pad: true,
        short_full_year: false,
        text: TextOrder::Fr,
        date_time_sep: ", ",
    },
    Locale {
        tag: "pt-BR",
        months_long: ["janeiro", "fevereiro", "março", "abril", "maio", "junho", "julho", "agosto", "setembro", "outubro", "novembro", "dezembro"],
        months_long_in_date: None,
        months_short: ["jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez."],
        days_long: ["domingo", "segunda-feira", "terça-feira", "quarta-feira", "quinta-feira", "sexta-feira", "sábado"],
        days_short: ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."],
        am: "AM",
        pm: "PM",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: "/",
        num_pad: true,
        num_end: "",
        short_pad: true,
        short_full_year: true,
        text: TextOrder::Es,
        date_time_sep: ", ",
    },
    Locale {
        tag: "nl-NL",
        months_long: ["januari", "februari", "maart", "april", "mei", "juni", "juli", "augustus", "september", "oktober", "november", "december"],
        months_long_in_date: None,
        months_short: ["jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec"],
        days_long: ["zondag", "maandag", "dinsdag", "woensdag", "donderdag", "vrijdag", "zaterdag"],
        days_short: ["zo", "ma", "di", "wo", "do", "vr", "za"],
        am: "a.m.",
        pm: "p.m.",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: "-",
        num_pad: false,
        num_end: "",
        short_pad: true,
        short_full_year: false,
        text: TextOrder::Fr,
        date_time_sep: ", ",
    },
    Locale {
        tag: "ru-RU",
        months_long: ["январь", "февраль", "март", "апрель", "май", "июнь", "июль", "август", "сентябрь", "октябрь", "ноябрь", "декабрь"],
        months_long_in_date: Some(["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"]),
        months_short: ["янв.", "февр.", "мар.", "апр.", "мая", "июн.", "июл.", "авг.", "сент.", "окт.", "нояб.", "дек."],
        days_long: ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"],
        days_short: ["вс", "пн", "вт", "ср", "чт", "пт", "сб"],
        am: "AM",
        pm: "PM",
        hour12: false,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: ".",
        num_pad: true,
        num_end: "",
        short_pad: true,
        short_full_year: true,
        text: TextOrder::Ru,
        date_time_sep: ", ",
    },
    Locale {
        tag: "hi-IN",
        months_long: ["जनवरी", "फ़रवरी", "मार्च", "अप्रैल", "मई", "जून", "जुलाई", "अगस्त", "सितंबर", "अक्तूबर", "नवंबर", "दिसंबर"],
        months_long_in_date: None,
        months_short: ["जन॰", "फ़र॰", "मार्च", "अप्रैल", "मई", "जून", "जुल॰", "अग॰", "सित॰", "अक्तू॰", "नव॰", "दिस॰"],
        days_long: ["रविवार", "सोमवार", "मंगलवार", "बुधवार", "गुरुवार", "शुक्रवार", "शनिवार"],
        days_short: ["रवि", "सोम", "मंगल", "बुध", "गुरु", "शुक्र", "शनि"],
        am: "am",
        pm: "pm",
        hour12: true,
        period_first: false,
        pad_hour24: true,
        num_order: NumOrder::Dmy,
        num_sep: "/",
        num_pad: false,
        num_end: "",
        short_pad: false,
        short_full_year: false,
        text: TextOrder::Hi,
        date_time_sep: ", ",
    },
    Locale {
        tag: "ja-JP",
        months_long: CJK_MONTHS,
        months_long_in_date: None,
        months_short: CJK_MONTHS,
        days_long: ["日曜日", "月曜日", "火曜日", "水曜日", "木曜日", "金曜日", "土曜日"],
        days_short: ["日", "月", "火", "水", "木", "金", "土"],
        am: "午前",
        pm: "午後",
        hour12: false,
        period_first: true,
        pad_hour24: false,
        num_order: NumOrder::Ymd,
        num_sep: "/",
        num_pad: false,
        num_end: "",
        short_pad: true,
        short_full_year: true,
        text: TextOrder::Ja,
        date_time_sep: " ",
    },
    Locale {
        tag: "zh-CN",
        months_long: CJK_MONTHS,
        months_long_in_date: None,
        months_short: CJK_MONTHS,
        days_long: ["星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"],
        days_short: ["周日", "周一", "周二", "周三", "周四", "周五", "周六"],
        am: "上午",
        pm: "下午",
        hour12: false,
        period_first: true,
        pad_hour24: true,
        num_order: NumOrder::Ymd,
        num_sep: "/",
        num_pad: false,
        num_end: "",
        short_pad: false,
        short_full_year: true,
        text: TextOrder::Zh,
        date_time_sep: " ",
    },
    Locale {
        tag: "ko-KR",
        months_long: KO_MONTHS,
        months_long_in_date: None,
        months_short: KO_MONTHS,
        days_long: ["일요일", "월요일", "화요일", "수요일", "목요일", "금요일", "토요일"],
        days_short: ["(일)", "(월)", "(화)", "(수)", "(목)", "(금)", "(토)"],
        am: "오전",
        pm: "오후",
        hour12: true,
        period_first: true,
        pad_hour24: true,
        num_order: NumOrder::Ymd,
        num_sep: ". ",
        num_pad: false,
        num_end: ".",
        short_pad: false,
        short_full_year: false,
        text: TextOrder::Ko,
        date_time_sep: " ",
    },
];

/// Finds the data for a BCP 47 tag: exact (case-insensitive), then the language's
/// first locale, then `en-US`.
pub fn resolve(tag: &str) -> &'static Locale {
    let lower = tag.to_ascii_lowercase().replace('_', "-");
    if let Some(l) = LOCALES.iter().find(|l| l.tag.eq_ignore_ascii_case(&lower)) {
        return l;
    }
    // Language plus region, ignoring script and extensions: `zh-Hans-CN`, `en-GB-u-hc-h23`.
    let mut parts = lower.split('-');
    let lang = parts.next().unwrap_or("");
    let region = parts.find(|p| p.len() == 2);
    if let Some(r) = region
        && let Some(l) = LOCALES.iter().find(|l| l.tag.eq_ignore_ascii_case(&format!("{lang}-{r}")))
    {
        return l;
    }
    // Chinese written in traditional script or used in Taiwan / Hong Kong shares the
    // simplified data's layout, which is close enough for dates.
    LOCALES.iter().find(|l| l.tag.split('-').next() == Some(lang)).unwrap_or(&LOCALES[0])
}

/// One piece of formatted output, as `formatToParts` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub kind: &'static str,
    pub value: String,
}

struct Out(Vec<Part>);

impl Out {
    fn lit(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Some(last) = self.0.last_mut()
            && last.kind == "literal"
        {
            last.value.push_str(s);
            return;
        }
        self.0.push(Part { kind: "literal", value: s.to_string() });
    }
    fn field(&mut self, kind: &'static str, v: String) {
        self.0.push(Part { kind, value: v });
    }
}

fn num(v: i64, w: Width) -> String {
    match w {
        Width::TwoDigit => format!("{:02}", v.rem_euclid(100)),
        _ => v.to_string(),
    }
}

fn year_num(y: i64, w: Width) -> String {
    match w {
        Width::TwoDigit => format!("{:02}", y.rem_euclid(100)),
        _ => {
            if y <= 0 {
                (1 - y).to_string()
            } else {
                y.to_string()
            }
        }
    }
}

fn month_text(loc: &Locale, m: u32, w: Width, in_date: bool) -> String {
    let m = m as usize;
    match w {
        Width::Long => match (in_date, loc.months_long_in_date) {
            (true, Some(g)) => g[m].to_string(),
            _ => loc.months_long[m].to_string(),
        },
        Width::Short => loc.months_short[m].to_string(),
        _ => loc.months_long[m].chars().next().map(|c| c.to_string()).unwrap_or_default(),
    }
}

fn weekday_text(loc: &Locale, d: u32, w: Width) -> String {
    let d = d as usize;
    match w {
        Width::Long => loc.days_long[d].to_string(),
        Width::Short => loc.days_short[d].to_string(),
        _ => loc.days_long[d].chars().next().map(|c| c.to_string()).unwrap_or_default(),
    }
}

fn era_text(year: i64, w: Width) -> &'static str {
    match (year > 0, w) {
        (true, Width::Long) => "Anno Domini",
        (false, Width::Long) => "Before Christ",
        (true, Width::Narrow) => "A",
        (false, Width::Narrow) => "B",
        (true, _) => "AD",
        (false, _) => "BC",
    }
}

/// The date part of the output.
fn format_date(out: &mut Out, loc: &Locale, f: &Fields, o: &Options) {
    let y = o.year.map(|w| year_num(f.year, w));
    let d = o.day.map(|w| num(i64::from(f.date), w));
    let wd = o.weekday.map(|w| weekday_text(loc, f.weekday, w));
    let text_month = o.month.is_some_and(Width::is_text);
    if !text_month {
        // Numeric (or month-less) dates.
        // Locales such as en-GB pad a full numeric date: 02/01/2020.
        let pad = |w: Width| if loc.num_pad && w == Width::Numeric && o.day.is_some() && o.month.is_some() { Width::TwoDigit } else { w };
        let m = o.month.map(|w| num(i64::from(f.month) + 1, pad(w)));
        let d = o.day.map(|w| num(i64::from(f.date), pad(w)));
        if let Some(w) = &wd {
            out.field("weekday", w.clone());
            if y.is_some() || m.is_some() || d.is_some() {
                out.lit(match loc.text {
                    TextOrder::Ja | TextOrder::Zh => " ",
                    TextOrder::Fr | TextOrder::EnGb if loc.tag != "en-IN" => " ",
                    _ => ", ",
                });
            }
        }
        let pieces: Vec<(&'static str, String)> = match loc.num_order {
            NumOrder::Mdy => [("month", m), ("day", d), ("year", y)],
            NumOrder::Dmy => [("day", d), ("month", m), ("year", y)],
            NumOrder::Ymd => [("year", y), ("month", m), ("day", d)],
        }
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| (k, v)))
        .collect();
        let n = pieces.len();
        for (i, (k, v)) in pieces.into_iter().enumerate() {
            if i > 0 {
                out.lit(loc.num_sep);
            }
            out.field(k, v);
            if i + 1 == n && !loc.num_end.is_empty() && n > 1 {
                out.lit(loc.num_end);
            }
        }
        if let Some(e) = o.era {
            out.lit(" ");
            out.field("era", era_text(f.year, e).to_string());
        }
        return;
    }
    let mw = o.month.unwrap_or(Width::Long);
    let m = month_text(loc, f.month, mw, d.is_some());
    match loc.text {
        TextOrder::EnUs => {
            if let Some(w) = wd {
                out.field("weekday", w);
                out.lit(", ");
            }
            out.field("month", m);
            if let Some(d) = d {
                out.lit(" ");
                out.field("day", d);
            }
            if let Some(y) = y {
                out.lit(if o.day.is_some() { ", " } else { " " });
                out.field("year", y);
            }
        }
        TextOrder::EnGb | TextOrder::Fr | TextOrder::Hi => {
            if let Some(w) = wd {
                out.field("weekday", w);
                out.lit(if loc.text == TextOrder::Hi || loc.tag == "en-IN" { ", " } else { " " });
            }
            if let Some(d) = d {
                out.field("day", d);
                out.lit(" ");
            }
            out.field("month", m);
            if let Some(y) = y {
                out.lit(" ");
                out.field("year", y);
            }
        }
        TextOrder::De => {
            if let Some(w) = wd {
                out.field("weekday", w);
                out.lit(", ");
            }
            if let Some(d) = d {
                out.field("day", d);
                out.lit(". ");
            }
            out.field("month", m);
            if let Some(y) = y {
                out.lit(" ");
                out.field("year", y);
            }
        }
        TextOrder::Es => {
            if let Some(w) = wd {
                out.field("weekday", w);
                out.lit(", ");
            }
            if let Some(d) = d {
                out.field("day", d);
                out.lit(" de ");
            }
            out.field("month", m);
            if let Some(y) = y {
                out.lit(" de ");
                out.field("year", y);
            }
        }
        TextOrder::Ru => {
            if let Some(w) = wd {
                out.field("weekday", w);
                out.lit(", ");
            }
            if let Some(d) = d {
                out.field("day", d);
                out.lit(" ");
            }
            out.field("month", m);
            if let Some(y) = y {
                out.lit(" ");
                out.field("year", y);
                out.lit(" г.");
            }
        }
        TextOrder::Ja | TextOrder::Zh | TextOrder::Ko => {
            let ko = loc.text == TextOrder::Ko;
            if let Some(y) = y {
                out.field("year", y);
                out.lit(if ko { "년 " } else { "年" });
            }
            out.field("month", m);
            if let Some(d) = d {
                if ko {
                    out.lit(" ");
                }
                out.field("day", d);
                out.lit(if ko { "일" } else { "日" });
            }
            if let Some(w) = wd {
                if ko {
                    out.lit(" ");
                }
                out.field("weekday", w);
            }
        }
    }
    if let Some(e) = o.era {
        out.lit(" ");
        out.field("era", era_text(f.year, e).to_string());
    }
}

/// The time part of the output.
fn format_time(out: &mut Out, loc: &Locale, f: &Fields, o: &Options, tz: &TimeZone, tv: f64) {
    let cycle = match (o.hour12, o.hour_cycle) {
        (Some(true), _) => {
            if loc.text == TextOrder::Ja { HourCycle::H11 } else { HourCycle::H12 }
        }
        (Some(false), _) => HourCycle::H23,
        (None, Some(c)) => c,
        (None, None) => {
            if loc.hour12 {
                HourCycle::H12
            } else {
                HourCycle::H23
            }
        }
    };
    let twelve = cycle.twelve();
    let mut pieces: Vec<(&'static str, String)> = Vec::new();
    if let Some(w) = o.hour {
        let h = f.hour as i64;
        let shown = match cycle {
            HourCycle::H11 => h % 12,
            HourCycle::H12 => {
                if h % 12 == 0 {
                    12
                } else {
                    h % 12
                }
            }
            HourCycle::H23 => h,
            HourCycle::H24 => {
                if h == 0 {
                    24
                } else {
                    h
                }
            }
        };
        let pad = w == Width::TwoDigit || (!twelve && loc.pad_hour24 && (o.minute.is_some() || w == Width::TwoDigit));
        pieces.push(("hour", if pad { format!("{shown:02}") } else { shown.to_string() }));
    }
    if o.minute.is_some() {
        let pad = o.hour.is_some() || o.minute == Some(Width::TwoDigit);
        pieces.push(("minute", if pad { format!("{:02}", f.minute) } else { f.minute.to_string() }));
    }
    if o.second.is_some() {
        let pad = o.minute.is_some() || o.second == Some(Width::TwoDigit);
        pieces.push(("second", if pad { format!("{:02}", f.second) } else { f.second.to_string() }));
    }
    let period = (twelve && o.hour.is_some()).then_some(if f.hour < 12 { loc.am } else { loc.pm });
    if let (Some(p), true) = (period, loc.period_first) {
        out.field("dayPeriod", p.to_string());
        if loc.text == TextOrder::Ko {
            out.lit(" ");
        }
    }
    for (i, (k, v)) in pieces.iter().enumerate() {
        if i > 0 {
            out.lit(":");
        }
        out.field(k, v.clone());
    }
    if o.fractional_digits > 0 {
        let ms = format!("{:03}", f.ms);
        out.lit(".");
        out.field("fractionalSecond", ms[..usize::from(o.fractional_digits.min(3))].to_string());
    }
    if let (Some(p), false) = (period, loc.period_first) {
        out.lit(" ");
        out.field("dayPeriod", p.to_string());
    }
    if let Some(zn) = o.time_zone_name {
        let name = match zn {
            ZoneName::Short | ZoneName::ShortGeneric => zone_names::short_name(tz, tv),
            ZoneName::ShortOffset => zone_names::gmt_offset_name(super::time::offset_ms(tz, tv), false),
            ZoneName::LongOffset => zone_names::gmt_offset_name(super::time::offset_ms(tz, tv), true),
            ZoneName::Long | ZoneName::LongGeneric => zone_names::long_name(tz, tv)
                .unwrap_or_else(|| zone_names::gmt_offset_name(super::time::offset_ms(tz, tv), true)),
        };
        out.lit(" ");
        out.field("timeZoneName", name);
    }
}

/// Formats the time value `tv` (finite) in `tz` for `loc`, returning its parts.
pub fn format_to_parts(tv: f64, tz: &TimeZone, loc: &Locale, opts: &Options) -> Vec<Part> {
    let o = opts.expanded(loc);
    let f = Fields::of(local_time(tz, tv)).expect("caller checks the time value");
    let mut out = Out(Vec::new());
    let has_date = o.has_date_fields() || o.era.is_some();
    let has_time = o.has_time_fields() || o.time_zone_name.is_some();
    if has_date {
        format_date(&mut out, loc, &f, &o);
    }
    if has_time {
        if has_date {
            let sep = if o.date_style.is_some_and(|s| matches!(s, Style::Full | Style::Long)) && loc.text == TextOrder::EnUs {
                " at "
            } else {
                loc.date_time_sep
            };
            out.lit(sep);
        }
        format_time(&mut out, loc, &f, &o, tz, tv);
    }
    out.0
}

/// [`format_to_parts`] joined into one string.
pub fn format(tv: f64, tz: &TimeZone, loc: &Locale, opts: &Options) -> String {
    format_to_parts(tv, tz, loc, opts).into_iter().map(|p| p.value).collect()
}

/// The hour cycle a locale uses unless told otherwise.
pub fn default_hour_cycle(loc: &Locale) -> HourCycle {
    if loc.hour12 { HourCycle::H12 } else { HourCycle::H23 }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2020-01-02T15:04:05.678Z, a Thursday.
    const T: f64 = 1_577_977_445_678.0;

    fn fmt(tag: &str, o: Options) -> String {
        format(T, &TimeZone::utc(), resolve(tag), &o)
    }
    fn all(tag: &str) -> String {
        let mut o = Options::default();
        o.apply_defaults(Required::Any, Defaults::All);
        fmt(tag, o)
    }
    fn date(tag: &str) -> String {
        let mut o = Options::default();
        o.apply_defaults(Required::Date, Defaults::Date);
        fmt(tag, o)
    }
    fn time(tag: &str) -> String {
        let mut o = Options::default();
        o.apply_defaults(Required::Time, Defaults::Time);
        fmt(tag, o)
    }
    fn styled(tag: &str, ds: Option<Style>, ts: Option<Style>) -> String {
        fmt(tag, Options { date_style: ds, time_style: ts, ..Options::default() })
    }

    #[test]
    fn defaults_per_locale() {
        assert_eq!(all("en-US"), "1/2/2020, 3:04:05 PM");
        assert_eq!(all("en-GB"), "02/01/2020, 15:04:05");
        assert_eq!(all("en-IN"), "2/1/2020, 3:04:05 pm");
        assert_eq!(all("de-DE"), "2.1.2020, 15:04:05");
        assert_eq!(all("de"), "2.1.2020, 15:04:05");
        assert_eq!(all("fr"), "02/01/2020 15:04:05");
        assert_eq!(all("es"), "2/1/2020, 15:04:05");
        assert_eq!(all("ja"), "2020/1/2 15:04:05");
        assert_eq!(all("zh-CN"), "2020/1/2 15:04:05");
        assert_eq!(all("ko"), "2020. 1. 2. 오후 3:04:05");
        assert_eq!(all("ru"), "02.01.2020, 15:04:05");
        assert_eq!(all("nl"), "2-1-2020, 15:04:05");
        assert_eq!(all("xx-YY"), "1/2/2020, 3:04:05 PM");
        assert_eq!(date("en-US"), "1/2/2020");
        assert_eq!(time("en-US"), "3:04:05 PM");
        assert_eq!(time("hi"), "3:04:05 pm");
    }

    #[test]
    fn styles() {
        assert_eq!(styled("en-US", Some(Style::Full), None), "Thursday, January 2, 2020");
        assert_eq!(styled("en-US", Some(Style::Long), None), "January 2, 2020");
        assert_eq!(styled("en-US", Some(Style::Medium), None), "Jan 2, 2020");
        assert_eq!(styled("en-US", Some(Style::Short), None), "1/2/20");
        assert_eq!(styled("en-GB", Some(Style::Full), None), "Thursday 2 January 2020");
        assert_eq!(styled("en-GB", Some(Style::Short), None), "02/01/2020");
        assert_eq!(styled("de", Some(Style::Full), None), "Donnerstag, 2. Januar 2020");
        assert_eq!(styled("fr", Some(Style::Long), None), "2 janvier 2020");
        assert_eq!(styled("es", Some(Style::Full), None), "jueves, 2 de enero de 2020");
        assert_eq!(styled("ru", Some(Style::Long), None), "2 января 2020 г.");
        assert_eq!(styled("ja", Some(Style::Full), None), "2020年1月2日木曜日");
        assert_eq!(styled("ko", Some(Style::Long), None), "2020년 1월 2일");
        assert_eq!(styled("en-US", None, Some(Style::Short)), "3:04 PM");
        assert_eq!(styled("en-US", Some(Style::Medium), Some(Style::Short)), "Jan 2, 2020, 3:04 PM");
        assert_eq!(styled("en-US", Some(Style::Long), Some(Style::Long)), "January 2, 2020 at 3:04:05 PM UTC");
        assert_eq!(styled("de", None, Some(Style::Medium)), "15:04:05");
    }

    #[test]
    fn fields() {
        let o = Options { month: Some(Width::Long), year: Some(Width::Numeric), ..Options::default() };
        assert_eq!(fmt("en-US", o), "January 2020");
        let o = Options { weekday: Some(Width::Short), ..Options::default() };
        assert_eq!(fmt("en-US", o), "Thu");
        let o = Options { hour: Some(Width::Numeric), minute: Some(Width::TwoDigit), hour12: Some(false), ..Options::default() };
        assert_eq!(fmt("en-US", o), "15:04");
        let o = Options {
            hour: Some(Width::TwoDigit),
            minute: Some(Width::TwoDigit),
            second: Some(Width::TwoDigit),
            fractional_digits: 2,
            ..Options::default()
        };
        assert_eq!(fmt("en-US", o), "03:04:05.67 PM");
        let o = Options { hour: Some(Width::Numeric), time_zone_name: Some(ZoneName::ShortOffset), ..Options::default() };
        assert_eq!(format(T, &TimeZone::Offset(330), resolve("en-US"), &o), "8 PM GMT+5:30");
        let o = Options { year: Some(Width::Numeric), era: Some(Width::Short), ..Options::default() };
        assert_eq!(fmt("en-US", o), "2020 AD");
    }

    #[test]
    fn parts() {
        let mut o = Options::default();
        o.apply_defaults(Required::Date, Defaults::Date);
        let p = format_to_parts(T, &TimeZone::utc(), resolve("en-US"), &o);
        let kinds: Vec<&str> = p.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, ["month", "literal", "day", "literal", "year"]);
    }
}
