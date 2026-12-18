//! `Intl.DateTimeFormat` on CLDR patterns: compiling options into a pattern, formatting
//! time values to parts in every supported calendar and time zone, and date ranges.
//!
//! A [`Format`] is compiled once per `DateTimeFormat` object (and cached by its options):
//! the options become a skeleton (`yMMMd`) or a date and time style, the locale's pattern
//! generator ([`super::dt_pattern::Generator`]) turns that into a pattern (`MMM d, y`), and
//! each format call fills the pattern's fields from the calendar date of the time value:
//!
//! - eras, years, months (with leap months and the Hebrew Adar), days and weekdays come from
//!   the Temporal calendar engine, so `Intl.DateTimeFormat` and `Temporal` agree on every
//!   date in all sixteen calendars;
//! - day periods follow the CLDR day period rules of the language (`in the morning`, `noon`);
//! - time zone names follow UTS #35: specific and generic metazone names, the localized GMT
//!   format as the fallback, and the generic location format with exemplar cities;
//! - digits follow the numbering system (`arab`, `deva`, `thai`, ...).
//!
//! Like V8, a narrow no-break space in a pattern prints as a plain space (`10:00 AM`), and
//! ranges keep the CLDR interval patterns unchanged.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::dt_data::{self, DtLocale};
use super::dt_pattern::{self, Diff, Generator, IntervalPattern, IntervalPlan, Item};
use super::{locale_id, number_data};
use crate::temporal::calendar::Cal;
use crate::temporal::iso::{self, IsoDate};
use crate::temporal::tz::{self, TimeZone};

/// What `Intl.DateTimeFormat` resolved: the input of [`compile`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Spec {
    /// The data locale (`en-US`, `de`, `zh-Hant-TW`).
    pub locale: String,
    /// The resolved calendar identifier (`gregory`, `hebrew`, `islamic-civil`, ...).
    pub calendar: String,
    pub numbering: String,
    /// A named time zone or an offset `±HH:MM`.
    pub time_zone: String,
    /// `h11`, `h12`, `h23` or `h24` when the format shows an hour.
    pub hour_cycle: Option<String>,
    pub date_style: Option<String>,
    pub time_style: Option<String>,
    /// The date-time component options that are set (`("month", "long")`).
    pub fields: Vec<(String, String)>,
    /// For a Temporal value formatted with a date or time style: the fields of the style
    /// pattern to keep (`date`, `time`, `datetime`, `year-month`, `month-day`).
    pub restrict: Option<String>,
}

/// The time zone of a format.
#[derive(Clone, Debug)]
enum Zone {
    /// A fixed offset in minutes (`+05:30`).
    Offset(i64),
    /// A named zone with its identifier and CLDR identifier.
    Named { zone: TimeZone, id: String, cldr: Option<&'static str> },
}

/// A compiled `Intl.DateTimeFormat`.
pub struct Format {
    loc: &'static DtLocale,
    language: String,
    cal: Cal,
    ccal: &'static str,
    digits: Option<[char; 10]>,
    zone: Zone,
    /// The pattern as ICU generated it.
    pub raw_pattern: String,
    /// The pattern used by `format` (narrow no-break spaces as plain spaces).
    pub pattern: String,
    items: Vec<Item>,
    generator: Rc<Generator>,
    plan: OnceCell<IntervalPlan>,
    hour_char: Option<char>,
}

/// One formatted part: its type (`month`, `literal`, ...) and text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub kind: &'static str,
    pub value: String,
}

/// A part of a formatted range, with where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangePart {
    pub kind: &'static str,
    pub value: String,
    pub source: &'static str,
}

/// Generators are keyed by locale, calendar, hour-cycle letter and numbering system.
type GeneratorKey = (String, &'static str, char, String);

thread_local! {
    static FORMATS: RefCell<HashMap<Spec, Rc<Format>>> = RefCell::new(HashMap::new());
    static GENERATORS: RefCell<HashMap<GeneratorKey, Rc<Generator>>> = RefCell::new(HashMap::new());
}

/// The calendar of a resolved calendar identifier (`islamic` and `islamic-rgsa` are not
/// available and fall back to the civil Islamic calendar).
pub fn calendar_of(id: &str) -> Cal {
    match id {
        "islamic" | "islamic-rgsa" => Cal::IslamicCivil,
        _ => Cal::from_id(id).unwrap_or(Cal::Gregory),
    }
}

/// The CLDR calendar whose data a calendar uses (`iso8601` uses the Gregorian data).
fn data_calendar(cal: Cal) -> &'static str {
    dt_data::cldr_calendar(cal)
}

/// The hour letter of an hour cycle.
pub fn hour_letter(hc: &str) -> char {
    match hc {
        "h11" => 'K',
        "h12" => 'h',
        "h24" => 'k',
        _ => 'H',
    }
}

fn hour_cycle_of(letter: char) -> &'static str {
    match letter {
        'K' => "h11",
        'h' => "h12",
        'k' => "h24",
        _ => "h23",
    }
}

fn language_and_region(tag: &str) -> (String, String) {
    let mut lang = String::new();
    let mut region = String::new();
    for (i, sub) in tag.split('-').enumerate() {
        if i == 0 {
            lang = sub.to_ascii_lowercase();
        } else if sub.len() == 1 {
            break;
        } else if (sub.len() == 2 && sub.chars().all(|c| c.is_ascii_alphabetic())) || (sub.len() == 3 && sub.chars().all(|c| c.is_ascii_digit())) {
            region = sub.to_ascii_uppercase();
        }
    }
    (lang, region)
}

/// The locale's preferred hour letter (`h` in `en-US`, `H` in `de`).
pub fn default_hour_letter(tag: &str) -> char {
    let (lang, region) = language_and_region(tag);
    let cycles = locale_id::hour_cycles(&lang, &region);
    hour_letter(cycles.first().copied().unwrap_or("h23"))
}

