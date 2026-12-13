//! Full ECMA-402 `Intl.DateTimeFormat` engine backed by our embedded CLDR locale tables.
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`).

use super::cldr::{LocaleData, ParsedLocale, resolve_locale, transliterate_digits};
use super::number::FormatPart;
use crate::date::time::civil_from_days;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextWidth {
    Long,
    Short,
    Narrow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NumericWidth {
    Numeric,
    TwoDigit,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MonthStyle {
    Numeric,
    TwoDigit,
    Long,
    Short,
    Narrow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DateTimeStyle {
    Full,
    Long,
    Medium,
    Short,
}

#[derive(Clone, Debug)]
pub struct DateTimeOptions {
    pub locale: &'static LocaleData,
    pub resolved_tag: String,
    pub numbering_system: String,
    pub time_zone: String,
    /// Fixed UTC offset in minutes for the resolved timezone (e.g. `Asia/Kolkata` -> `+330`).
    pub tz_offset_minutes: i32,
    pub hour12: bool,
    pub date_style: Option<DateTimeStyle>,
    pub time_style: Option<DateTimeStyle>,
    pub weekday: Option<TextWidth>,
    pub era: Option<TextWidth>,
    pub year: Option<NumericWidth>,
    pub month: Option<MonthStyle>,
    pub day: Option<NumericWidth>,
    pub hour: Option<NumericWidth>,
    pub minute: Option<NumericWidth>,
    pub second: Option<NumericWidth>,
    pub time_zone_name: Option<String>,
}

impl DateTimeOptions {
    pub fn default_for_locale(tag: &str) -> Self {
        let locale = resolve_locale(tag);
        let nu = ParsedLocale::parse(tag)
            .ok()
            .and_then(|p| p.numbering_system)
            .unwrap_or_else(|| locale.default_numbering.to_string());
        Self {
            locale,
            resolved_tag: locale.tag.to_string(),
            numbering_system: nu,
            time_zone: "UTC".into(),
            tz_offset_minutes: 0,
            hour12: locale.default_hour12,
            date_style: None,
            time_style: None,
            weekday: None,
            era: None,
            year: None,
            month: None,
            day: None,
            hour: None,
            minute: None,
            second: None,
            time_zone_name: None,
        }
    }

    pub fn set_time_zone(&mut self, tz: &str) {
        self.time_zone = tz.to_string();
        self.tz_offset_minutes = resolve_tz_offset_minutes(tz);
    }

    pub fn finalize_defaults(&mut self) {
        if let Some(ds) = self.date_style {
            match ds {
                DateTimeStyle::Full => {
                    self.weekday = Some(TextWidth::Long);
                    self.year = Some(NumericWidth::Numeric);
                    self.month = Some(MonthStyle::Long);
                    self.day = Some(NumericWidth::Numeric);
                }
                DateTimeStyle::Long => {
                    self.year = Some(NumericWidth::Numeric);
                    self.month = Some(MonthStyle::Long);
                    self.day = Some(NumericWidth::Numeric);
                }
                DateTimeStyle::Medium => {
                    self.year = Some(NumericWidth::Numeric);
                    self.month = Some(MonthStyle::Short);
                    self.day = Some(NumericWidth::Numeric);
                }
                DateTimeStyle::Short => {
                    self.year = Some(NumericWidth::Numeric);
                    self.month = Some(MonthStyle::Numeric);
                    self.day = Some(NumericWidth::Numeric);
                }
            }
        }
        if let Some(ts) = self.time_style {
            match ts {
                DateTimeStyle::Full | DateTimeStyle::Long => {
                    self.hour = Some(NumericWidth::Numeric);
                    self.minute = Some(NumericWidth::TwoDigit);
                    self.second = Some(NumericWidth::TwoDigit);
                    self.time_zone_name = Some("short".into());
                }
                DateTimeStyle::Medium => {
                    self.hour = Some(NumericWidth::Numeric);
                    self.minute = Some(NumericWidth::TwoDigit);
                    self.second = Some(NumericWidth::TwoDigit);
                }
                DateTimeStyle::Short => {
                    self.hour = Some(NumericWidth::Numeric);
                    self.minute = Some(NumericWidth::TwoDigit);
                }
            }
        }
        // If no component was selected at all, ECMA-402 defaults to numeric year/month/day.
        if self.weekday.is_none()
            && self.year.is_none()
            && self.month.is_none()
            && self.day.is_none()
            && self.hour.is_none()
            && self.minute.is_none()
            && self.second.is_none()
        {
            self.year = Some(NumericWidth::Numeric);
            self.month = Some(MonthStyle::Numeric);
            self.day = Some(NumericWidth::Numeric);
        }
    }
}

/// Resolves common IANA time zones and `UTC±HH:MM` offsets to minutes east of UTC.
pub fn resolve_tz_offset_minutes(tz: &str) -> i32 {
    match tz {
        "UTC" | "Etc/UTC" | "GMT" | "Etc/GMT" | "Europe/London" => 0,
        "Asia/Kolkata" | "Asia/Calcutta" | "IST" | "Asia/Colombo" => 330,
        "Asia/Kathmandu" | "Asia/Katmandu" => 345,
        "Asia/Dhaka" => 360,
        "Asia/Karachi" => 300,
        "Asia/Dubai" => 240,
        "Asia/Riyadh" => 180,
        "Asia/Singapore" | "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Taipei" => 480,
        "Asia/Tokyo" | "Asia/Seoul" => 540,
        "Australia/Sydney" => 600,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Madrid" | "Europe/Rome" => 60,
        "Europe/Moscow" => 180,
        "America/New_York" => -300,
        "America/Chicago" => -360,
        "America/Denver" => -420,
        "America/Los_Angeles" => -480,
        "America/Sao_Paulo" => -180,
        other => {
            // Parse `+HH:MM` / `-HH:MM` or `UTC+5:30`
            let s = other.strip_prefix("UTC").or_else(|| other.strip_prefix("GMT")).unwrap_or(other);
            if let Some(sign) = s.bytes().next().and_then(|b| match b {
                b'+' => Some(1i32),
                b'-' => Some(-1i32),
                _ => None,
            }) {
                let rest = &s[1..];
                let (hh, mm) = rest.split_once(':').unwrap_or((rest, "0"));
                if let (Ok(h), Ok(m)) = (hh.parse::<i32>(), mm.parse::<i32>()) {
                    return sign * (h * 60 + m);
                }
            }
            0
        }
    }
}

fn fmt_num(v: i64, width: NumericWidth, nu: &str) -> String {
    let raw = match width {
        NumericWidth::Numeric => v.to_string(),
        NumericWidth::TwoDigit => format!("{:02}", v.abs() % 100),
    };
    transliterate_digits(&raw, nu)
}

/// Formats epoch milliseconds `epoch_ms` into ECMA-402 [`FormatPart`]s.
pub fn format_datetime_parts(opts: &DateTimeOptions, epoch_ms: f64) -> Result<Vec<FormatPart>, &'static str> {
    if !epoch_ms.is_finite() {
        return Err("Invalid time value");
    }
    let ms = epoch_ms.trunc() as i64 + (opts.tz_offset_minutes as i64) * 60_000;
    let days = ms.div_euclid(86_400_000);
    let rem_ms = ms.rem_euclid(86_400_000);
    let hour24 = (rem_ms / 3_600_000) as usize;
    let minute = ((rem_ms % 3_600_000) / 60_000) as usize;
    let second = ((rem_ms % 60_000) / 1_000) as usize;

    let (year, month1, day) = civil_from_days(days);
    let month0 = (month1 as usize).saturating_sub(1).min(11);
    let wd = (days + 4).rem_euclid(7) as usize; // 1970-01-01 was Thursday (4) -> 0=Sun..6=Sat
    let loc = opts.locale;
    let nu = &opts.numbering_system;

    let mut parts = Vec::new();
    let has_date = opts.weekday.is_some() || opts.year.is_some() || opts.month.is_some() || opts.day.is_some();
    let has_time = opts.hour.is_some() || opts.minute.is_some() || opts.second.is_some();

    if let Some(wd_style) = opts.weekday {
        let label = match wd_style {
            TextWidth::Long => loc.weekdays_long[wd],
            TextWidth::Short => loc.weekdays_short[wd],
            TextWidth::Narrow => loc.weekdays_narrow[wd],
        };
        parts.push(FormatPart { kind: "weekday", value: label.into() });
        if opts.year.is_some() || opts.month.is_some() || opts.day.is_some() {
            parts.push(FormatPart { kind: "literal", value: ", ".into() });
        }
    }

    let is_named_month = matches!(opts.month, Some(MonthStyle::Long | MonthStyle::Short | MonthStyle::Narrow));

    if is_named_month {
        // Human-readable date format (e.g. "13 December 2026" in en-IN/hi-IN, "December 13, 2026" in en-US, "2026年12月13日" in ja/zh)
        let m_label = match opts.month.unwrap() {
            MonthStyle::Long => loc.months_long[month0],
            MonthStyle::Short => loc.months_short[month0],
            MonthStyle::Narrow => loc.months_narrow[month0],
            _ => unreachable!(),
        };
        match loc.date_order {
            "mdy" => {
                parts.push(FormatPart { kind: "month", value: m_label.into() });
                if let Some(dw) = opts.day {
                    parts.push(FormatPart { kind: "literal", value: " ".into() });
                    parts.push(FormatPart { kind: "day", value: fmt_num(day as i64, dw, nu) });
                }
                if let Some(yw) = opts.year {
                    parts.push(FormatPart { kind: "literal", value: if opts.day.is_some() { ", " } else { " " }.into() });
                    let yval = if year <= 0 { 1 - year } else { year };
                    parts.push(FormatPart { kind: "year", value: fmt_num(yval, yw, nu) });
                }
            }
            "ymd" => {
                if let Some(yw) = opts.year {
                    let yval = if year <= 0 { 1 - year } else { year };
                    parts.push(FormatPart { kind: "year", value: fmt_num(yval, yw, nu) });
                    parts.push(FormatPart { kind: "literal", value: "年".into() });
                }
                parts.push(FormatPart { kind: "month", value: m_label.into() });
                if let Some(dw) = opts.day {
                    parts.push(FormatPart { kind: "day", value: fmt_num(day as i64, dw, nu) });
                    parts.push(FormatPart { kind: "literal", value: "日".into() });
                }
            }
            _ => {
                // dmy (hi-IN, en-IN, bn-IN, fr-FR, de-DE, es-ES, ar-SA, ru-RU, ...)
                if let Some(dw) = opts.day {
                    parts.push(FormatPart { kind: "day", value: fmt_num(day as i64, dw, nu) });
                    parts.push(FormatPart { kind: "literal", value: " ".into() });
                }
                parts.push(FormatPart { kind: "month", value: m_label.into() });
                if let Some(yw) = opts.year {
                    parts.push(FormatPart { kind: "literal", value: " ".into() });
                    let yval = if year <= 0 { 1 - year } else { year };
                    parts.push(FormatPart { kind: "year", value: fmt_num(yval, yw, nu) });
                }
            }
        }
    } else if opts.year.is_some() || opts.month.is_some() || opts.day.is_some() {
        // Numeric date format respecting locale `date_order` & `date_sep`.
        let mut fields: Vec<(&'static str, String)> = Vec::new();
        let m_num = opts.month.map(|ms| {
            let w = if ms == MonthStyle::TwoDigit { NumericWidth::TwoDigit } else { NumericWidth::Numeric };
            fmt_num((month0 + 1) as i64, w, nu)
        });
        let d_num = opts.day.map(|dw| fmt_num(day as i64, dw, nu));
        let y_num = opts.year.map(|yw| {
            let yval = if year <= 0 { 1 - year } else { year };
            fmt_num(yval, yw, nu)
        });
        match loc.date_order {
            "mdy" => {
                if let Some(v) = m_num { fields.push(("month", v)); }
                if let Some(v) = d_num { fields.push(("day", v)); }
                if let Some(v) = y_num { fields.push(("year", v)); }
            }
            "ymd" => {
                if let Some(v) = y_num { fields.push(("year", v)); }
                if let Some(v) = m_num { fields.push(("month", v)); }
                if let Some(v) = d_num { fields.push(("day", v)); }
            }
            _ => {
                if let Some(v) = d_num { fields.push(("day", v)); }
                if let Some(v) = m_num { fields.push(("month", v)); }
                if let Some(v) = y_num { fields.push(("year", v)); }
            }
        }
        for (i, (k, v)) in fields.into_iter().enumerate() {
            if i > 0 {
                parts.push(FormatPart { kind: "literal", value: loc.date_sep.into() });
            }
            parts.push(FormatPart { kind: k, value: v });
        }
    }

    if opts.era.is_some() {
        let era_str = if year <= 0 { loc.eras_short[0] } else { loc.eras_short[1] };
        if !parts.is_empty() {
            parts.push(FormatPart { kind: "literal", value: " ".into() });
        }
        parts.push(FormatPart { kind: "era", value: era_str.into() });
    }

    if has_date && has_time {
        parts.push(FormatPart { kind: "literal", value: ", ".into() });
    }

    if has_time {
        let (h_display, is_pm) = if opts.hour12 {
            let pm = hour24 >= 12;
            let h12 = match hour24 % 12 {
                0 => 12,
                x => x,
            };
            (h12, pm)
        } else {
            (hour24, false)
        };
        let mut t_emitted = false;
        if let Some(hw) = opts.hour {
            parts.push(FormatPart { kind: "hour", value: fmt_num(h_display as i64, hw, nu) });
            t_emitted = true;
        }
        if let Some(mw) = opts.minute {
            if t_emitted {
                parts.push(FormatPart { kind: "literal", value: ":".into() });
            }
            parts.push(FormatPart { kind: "minute", value: fmt_num(minute as i64, mw, nu) });
            t_emitted = true;
        }
        if let Some(sw) = opts.second {
            if t_emitted {
                parts.push(FormatPart { kind: "literal", value: ":".into() });
            }
            parts.push(FormatPart { kind: "second", value: fmt_num(second as i64, sw, nu) });
        }
        if opts.hour12 && opts.hour.is_some() {
            parts.push(FormatPart { kind: "literal", value: " ".into() });
            parts.push(FormatPart {
                kind: "dayPeriod",
                value: loc.am_pm[usize::from(is_pm)].into(),
            });
        }
    }

    if opts.time_zone_name.is_some() {
        if !parts.is_empty() {
            parts.push(FormatPart { kind: "literal", value: " ".into() });
        }
        let tz_label = if opts.tz_offset_minutes == 0 {
            "UTC".to_string()
        } else if opts.time_zone == "Asia/Kolkata" || opts.time_zone == "Asia/Calcutta" {
            "IST".to_string()
        } else {
            let sign = if opts.tz_offset_minutes >= 0 { '+' } else { '-' };
            let abs = opts.tz_offset_minutes.abs();
            format!("GMT{sign}{}:{:02}", abs / 60, abs % 60)
        };
        parts.push(FormatPart { kind: "timeZoneName", value: tz_label });
    }

    Ok(parts)
}

pub fn format_datetime(opts: &DateTimeOptions, epoch_ms: f64) -> Result<String, &'static str> {
    let parts = format_datetime_parts(opts, epoch_ms)?;
    let mut out = String::new();
    for p in parts {
        out.push_str(&p.value);
    }
    Ok(out)
}