fn generator(loc: &'static DtLocale, tag: &str, ccal: &'static str, numbering: &str) -> Rc<Generator> {
    let hour = default_hour_letter(tag);
    let nu = if numbering.is_empty() { "latn" } else { numbering };
    let key = (loc.id.to_string(), ccal, hour, nu.to_string());
    if let Some(g) = GENERATORS.with(|m| m.borrow().get(&key).cloned()) {
        return g;
    }
    // The decimal sign before fractional seconds is the numbering system's.
    let decimal = number_data::for_locale(tag).symbols(nu).decimal;
    let g = Rc::new(Generator::new(loc, ccal, hour, decimal));
    GENERATORS.with(|m| m.borrow_mut().insert(key, g.clone()));
    g
}

/// The skeleton letters of one `Intl.DateTimeFormat` component option.
fn skeleton_part(name: &str, value: &str, hour: char) -> String {
    let rep = |c: char, n: usize| std::iter::repeat_n(c, n).collect::<String>();
    match (name, value) {
        ("weekday", "narrow") => rep('E', 5),
        ("weekday", "short") => rep('E', 3),
        ("weekday", "long") => rep('E', 4),
        ("era", "narrow") => rep('G', 5),
        ("era", "short") => rep('G', 1),
        ("era", "long") => rep('G', 4),
        ("year", "2-digit") => rep('y', 2),
        ("year", _) => rep('y', 1),
        ("month", "2-digit") => rep('M', 2),
        ("month", "numeric") => rep('M', 1),
        ("month", "narrow") => rep('M', 5),
        ("month", "short") => rep('M', 3),
        ("month", "long") => rep('M', 4),
        ("day", "2-digit") => rep('d', 2),
        ("day", _) => rep('d', 1),
        ("dayPeriod", "narrow") => rep('B', 5),
        ("dayPeriod", "short") => rep('B', 1),
        ("dayPeriod", "long") => rep('B', 4),
        ("hour", "2-digit") => rep(hour, 2),
        ("hour", _) => rep(hour, 1),
        ("minute", "2-digit") => rep('m', 2),
        ("minute", _) => rep('m', 1),
        ("second", "2-digit") => rep('s', 2),
        ("second", _) => rep('s', 1),
        ("fractionalSecondDigits", n) => rep('S', n.parse().unwrap_or(1)),
        ("timeZoneName", "short") => rep('z', 1),
        ("timeZoneName", "long") => rep('z', 4),
        ("timeZoneName", "shortOffset") => rep('O', 1),
        ("timeZoneName", "longOffset") => rep('O', 4),
        ("timeZoneName", "shortGeneric") => rep('v', 1),
        ("timeZoneName", "longGeneric") => rep('v', 4),
        _ => String::new(),
    }
}

fn zone_of(name: &str) -> Zone {
    if let Some(rest) = name.strip_prefix(['+', '-']) {
        let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
        let total = h.parse::<i64>().unwrap_or(0) * 60 + m.parse::<i64>().unwrap_or(0);
        return Zone::Offset(if name.starts_with('-') { -total } else { total });
    }
    use crate::temporal::parse::TzId;
    match tz::time_zone_from_id(&TzId::Name(name.to_string())) {
        Ok(zone) => {
            let id = zone.id();
            let cldr = if matches!(id.as_str(), "UTC" | "Etc/UTC" | "Etc/GMT") { Some("Etc/UTC") } else { dt_data::cldr_zone_id(&id) };
            Zone::Named { zone, id, cldr }
        }
        Err(_) => Zone::Offset(0),
    }
}

/// Compiles (or finds in the cache) the format of a resolved `Intl.DateTimeFormat`.
pub fn compile(spec: &Spec) -> Rc<Format> {
    if let Some(f) = FORMATS.with(|m| m.borrow().get(spec).cloned()) {
        return f;
    }
    let f = Rc::new(build(spec));
    FORMATS.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 512 {
            m.clear();
        }
        m.insert(spec.clone(), f.clone());
    });
    f
}

fn build(spec: &Spec) -> Format {
    let loc = dt_data::for_locale(&spec.locale);
    let cal = calendar_of(&spec.calendar);
    let ccal = data_calendar(cal);
    let generator = generator(loc, &spec.locale, ccal, &spec.numbering);
    let hc = spec.hour_cycle.as_deref().map(hour_letter);
    let raw = if spec.date_style.is_some() || spec.time_style.is_some() {
        let p = style_pattern(loc, &generator, ccal, spec, hc);
        match spec.restrict.as_deref() {
            Some(kind) => restrict_pattern(&generator, &p, kind, hc),
            None => p,
        }
    } else {
        let hour = hc.unwrap_or_else(|| default_hour_letter(&spec.locale));
        let mut skeleton = String::new();
        for (name, value) in &spec.fields {
            skeleton.push_str(&skeleton_part(name, value, hour));
        }
        let mut p = generator.best_pattern(&skeleton);
        if let Some(h) = hc {
            p = dt_pattern::replace_hour_cycle(&p, h);
        }
        p
    };
    let pattern = raw.replace('\u{202f}', " ");
    let items = dt_pattern::parse(&pattern);
    let hour_char = items.iter().find_map(|it| match it {
        Item::Field(c @ ('h' | 'H' | 'k' | 'K'), _) => Some(*c),
        _ => None,
    });
    let digits = if spec.numbering.is_empty() || spec.numbering == "latn" { None } else { locale_id::numbering_system_digits(&spec.numbering) };
    let (language, _) = language_and_region(&spec.locale);
    Format {
        loc,
        language,
        cal,
        ccal,
        digits,
        zone: zone_of(&spec.time_zone),
        raw_pattern: raw,
        pattern,
        items,
        generator,
        plan: OnceCell::new(),
        hour_char,
    }
}

/// Whether a pattern letter belongs in the formats of a kind of Temporal value: plain
/// values have no time zone, a year-month has no day or weekday, and a month-day no year.
fn field_allowed(kind: &str, c: char) -> bool {
    if matches!(c, 'z' | 'Z' | 'O' | 'v' | 'V' | 'X' | 'x') {
        return false;
    }
    match kind {
        "year-month" => !matches!(c, 'd' | 'D' | 'E' | 'c' | 'e' | 'F' | 'g'),
        "month-day" => !matches!(c, 'y' | 'Y' | 'u' | 'U' | 'r' | 'G'),
        _ => true,
    }
}

/// A style pattern cut down to the fields a kind of Temporal value has (see
/// `field_allowed`), regenerated from the remaining skeleton when anything was dropped.
fn restrict_pattern(generator: &Generator, pattern: &str, kind: &str, hc: Option<char>) -> String {
    let skeleton = dt_pattern::skeleton_of(pattern);
    let kept: String = skeleton.chars().filter(|c| field_allowed(kind, *c)).collect();
    if kept == skeleton {
        return pattern.to_string();
    }
    let kept: String = kept.chars().filter(|c| !matches!(c, 'a' | 'b' | 'B')).collect();
    let mut p = generator.best_pattern(&kept);
    if let Some(h) = hc {
        p = dt_pattern::replace_hour_cycle(&p, h);
    }
    p
}

/// The pattern of a date and/or time style (with the hour cycle applied).
fn style_pattern(loc: &DtLocale, generator: &Generator, ccal: &str, spec: &Spec, hc: Option<char>) -> String {
    let date = spec.date_style.as_deref().and_then(|s| loc.get(ccal, &format!("df:{s}")));
    let mut time = spec.time_style.as_deref().and_then(|s| loc.get(ccal, &format!("tf:{s}"))).map(str::to_string);
    if let (Some(t), Some(h)) = (&time, hc) {
        let default = default_hour_letter(&spec.locale);
        let has = |c: char| t.contains(c);
        let current = ['h', 'H', 'k', 'K'].into_iter().find(|c| has(*c)).unwrap_or(default);
        if current != h {
            // V8: regenerate the pattern from the style's skeleton with the requested hour.
            let skeleton = dt_pattern::replace_hour_cycle(&dt_pattern::skeleton_of(t), h);
            let skeleton: String = skeleton.chars().filter(|c| !matches!(c, 'a' | 'b' | 'B' | ' ')).collect();
            time = Some(dt_pattern::replace_hour_cycle(&generator.best_pattern(&skeleton), h));
        }
    }
    match (date, time) {
        (Some(d), Some(t)) => {
            let style = spec.date_style.as_deref().unwrap_or("short");
            let glue = loc.get("gregorian", &format!("dta:{style}")).or_else(|| loc.get(ccal, &format!("dt:{style}"))).unwrap_or("{1} {0}");
            glue.replace("{0}", &t).replace("{1}", d)
        }
        (Some(d), None) => d.to_string(),
        (None, Some(t)) => t,
        (None, None) => String::new(),
    }
}

/// The local calendar fields of a time value in a format's zone and calendar.
#[derive(Clone, Copy, Debug)]
struct Local {
    iso: IsoDate,
    /// Milliseconds since local midnight.
    ms_of_day: i64,
    info: crate::temporal::calendar::DateInfo,
    /// 0 = Sunday.
    weekday: u8,
    offset_ms: i64,
    epoch_ms: f64,
    dst: bool,
}

impl Local {
    fn hour(&self) -> i64 {
        self.ms_of_day / 3_600_000
    }
    fn minute(&self) -> i64 {
        self.ms_of_day / 60_000 % 60
    }
    fn second(&self) -> i64 {
        self.ms_of_day / 1000 % 60
    }
    fn milli(&self) -> i64 {
        self.ms_of_day % 1000
    }
}

const STEMS: [&str; 10] = ["jia", "yi", "bing", "ding", "wu", "ji", "geng", "xin", "ren", "gui"];
const BRANCHES: [&str; 12] = ["zi", "chou", "yin", "mao", "chen", "si", "wu", "wei", "shen", "you", "xu", "hai"];

fn pad(n: i64, width: usize) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    for _ in s.len()..width {
        out.push('0');
    }
    out.push_str(&s);
    out
}

impl Format {
    /// The local fields of a time value (epoch milliseconds, already time-clipped).
    fn local(&self, epoch_ms: f64) -> Local {
        let ms = epoch_ms as i64;
        let (offset_ms, dst) = match &self.zone {
            Zone::Offset(m) => (m * 60_000, false),
            Zone::Named { zone, .. } => {
                let ns = i128::from(ms) * 1_000_000;
                (zone.offset_ns(ns) / 1_000_000, zone.is_dst(ns))
            }
        };
        let local = ms + offset_ms;
        let days = local.div_euclid(86_400_000);
        let iso = iso::date_from_epoch_days(days);
        Local {
            iso,
            ms_of_day: local.rem_euclid(86_400_000),
            info: self.cal.info(iso),
            weekday: (days + 4).rem_euclid(7) as u8,
            offset_ms,
            epoch_ms,
            dst,
        }
    }

    fn digits(&self, s: &str) -> String {
        match self.digits {
            None => s.to_string(),
            Some(d) => s.chars().map(|c| if c.is_ascii_digit() { d[(c as u8 - b'0') as usize] } else { c }).collect(),
        }
    }

    fn num(&self, n: i64, width: u8) -> String {
        self.digits(&pad(n, width as usize))
    }

    /// The text of one name list entry (`m:f:w` index 2).
    fn name(&self, key: &str, index: usize) -> Option<&'static str> {
        let list = self.loc.list(self.ccal, key)?;
        list.get(index).copied().filter(|s| !s.is_empty())
    }

    fn width_key(n: u8) -> &'static str {
        match n {
            4 => "w",
            5 => "n",
            6 => "s",
            _ => "a",
        }
    }

    /// The era name of a date.
    fn era_name(&self, l: &Local, n: u8) -> String {
        let w = match n {
            4 => "n",
            5 => "r",
            _ => "a",
        };
        let (code, _) = l.info.era.unwrap_or(if l.iso.year >= 1 { ("ce", 0) } else { ("bce", 0) });
        let mut cal = self.ccal;
        let index: u32 = match (self.cal, code) {
            (Cal::Japanese, "meiji") => 232,
            (Cal::Japanese, "taisho") => 233,
            (Cal::Japanese, "showa") => 234,
            (Cal::Japanese, "heisei") => 235,
            (Cal::Japanese, "reiwa") => 236,
            (_, "bce") => {
                cal = "gregorian";
                0
            }
            (_, "ce") => {
                cal = "gregorian";
                1
            }
            (Cal::Roc, "broc") => 0,
            (Cal::Roc, _) => 1,
            (Cal::Coptic, _) => 1,
            (Cal::Ethiopic, "am") => 1,
            (_, "bh") => 1,
            _ => 0,
        };
        let key = format!("e:{w}");
        let found = self.loc.named(cal, &key, &index.to_string()).or_else(|| self.loc.named(cal, "e:a", &index.to_string()));
        found.map(str::to_string).unwrap_or_default()
    }

    /// The year shown by `y`: the era year in calendars with eras, else the year.
    fn display_year(&self, l: &Local) -> i64 {
        match (self.cal, l.info.era) {
            (Cal::Chinese | Cal::Dangi, _) => (l.info.year - 4).rem_euclid(60) + 1,
            (_, Some((_, y))) => y,
            (Cal::Iso, _) => {
                if l.info.year >= 1 {
                    l.info.year
                } else {
                    1 - l.info.year
                }
            }
            (_, None) => l.info.year,
        }
    }

    fn cyclic_name(&self, l: &Local, n: u8) -> String {
        let idx = (l.info.year - 4).rem_euclid(60) as usize;
        let w = match n {
            4 => "w",
            5 => "n",
            _ => "a",
        };
        if let Some(name) = self.name(&format!("cy:{w}"), idx) {
            return name.to_string();
        }
        format!("{}-{}", STEMS[idx % 10], BRANCHES[idx % 12])
    }

    fn month_text(&self, l: &Local, c: char, n: u8) -> String {
        let code = l.info.code;
        let ctx = if c == 'L' { "s" } else { "f" };
        let other = if c == 'L' { "f" } else { "s" };
        let lunisolar = matches!(self.cal, Cal::Chinese | Cal::Dangi);
        if n <= 2 {
            let value = if lunisolar { i64::from(code.num) } else { i64::from(l.info.month) };
            let s = self.num(value, n);
            if lunisolar
                && code.leap
                && let Some(p) = self.loc.get(self.ccal, "mp:num")
            {
                return p.replace("{0}", &s);
            }
            return s;
        }
        let w = Self::width_key(n);
        let hebrew = self.cal == Cal::Hebrew;
        let index = if hebrew {
            match (code.num, code.leap) {
                (5, true) => 5,
                (m, _) if m <= 5 => m as usize - 1,
                (m, _) => m as usize,
            }
        } else if lunisolar {
            code.num as usize - 1
        } else {
            l.info.month as usize - 1
        };
        if hebrew
            && code.num == 6
            && !code.leap
            && l.info.months_in_year == 13
            && let Some(v) = self.loc.get(self.ccal, &format!("ml:{ctx}:{w}")).or_else(|| self.loc.get(self.ccal, &format!("ml:{other}:{w}")))
        {
            return v.to_string();
        }
        let name = self
            .name(&format!("m:{ctx}:{w}"), index)
            .or_else(|| self.name(&format!("m:{other}:{w}"), index))
            .or_else(|| self.name(&format!("m:{ctx}:a"), index))
            .map(str::to_string)
            .unwrap_or_else(|| self.num(i64::from(l.info.month), 1));
        if lunisolar
            && code.leap
            && let Some(p) = self.loc.get(self.ccal, &format!("mp:{ctx}:{w}")).or_else(|| self.loc.get(self.ccal, &format!("mp:{other}:{w}")))
        {
            return p.replace("{0}", &name);
        }
        name
    }

    fn weekday_text(&self, l: &Local, c: char, n: u8) -> String {
        if (c == 'e' || c == 'c') && n <= 2 {
            return self.num(i64::from(l.weekday) + 1, n);
        }
        let ctx = if c == 'c' { "s" } else { "f" };
        let other = if c == 'c' { "f" } else { "s" };
        let w = if n <= 3 { "a" } else { Self::width_key(n) };
        let idx = l.weekday as usize;
        self.name(&format!("d:{ctx}:{w}"), idx)
            .or_else(|| self.name(&format!("d:{other}:{w}"), idx))
            .or_else(|| self.name(&format!("d:{ctx}:a"), idx))
            .unwrap_or("")
            .to_string()
    }

    fn period_name(&self, key: &str, n: u8) -> Option<&'static str> {
        let w = match n {
            4 => "w",
            5 => "n",
            _ => "a",
        };
        self.loc.named(self.ccal, &format!("p:f:{w}"), key).or_else(|| self.loc.named(self.ccal, &format!("p:s:{w}"), key))
    }

    fn day_period_text(&self, l: &Local, c: char, n: u8) -> String {
        let am_pm = if l.hour() < 12 { "am" } else { "pm" };
        let shows = |f: char| self.items.iter().any(|it| matches!(it, Item::Field(x, _) if *x == f));
        let exact_noon = l.hour() == 12 && (!shows('m') || l.minute() == 0) && (!shows('s') || l.second() == 0);
        let key: Option<&'static str> = match c {
            'b' => {
                if exact_noon {
                    Some("noon")
                } else {
                    None
                }
            }
            'B' => dt_data::day_period_of(&self.language, (l.hour() * 60 + l.minute()) as u16, exact_noon),
            _ => None,
        };
        if let Some(k) = key
            && let Some(v) = self.period_name(k, n)
        {
            return v.to_string();
        }
        self.period_name(am_pm, n).or_else(|| self.period_name(am_pm, 1)).unwrap_or(if am_pm == "am" { "AM" } else { "PM" }).to_string()
    }

    fn hour_text(&self, l: &Local, c: char, n: u8) -> String {
        let h = l.hour();
        let v = match c {
            'h' => {
                if h % 12 == 0 {
                    12
                } else {
                    h % 12
                }
            }
            'K' => h % 12,
            'k' => {
                if h == 0 {
                    24
                } else {
                    h
                }
            }
            _ => h,
        };
        self.num(v, n)
    }

    fn fraction_text(&self, l: &Local, n: u8) -> String {
        let mut s = format!("{:03}", l.milli());
        while s.len() < n as usize {
            s.push('0');
        }
        s.truncate(n as usize);
        self.digits(&s)
    }

    // ---- Time zone names ------------------------------------------------------------------

    /// `GMT-8` / `GMT+5:30` (short) or `GMT-08:00` (long).
    fn gmt(&self, offset_ms: i64, long: bool) -> String {
        let gmt0 = self.loc.zone("z:gmt0").unwrap_or("GMT");
        if offset_ms == 0 {
            return gmt0.to_string();
        }
        let total = offset_ms / 1000;
        let neg = total < 0;
        let (h, m, s) = (total.abs() / 3600, total.abs() / 60 % 60, total.abs() % 60);
        let hour_fmt = self.loc.zone("z:hour").unwrap_or("+HH:mm;-HH:mm");
        let (pos, negp) = hour_fmt.split_once(';').unwrap_or((hour_fmt, "-HH:mm"));
        let pat = if neg { negp } else { pos };
        let mut out = String::new();
        let chars: Vec<char> = pat.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let mut run = 1;
            while i + run < chars.len() && chars[i + run] == c {
                run += 1;
            }
            match c {
                'H' => {
                    let w = if long { run } else { 1 };
                    out.push_str(&self.num(h, w as u8));
                }
                'm' => {
                    if long || m != 0 || s != 0 {
                        out.push_str(&self.num(m, 2));
                        if s != 0 {
                            out.push(':');
                            out.push_str(&self.num(s, 2));
                        }
                    } else {
                        // Drop the minutes and the separator before them.
                        while out.ends_with(|ch: char| !ch.is_alphanumeric() && ch != '+' && ch != '-' && ch != '\u{2212}') {
                            out.pop();
                        }
                    }
                }
                _ => {
                    for _ in 0..run {
                        out.push(c);
                    }
                }
            }
            i += run;
        }
        let gmt = self.loc.zone("z:gmt").unwrap_or("GMT{0}");
        gmt.replace("{0}", &out)
    }

    fn utc_stamp(epoch_ms: f64) -> String {
        let ms = epoch_ms as i64;
        let days = ms.div_euclid(86_400_000);
        let d = iso::date_from_epoch_days(days);
        let mins = ms.rem_euclid(86_400_000) / 60_000;
        format!("{:04}-{:02}-{:02} {:02}:{:02}", d.year.clamp(0, 9999), d.month, d.day, mins / 60, mins % 60)
    }

    /// The six names (`lg ls ld sg ss sd`) of a zone at an instant: its own, else its
    /// metazone's.
    fn zone_names(&self, l: &Local) -> Option<([&'static str; 6], bool)> {
        let Zone::Named { cldr, .. } = &self.zone else { return None };
        let cldr = (*cldr)?;
        let own = self.loc.zone(&format!("zn:{cldr}"));
        let meta = dt_data::metazone_at(cldr, &Self::utc_stamp(l.epoch_ms)).and_then(|mz| self.loc.zone(&format!("mz:{mz}")));
        let split = |v: Option<&'static str>| -> [&'static str; 6] {
            let mut out = [""; 6];
            if let Some(v) = v {
                for (i, s) in v.split('|').enumerate().take(6) {
                    out[i] = s;
                }
            }
            out
        };
        let (o, m) = (split(own), split(meta));
        let mut names = [""; 6];
        for i in 0..6 {
            names[i] = if !o[i].is_empty() { o[i] } else { m[i] };
        }
        Some((names, own.is_some() || meta.is_some()))
    }

    /// Whether a named zone observes daylight saving time within half a year of `l`.
    fn uses_dst_near(&self, l: &Local) -> bool {
        let Zone::Named { zone, .. } = &self.zone else { return false };
        let ns = i128::from(l.epoch_ms as i64) * 1_000_000;
        let half = 184 * 86_400 * 1_000_000_000i128;
        l.dst || zone.is_dst(ns - half) || zone.is_dst(ns + half)
    }

    fn generic_location(&self) -> Option<String> {
        let Zone::Named { cldr, .. } = &self.zone else { return None };
        let city = self.loc.zone(&format!("ec:{}", (*cldr)?))?;
        Some(self.loc.zone("z:region").unwrap_or("{0} Time").replace("{0}", city))
    }

    fn zone_text(&self, l: &Local, c: char, n: u8) -> String {
        if let Zone::Offset(_) = self.zone {
            return match c {
                'z' | 'O' | 'v' | 'V' => self.gmt(l.offset_ms, n >= 4 || c == 'V'),
                _ => self.iso_offset(l.offset_ms, c, n),
            };
        }
        match c {
            'z' => {
                let long = n >= 4;
                if let Some((names, _)) = self.zone_names(l) {
                    let i = match (long, l.dst) {
                        (true, false) => 1,
                        (true, true) => 2,
                        (false, false) => 4,
                        (false, true) => 5,
                    };
                    if !names[i].is_empty() {
                        return names[i].to_string();
                    }
                }
                self.gmt(l.offset_ms, long)
            }
            'v' => {
                let long = n >= 4;
                if let Some((names, _)) = self.zone_names(l) {
                    let (g, s) = if long { (0, 1) } else { (3, 4) };
                    if !self.uses_dst_near(l) && !names[s].is_empty() {
                        return names[s].to_string();
                    }
                    if !names[g].is_empty() {
                        return names[g].to_string();
                    }
                }
                self.generic_location().unwrap_or_else(|| self.gmt(l.offset_ms, long))
            }
            'V' => match n {
                1 => "unk".to_string(),
                2 => match &self.zone {
                    Zone::Named { id, .. } => id.clone(),
                    _ => self.gmt(l.offset_ms, true),
                },
                3 => self.generic_location().unwrap_or_else(|| self.gmt(l.offset_ms, true)),
                _ => self.generic_location().unwrap_or_else(|| self.gmt(l.offset_ms, true)),
            },
            'O' => self.gmt(l.offset_ms, n >= 4),
            _ => self.iso_offset(l.offset_ms, c, n),
        }
    }

    /// `Z`, `X` and `x` offsets (`-0800`, `-08:00`, `Z`).
    fn iso_offset(&self, offset_ms: i64, c: char, n: u8) -> String {
        let total = offset_ms / 60_000;
        if total == 0 && c == 'X' {
            return "Z".into();
        }
        if c == 'Z' && n == 4 {
            return self.gmt(offset_ms, true);
        }
        let sign = if total < 0 { '-' } else { '+' };
        let (h, m) = (total.abs() / 60, total.abs() % 60);
        let colon = matches!((c, n), ('Z', 5) | ('X' | 'x', 3) | ('X' | 'x', 5));
        let short = matches!((c, n), ('X' | 'x', 1));
        let mut s = format!("{sign}{h:02}");
        if !(short && m == 0) {
            if colon {
                s.push(':');
            }
            s.push_str(&format!("{m:02}"));
        }
        s
    }

    // ---- Formatting ------------------------------------------------------------------------

    fn field(&self, l: &Local, c: char, n: u8) -> (&'static str, String) {
        match c {
            'G' => ("era", self.era_name(l, n)),
            'y' => {
                let y = self.display_year(l);
                let text = if n == 2 { self.num(y.rem_euclid(100), 2) } else { self.num(y, n) };
                ("year", text)
            }
            'Y' | 'u' => ("year", self.num(l.info.year, n)),
            'r' => ("relatedYear", self.num(l.info.year, n)),
            'U' => ("yearName", self.cyclic_name(l, n)),
            'Q' | 'q' => ("quarter", self.num(i64::from((l.info.month - 1) / 3 + 1), n)),
            'M' | 'L' | 'l' => ("month", self.month_text(l, if c == 'l' { 'L' } else { c }, n)),
            'd' => ("day", self.num(i64::from(l.info.day), n)),
            'D' => ("dayOfYear", self.num(i64::from(l.info.day_of_year), n)),
            'F' => ("day", self.num(i64::from((l.info.day - 1) / 7 + 1), n)),
            'g' => ("day", self.num(l.iso.epoch_days() + 2_440_588, n)),
            'E' | 'c' | 'e' => ("weekday", self.weekday_text(l, c, n)),
            'a' | 'b' | 'B' => ("dayPeriod", self.day_period_text(l, c, n)),
            'h' | 'H' | 'K' | 'k' => ("hour", self.hour_text(l, c, n)),
            'm' => ("minute", self.num(l.minute(), n)),
            's' => ("second", self.num(l.second(), n)),
            'S' => ("fractionalSecond", self.fraction_text(l, n)),
            'A' => ("second", self.num(l.ms_of_day, n)),
            'z' | 'Z' | 'O' | 'v' | 'V' | 'X' | 'x' => ("timeZoneName", self.zone_text(l, c, n)),
            'w' | 'W' => ("week", self.num(i64::from(l.iso.week_of_year().0), n)),
            _ => ("literal", String::new()),
        }
    }

    fn parts_of(&self, items: &[Item], l: &Local, out: &mut Vec<Part>) {
        for it in items {
            match it {
                Item::Lit(s) => push_literal(out, s),
                Item::Field(c, n) => {
                    let (kind, value) = self.field(l, *c, *n);
                    if kind == "literal" {
                        push_literal(out, &value);
                    } else if !value.is_empty() {
                        out.push(Part { kind, value });
                    }
                }
            }
        }
    }

    /// `formatToParts` of a time value (epoch milliseconds).
    pub fn format_parts(&self, epoch_ms: f64) -> Vec<Part> {
        let l = self.local(epoch_ms);
        let mut out = Vec::new();
        self.parts_of(&self.items, &l, &mut out);
        out
    }

    /// `format` of a time value.
    pub fn format(&self, epoch_ms: f64) -> String {
        self.format_parts(epoch_ms).into_iter().map(|p| p.value).collect()
    }

    /// The option values `resolvedOptions` reports for the fields of the pattern.
    pub fn resolved_fields(&self) -> Vec<(&'static str, String)> {
        let mut out: Vec<(&'static str, String)> = Vec::new();
        let mut put = |k: &'static str, v: &str| {
            if !out.iter().any(|(x, _)| *x == k) {
                out.push((k, v.to_string()));
            }
        };
        for it in &self.items {
            let Item::Field(c, n) = *it else { continue };
            match c {
                'E' | 'c' | 'e' if n >= 3 || c == 'E' => put(
                    "weekday",
                    match n {
                        4 => "long",
                        5 => "narrow",
                        _ => "short",
                    },
                ),
                'G' => put(
                    "era",
                    match n {
                        4 => "long",
                        5 => "narrow",
                        _ => "short",
                    },
                ),
                'y' | 'r' | 'U' | 'u' | 'Y' => put("year", if n == 2 && c == 'y' { "2-digit" } else { "numeric" }),
                'M' | 'L' => put(
                    "month",
                    match n {
                        1 => "numeric",
                        2 => "2-digit",
                        3 => "short",
                        4 => "long",
                        _ => "narrow",
                    },
                ),
                'd' => put("day", if n == 2 { "2-digit" } else { "numeric" }),
                'B' => put(
                    "dayPeriod",
                    match n {
                        4 => "long",
                        5 => "narrow",
                        _ => "short",
                    },
                ),
                'h' | 'H' | 'k' | 'K' => put("hour", if n == 2 { "2-digit" } else { "numeric" }),
                'm' => put("minute", if n == 2 { "2-digit" } else { "numeric" }),
                's' => put("second", if n == 2 { "2-digit" } else { "numeric" }),
                'S' => put("fractionalSecondDigits", &n.min(3).to_string()),
                'z' => put("timeZoneName", if n >= 4 { "long" } else { "short" }),
                'O' => put("timeZoneName", if n >= 4 { "longOffset" } else { "shortOffset" }),
                'v' => put("timeZoneName", if n >= 4 { "longGeneric" } else { "shortGeneric" }),
                _ => {}
            }
        }
        if let Some(h) = self.hour_char {
            out.push(("hourCycle", hour_cycle_of(h).to_string()));
        }
        out
    }

    // ---- Ranges -----------------------------------------------------------------------------

    fn plan(&self) -> &IntervalPlan {
        self.plan.get_or_init(|| {
            let g = self.generator.clone();
            let hc = self.hour_char;
            let best = move |s: &str| {
                let p = g.best_pattern(s);
                match hc {
                    Some(h) => dt_pattern::replace_hour_cycle(&p, h),
                    None => p,
                }
            };
            IntervalPlan::new(self.loc, self.ccal, &self.raw_pattern, &best)
        })
    }

    /// The largest calendar field in which two time values differ.
    fn largest_difference(a: &Local, b: &Local) -> Option<Diff> {
        let era = |l: &Local| l.info.era.map(|e| e.0);
        if era(a) != era(b) {
            return Some(Diff::Era);
        }
        if a.info.year != b.info.year {
            return Some(Diff::Year);
        }
        if a.info.month != b.info.month || a.info.code != b.info.code {
            return Some(Diff::Month);
        }
        if a.info.day != b.info.day {
            return Some(Diff::Day);
        }
        if (a.hour() < 12) != (b.hour() < 12) {
            return Some(Diff::AmPm);
        }
        if a.hour() != b.hour() {
            return Some(Diff::Hour);
        }
        if a.minute() != b.minute() {
            return Some(Diff::Minute);
        }
        if a.second() != b.second() {
            return Some(Diff::Second);
        }
        if a.milli() != b.milli() {
            return Some(Diff::Milli);
        }
        None
    }

    /// `formatRangeToParts` of two time values.
    pub fn range_parts(&self, x: f64, y: f64) -> Vec<RangePart> {
        let (a, b) = (self.local(x), self.local(y));
        let single = |me: &Self| -> Vec<RangePart> {
            me.format_parts(x).into_iter().map(|p| RangePart { kind: p.kind, value: p.value, source: "shared" }).collect()
        };
        let Some(diff) = Self::largest_difference(&a, &b) else { return single(self) };
        let fmt_x = self.format(x);
        if fmt_x == self.format(y) {
            return single(self);
        }
        let plan = self.plan();
        if let Some(ip) = plan.pattern_for(diff) {
            return self.interval_parts(ip, diff, &a, &b);
        }
        if dt_pattern::field_unit_ignored(&self.raw_pattern, diff) {
            return single(self);
        }
        // The same day with a date and a time: the date once, then the time range.
        if diff >= Diff::AmPm
            && let (Some(dp), Some(tp)) = (&plan.date_pattern, &plan.time_pattern)
        {
            let mut out: Vec<RangePart> = Vec::new();
            let glue = dt_pattern::parse(&plan.glue.replace("{0}", "\u{0}T\u{0}").replace("{1}", "\u{0}D\u{0}"));
            let _ = glue;
            let date_items = dt_pattern::parse(dp);
            let time_items = dt_pattern::parse(tp);
            let glue_text = plan.glue.clone();
            let (before, rest) = glue_text.split_once("{1}").unwrap_or(("", glue_text.as_str()));
            let _ = before;
            let mut date_parts = Vec::new();
            self.parts_of(&date_items, &a, &mut date_parts);
            let time_range = self.fallback_parts(&time_items, &a, &b);
            // `{1}, {0}`: date, separator, time range.
            let sep = rest.split("{0}").next().unwrap_or(" ");
            for p in date_parts {
                out.push(RangePart { kind: p.kind, value: p.value, source: "shared" });
            }
            push_range_literal(&mut out, &unquote(sep), "shared");
            out.extend(time_range);
            return out;
        }
        let items = match plan.fallback_for(diff) {
            Some(p) => dt_pattern::parse(p),
            None => dt_pattern::parse(&self.raw_pattern),
        };
        self.fallback_parts(&items, &a, &b)
    }

    /// Both dates formatted in full, joined by the fallback pattern (`{0} – {1}`).
    fn fallback_parts(&self, items: &[Item], a: &Local, b: &Local) -> Vec<RangePart> {
        let plan = self.plan();
        let mut out: Vec<RangePart> = Vec::new();
        let fb = plan.fallback.clone();
        let mut rest = fb.as_str();
        while !rest.is_empty() {
            let next = [rest.find("{0}"), rest.find("{1}")].into_iter().flatten().min();
            match next {
                Some(i) => {
                    if i > 0 {
                        push_range_literal(&mut out, &rest[..i], "shared");
                    }
                    let (l, source) = if &rest[i..i + 3] == "{0}" { (a, "startRange") } else { (b, "endRange") };
                    let mut parts = Vec::new();
                    self.parts_of(items, l, &mut parts);
                    for p in parts {
                        out.push(RangePart { kind: p.kind, value: p.value, source });
                    }
                    rest = &rest[i + 3..];
                }
                None => {
                    push_range_literal(&mut out, rest, "shared");
                    break;
                }
            }
        }
        out
    }

    /// An interval pattern: the first part with the start date, the second with the end;
    /// fields coarser than the differing one (and the literals around them) are shared.
    fn interval_parts(&self, ip: &IntervalPattern, _diff: Diff, a: &Local, b: &Local) -> Vec<RangePart> {
        let mut out: Vec<RangePart> = Vec::new();
        let halves = [dt_pattern::parse(&ip.first), dt_pattern::parse(&ip.second)];
        // ICU: a field is part of a date's own span when the pattern repeats it in both
        // halves; the span runs from the first such field to the last, literals included.
        let levels = |items: &[Item]| -> Vec<u8> {
            items.iter().filter_map(|it| if let Item::Field(c, _) = it { Some(field_level(*c)) } else { None }).collect()
        };
        let in_first = levels(&halves[0]);
        let in_second = levels(&halves[1]);
        for (h, l, source) in [(0usize, a, "startRange"), (1, b, "endRange")] {
            let items = &halves[h];
            let other = if h == 0 { &in_second } else { &in_first };
            let variable = |it: &Item| matches!(it, Item::Field(c, _) if other.contains(&field_level(*c)));
            let first = items.iter().position(variable);
            let last = items.iter().rposition(variable);
            for (i, it) in items.iter().enumerate() {
                let inside = matches!((first, last), (Some(f), Some(e)) if i >= f && i <= e);
                let src = if inside { source } else { "shared" };
                match it {
                    Item::Lit(s) => push_range_literal(&mut out, s, src),
                    Item::Field(c, n) => {
                        let (kind, value) = self.field(l, *c, *n);
                        if !value.is_empty() {
                            out.push(RangePart { kind, value, source: src });
                        }
                    }
                }
            }
        }
        out
    }
}

fn unquote(s: &str) -> String {
    let mut out = String::new();
    for it in dt_pattern::parse(s) {
        if let Item::Lit(t) = it {
            out.push_str(&t);
        }
    }
    out
}

fn field_level(c: char) -> u8 {
    match c {
        'G' => 0,
        'y' | 'Y' | 'u' | 'U' | 'r' => 10,
        'Q' | 'q' | 'M' | 'L' | 'l' => 20,
        'w' | 'W' | 'd' | 'D' | 'E' | 'c' | 'e' | 'F' | 'g' => 30,
        'a' | 'b' | 'B' => 40,
        'h' | 'H' | 'k' | 'K' => 50,
        'm' => 60,
        's' => 70,
        'S' | 'A' => 80,
        // Zone names belong to the time of each end.
        _ => 0,
    }
}

fn push_literal(out: &mut Vec<Part>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == "literal"
    {
        last.value.push_str(s);
        return;
    }
    out.push(Part { kind: "literal", value: s.to_string() });
}

fn push_range_literal(out: &mut Vec<RangePart>, s: &str, source: &'static str) {
    if s.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.kind == "literal"
        && last.source == source
    {
        last.value.push_str(s);
        return;
    }
    out.push(RangePart { kind: "literal", value: s.to_string(), source });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(locale: &str, fields: &[(&str, &str)]) -> Spec {
        Spec {
            locale: locale.into(),
            calendar: "gregory".into(),
            numbering: "latn".into(),
            time_zone: "UTC".into(),
            hour_cycle: None,
            date_style: None,
            time_style: None,
            fields: fields.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
            restrict: None,
        }
    }

    // 2019-01-03T10:00:00Z
    const T: f64 = 1_546_509_600_000.0;

    #[test]
    fn formats_like_icu() {
        let f = compile(&spec("en", &[("year", "numeric"), ("month", "numeric"), ("day", "numeric")]));
        assert_eq!(f.format(T), "1/3/2019");
        let f = compile(&spec("en", &[("year", "numeric"), ("month", "long"), ("day", "numeric"), ("weekday", "long")]));
        assert_eq!(f.format(T), "Thursday, January 3, 2019");
        let mut s = spec("en", &[("hour", "numeric"), ("minute", "numeric")]);
        s.hour_cycle = Some("h12".into());
        assert_eq!(compile(&s).format(T), "10:00 AM");
        let mut s = spec("de", &[("hour", "numeric"), ("minute", "numeric")]);
        s.hour_cycle = Some("h23".into());
        assert_eq!(compile(&s).format(T), "10:00");
        let f = compile(&spec("en", &[("minute", "numeric"), ("second", "numeric"), ("fractionalSecondDigits", "2")]));
        assert_eq!(f.format(T + 2.0 * 60_000.0 + 3_230.0), "02:03.23");
    }

    #[test]
    fn ranges_have_sources() {
        let f = compile(&spec("en", &[("year", "numeric"), ("month", "short"), ("day", "numeric")]));
        let parts = f.range_parts(T, T + 2.0 * 86_400_000.0);
        let text: String = parts.iter().map(|p| p.value.as_str()).collect();
        assert_eq!(text, "Jan 3\u{2009}–\u{2009}5, 2019");
        assert_eq!(parts[0].source, "shared");
        assert_eq!((parts[2].value.as_str(), parts[2].source), ("3", "startRange"));
        let same = f.range_parts(T, T + 3_600_000.0);
        assert!(same.iter().all(|p| p.source == "shared"));
    }
}
