//! Date-time patterns and skeletons (UTS #35 Part 4, "Dates"), and the best-pattern search
//! of a date-time pattern generator.
//!
//! A *pattern* is what a formatter prints (`MMM d, y`); a *skeleton* only lists the fields
//! that should appear and how wide they are (`yMMMd`). `Intl.DateTimeFormat` turns its
//! options into a skeleton and asks the locale's [`Generator`] for the pattern that fits it
//! best, the way ICU's `DateTimePatternGenerator` does:
//!
//! 1. every candidate (the locale's available formats, its date and time style patterns and
//!    one pattern per single field) gets a distance to the skeleton: a field that is missing
//!    costs much, a field that is extra costs more, and a field of the wrong kind (numeric
//!    month versus month name) costs more than one of the wrong width;
//! 2. the nearest candidate's fields are widened or narrowed to the requested widths;
//! 3. when no candidate has every field, the date part and the time part are matched apart
//!    (with the append items for fields still missing) and joined with the locale's
//!    date-time glue pattern.
//!
//! The interval half of the module picks the locale's interval pattern for a skeleton
//! (`MMM d – d, y`), the way ICU's `DateIntervalFormat` does.

use super::dt_data::DtLocale;

/// One element of a pattern: a field (letter and width) or literal text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Field(char, u8),
    Lit(String),
}

/// Parses a pattern into fields and literals (`'...'` quotes literal text, `''` is a quote).
pub fn parse(p: &str) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut lit = String::new();
    let chars: Vec<char> = p.chars().collect();
    let mut i = 0;
    let flush = |lit: &mut String, out: &mut Vec<Item>| {
        if !lit.is_empty() {
            out.push(Item::Lit(std::mem::take(lit)));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                lit.push('\'');
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        lit.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                lit.push(chars[i]);
                i += 1;
            }
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            flush(&mut lit, &mut out);
            let mut n = 1u8;
            while i + (n as usize) < chars.len() && chars[i + n as usize] == c && n < u8::MAX {
                n += 1;
            }
            out.push(Item::Field(c, n));
            i += n as usize;
            continue;
        }
        lit.push(c);
        i += 1;
    }
    flush(&mut lit, &mut out);
    out
}

/// Writes items back as a pattern, quoting literal letters and quotes.
pub fn render(items: &[Item]) -> String {
    let mut s = String::new();
    for it in items {
        match it {
            Item::Field(c, n) => {
                for _ in 0..*n {
                    s.push(*c);
                }
            }
            Item::Lit(t) => {
                if t.chars().any(|c| c.is_ascii_alphabetic() || c == '\'') {
                    s.push('\'');
                    for c in t.chars() {
                        if c == '\'' {
                            s.push_str("''");
                        } else {
                            s.push(c);
                        }
                    }
                    s.push('\'');
                } else {
                    s.push_str(t);
                }
            }
        }
    }
    s
}

// ---- Field table -------------------------------------------------------------------------

pub const ERA: usize = 0;
pub const YEAR: usize = 1;
pub const QUARTER: usize = 2;
pub const MONTH: usize = 3;
pub const WEEK_OF_YEAR: usize = 4;
pub const WEEK_OF_MONTH: usize = 5;
pub const WEEKDAY: usize = 6;
pub const DAY_OF_YEAR: usize = 7;
pub const DAY_OF_WEEK_IN_MONTH: usize = 8;
pub const DAY: usize = 9;
pub const DAY_PERIOD: usize = 10;
pub const HOUR: usize = 11;
pub const MINUTE: usize = 12;
pub const SECOND: usize = 13;
pub const FRACTION: usize = 14;
pub const ZONE: usize = 15;
const FIELDS: usize = 16;
const DATE_MASK: u32 = (1 << 10) - 1;
const TIME_MASK: u32 = ((1 << FIELDS) - 1) & !DATE_MASK;

const NUMERIC: i32 = 0x100;
const NARROW: i32 = -0x101;
const SHORTER: i32 = -0x102;
const SHORT: i32 = -0x103;
const LONG: i32 = -0x104;
const DELTA: i32 = 0x10;

/// A row of ICU's field table: the letter, its field, its kind (numeric or a text width)
/// and the widths it covers (`max` 0 means any width from `min` on).
struct Row {
    ch: char,
    field: usize,
    kind: i32,
    min: u8,
    max: u8,
}

const fn r(ch: char, field: usize, kind: i32, min: u8, max: u8) -> Row {
    Row { ch, field, kind, min, max }
}

static ROWS: &[Row] = &[
    r('G', ERA, SHORT, 1, 3),
    r('G', ERA, LONG, 4, 4),
    r('G', ERA, NARROW, 5, 0),
    r('y', YEAR, NUMERIC, 1, 20),
    r('Y', YEAR, NUMERIC + DELTA, 1, 20),
    r('u', YEAR, NUMERIC + 2 * DELTA, 1, 20),
    r('r', YEAR, NUMERIC + 3 * DELTA, 1, 20),
    r('U', YEAR, SHORT, 1, 3),
    r('U', YEAR, LONG, 4, 4),
    r('U', YEAR, NARROW, 5, 0),
    r('Q', QUARTER, NUMERIC, 1, 2),
    r('Q', QUARTER, SHORT, 3, 3),
    r('Q', QUARTER, LONG, 4, 4),
    r('Q', QUARTER, NARROW, 5, 0),
    r('q', QUARTER, NUMERIC + DELTA, 1, 2),
    r('q', QUARTER, SHORT - DELTA, 3, 3),
    r('q', QUARTER, LONG - DELTA, 4, 4),
    r('q', QUARTER, NARROW - DELTA, 5, 0),
    r('M', MONTH, NUMERIC, 1, 2),
    r('M', MONTH, SHORT, 3, 3),
    r('M', MONTH, LONG, 4, 4),
    r('M', MONTH, NARROW, 5, 0),
    r('L', MONTH, NUMERIC + DELTA, 1, 2),
    r('L', MONTH, SHORT - DELTA, 3, 3),
    r('L', MONTH, LONG - DELTA, 4, 4),
    r('L', MONTH, NARROW - DELTA, 5, 0),
    r('l', MONTH, NUMERIC + DELTA, 1, 1),
    r('w', WEEK_OF_YEAR, NUMERIC, 1, 2),
    r('W', WEEK_OF_MONTH, NUMERIC, 1, 0),
    r('E', WEEKDAY, SHORT, 1, 3),
    r('E', WEEKDAY, LONG, 4, 4),
    r('E', WEEKDAY, NARROW, 5, 5),
    r('E', WEEKDAY, SHORTER, 6, 0),
    r('c', WEEKDAY, NUMERIC + 2 * DELTA, 1, 2),
    r('c', WEEKDAY, SHORT - 2 * DELTA, 3, 3),
    r('c', WEEKDAY, LONG - 2 * DELTA, 4, 4),
    r('c', WEEKDAY, NARROW - 2 * DELTA, 5, 5),
    r('c', WEEKDAY, SHORTER - 2 * DELTA, 6, 0),
    r('e', WEEKDAY, NUMERIC + DELTA, 1, 2),
    r('e', WEEKDAY, SHORT - DELTA, 3, 3),
    r('e', WEEKDAY, LONG - DELTA, 4, 4),
    r('e', WEEKDAY, NARROW - DELTA, 5, 5),
    r('e', WEEKDAY, SHORTER - DELTA, 6, 0),
    r('d', DAY, NUMERIC, 1, 2),
    r('g', DAY, NUMERIC + DELTA, 1, 20),
    r('D', DAY_OF_YEAR, NUMERIC, 1, 3),
    r('F', DAY_OF_WEEK_IN_MONTH, NUMERIC, 1, 0),
    r('a', DAY_PERIOD, SHORT, 1, 3),
    r('a', DAY_PERIOD, LONG, 4, 4),
    r('a', DAY_PERIOD, NARROW, 5, 0),
    r('b', DAY_PERIOD, SHORT - DELTA, 1, 3),
    r('b', DAY_PERIOD, LONG - DELTA, 4, 4),
    r('b', DAY_PERIOD, NARROW - DELTA, 5, 0),
    r('B', DAY_PERIOD, SHORT - 3 * DELTA, 1, 3),
    r('B', DAY_PERIOD, LONG - 3 * DELTA, 4, 4),
    r('B', DAY_PERIOD, NARROW - 3 * DELTA, 5, 0),
    r('H', HOUR, NUMERIC + 10 * DELTA, 1, 2),
    r('k', HOUR, NUMERIC + 11 * DELTA, 1, 2),
    r('h', HOUR, NUMERIC, 1, 2),
    r('K', HOUR, NUMERIC + DELTA, 1, 2),
    r('m', MINUTE, NUMERIC, 1, 2),
    r('s', SECOND, NUMERIC, 1, 2),
    r('A', SECOND, NUMERIC + DELTA, 1, 255),
    r('S', FRACTION, NUMERIC, 1, 255),
    r('v', ZONE, SHORT - 2 * DELTA, 1, 1),
    r('v', ZONE, LONG - 2 * DELTA, 4, 0),
    r('z', ZONE, SHORT, 1, 3),
    r('z', ZONE, LONG, 4, 0),
    r('Z', ZONE, NARROW - DELTA, 1, 3),
    r('Z', ZONE, LONG - DELTA, 4, 4),
    r('Z', ZONE, SHORT - DELTA, 5, 0),
    r('O', ZONE, SHORT - DELTA, 1, 1),
    r('O', ZONE, LONG - DELTA, 4, 0),
    r('V', ZONE, SHORT - DELTA, 1, 1),
    r('V', ZONE, LONG - DELTA, 2, 2),
    r('V', ZONE, LONG - 1 - DELTA, 3, 3),
    r('V', ZONE, LONG - 2 - DELTA, 4, 0),
    r('X', ZONE, NARROW - DELTA, 1, 1),
    r('X', ZONE, SHORT - DELTA, 2, 2),
    r('X', ZONE, LONG - DELTA, 4, 0),
    r('x', ZONE, NARROW - DELTA, 1, 1),
    r('x', ZONE, SHORT - DELTA, 2, 2),
    r('x', ZONE, LONG - DELTA, 4, 0),
];

fn row_of(c: char, len: u8) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.ch == c && len >= r.min && (r.max == 0 || len <= r.max)).or_else(|| ROWS.iter().find(|r| r.ch == c))
}

/// The field of a pattern letter, if it is one.
pub fn field_of(c: char) -> Option<usize> {
    ROWS.iter().find(|r| r.ch == c).map(|r| r.field)
}

// ---- Skeletons ---------------------------------------------------------------------------

/// A skeleton as the generator compares it: for each field the letter and width that were
/// asked for, the canonical letter and minimum width (`base`), and the kind code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skeleton {
    pub orig: [(char, u8); FIELDS],
    pub base: [(char, u8); FIELDS],
    pub kind: [i32; FIELDS],
}

const NONE: (char, u8) = ('\0', 0);

impl Skeleton {
    /// The skeleton of a skeleton string or of a pattern (literals are ignored).
    pub fn new(s: &str) -> Skeleton {
        let mut sk = Skeleton { orig: [NONE; FIELDS], base: [NONE; FIELDS], kind: [0; FIELDS] };
        for it in parse(s) {
            let Item::Field(c, n) = it else { continue };
            let Some(row) = row_of(c, n) else { continue };
            if sk.orig[row.field] != NONE {
                continue;
            }
            sk.orig[row.field] = (c, n);
            let canon = ROWS.iter().find(|x| x.field == row.field && x.kind == row.kind).map_or(c, |x| x.ch);
            let canon = match canon {
                // The base of every hour letter keeps the letter; month and weekday letters
                // fold onto their format letter.
                'L' | 'l' => 'M',
                'c' | 'e' => 'E',
                x => x,
            };
            sk.base[row.field] = (canon, row.min.max(1));
            sk.kind[row.field] = if row.kind > 0 { row.kind + i32::from(n) } else { row.kind };
        }
        // A 12-hour hour without a day period gets the default `a`; a 24-hour hour drops one.
        let (hc, _) = sk.orig[HOUR];
        if hc == 'h' || hc == 'K' {
            if sk.orig[DAY_PERIOD] == NONE {
                sk.orig[DAY_PERIOD] = ('a', 1);
                sk.base[DAY_PERIOD] = ('a', 1);
                sk.kind[DAY_PERIOD] = SHORT;
            }
        } else if hc != '\0' && sk.orig[DAY_PERIOD] != NONE {
            sk.orig[DAY_PERIOD] = NONE;
            sk.base[DAY_PERIOD] = NONE;
            sk.kind[DAY_PERIOD] = 0;
        }
        sk
    }

    pub fn mask(&self) -> u32 {
        (0..FIELDS).filter(|&i| self.kind[i] != 0).fold(0, |m, i| m | (1 << i))
    }

    pub fn has(&self, field: usize) -> bool {
        self.kind[field] != 0
    }

    /// The skeleton as a string, fields in canonical order.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for &(c, n) in &self.orig {
            for _ in 0..n {
                s.push(c);
            }
        }
        s
    }

    fn base_text(&self) -> String {
        let mut s = String::new();
        for &(c, n) in &self.base {
            for _ in 0..n {
                s.push(c);
            }
        }
        s
    }

    /// ICU's distance from this (requested) skeleton, restricted to `include`, to a
    /// candidate; with the masks of the fields the candidate misses and has in excess.
    fn distance(&self, other: &Skeleton, include: u32) -> (i32, u32, u32) {
        let mut d = 0;
        let (mut missing, mut extra) = (0u32, 0u32);
        for i in 0..FIELDS {
            let mine = if include & (1 << i) == 0 { 0 } else { self.kind[i] };
            let theirs = other.kind[i];
            if mine == theirs {
                continue;
            }
            if mine == 0 {
                d += 0x10000;
                extra |= 1 << i;
            } else if theirs == 0 {
                d += 0x1000;
                missing |= 1 << i;
            } else {
                d += (mine - theirs).abs();
            }
        }
        (d, missing, extra)
    }
}

// ---- The pattern generator ---------------------------------------------------------------

struct Entry {
    skel: Skeleton,
    pattern: String,
    /// Whether the skeleton came from the data (an available format), not from a pattern.
    specified: bool,
}

/// A locale's date-time pattern generator for one calendar.
pub struct Generator {
    entries: Vec<Entry>,
    /// Date-time glue patterns (`{1}, {0}`) by style: full, long, medium, short.
    glue: [String; 4],
    /// Append items by field (`{0} {1}`).
    append: [Option<&'static str>; FIELDS],
    /// The locale's preferred hour letter (`h` or `H`).
    default_hour: char,
    decimal: String,
}

const CANONICAL_ITEMS: &[char] = &['G', 'y', 'Q', 'M', 'w', 'W', 'E', 'D', 'F', 'd', 'a', 'H', 'm', 's', 'S', 'v'];
const APPEND_NAMES: [(&str, usize); 11] = [
    ("Era", ERA),
    ("Year", YEAR),
    ("Quarter", QUARTER),
    ("Month", MONTH),
    ("Week", WEEK_OF_YEAR),
    ("Day-Of-Week", WEEKDAY),
    ("Day", DAY),
    ("Hour", HOUR),
    ("Minute", MINUTE),
    ("Second", SECOND),
    ("Timezone", ZONE),
];
const FIELD_DISPLAY: [&str; FIELDS] = [
    "Era", "Year", "Quarter", "Month", "Week", "Week Of Month", "Day of the Week", "Day Of Year", "Day of the Week in Month", "Day",
    "Dayperiod", "Hour", "Minute", "Second", "Second", "Time Zone",
];

impl Generator {
    pub fn new(loc: &DtLocale, cal: &str, default_hour: char, decimal: &str) -> Generator {
        let mut g = Generator {
            entries: Vec::new(),
            glue: Default::default(),
            append: [None; FIELDS],
            default_hour,
            decimal: decimal.to_string(),
        };
        for &c in CANONICAL_ITEMS {
            g.add(&c.to_string(), &c.to_string(), false);
        }
        for style in ["full", "long", "medium", "short"] {
            if let Some(p) = loc.get(cal, &format!("df:{style}")) {
                g.add(p, p, false);
            }
        }
        for style in ["full", "long", "medium", "short"] {
            if let Some(p) = loc.get(cal, &format!("tf:{style}")) {
                // A time format's 12-hour hour fits the locale's preferred cycle only.
                g.add(p, p, false);
            }
        }
        for (skel, pat) in loc.available_formats(cal) {
            g.add(skel, pat, true);
        }
        for (i, style) in ["full", "long", "medium", "short"].iter().enumerate() {
            // ICU 72+ joins a date and a time with the locale's `atTime` patterns, which ICU
            // reads from the gregorian calendar whatever the calendar.
            g.glue[i] = loc
                .get("gregorian", &format!("dta:{style}"))
                .or_else(|| loc.get(cal, &format!("dt:{style}")))
                .unwrap_or("{1} {0}")
                .to_string();
        }
        for (name, field) in APPEND_NAMES {
            g.append[field] = loc.get(cal, &format!("ai:{name}"));
        }
        g
    }

    fn add(&mut self, skeleton: &str, pattern: &str, specified: bool) {
        let skel = Skeleton::new(skeleton);
        if skel.mask() == 0 {
            return;
        }
        // ICU keeps one pattern per skeleton (not per base skeleton): `yMd` and `yyyyMd`
        // are different entries.
        if let Some(e) = self.entries.iter_mut().find(|e| e.skel.orig == skel.orig) {
            if specified || !e.specified {
                e.skel = skel;
                e.pattern = pattern.to_string();
                e.specified = specified;
            }
            return;
        }
        self.entries.push(Entry { skel, pattern: pattern.to_string(), specified });
    }

    /// The candidate nearest to `req` over the fields in `include`.
    fn best_raw(&self, req: &Skeleton, include: u32) -> (usize, u32, u32) {
        // ICU walks its pattern map by the first letter of each base skeleton.
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|&i| self.entries[i].skel.base_text().chars().next().unwrap_or('\0'));
        let mut best = (usize::MAX, i32::MAX, 0u32, 0u32);
        for i in order {
            let (d, missing, extra) = req.distance(&self.entries[i].skel, include);
            if d < best.1 {
                best = (i, d, missing, extra);
                if d == 0 {
                    break;
                }
            }
        }
        (best.0, best.2, best.3)
    }

    /// ICU `adjustFieldTypes`: gives the fields of a found pattern the requested widths.
    fn adjust(&self, pattern: &str, req: &Skeleton, specified: Option<&Skeleton>, fix_fraction: bool) -> String {
        let mut items = Vec::new();
        for it in parse(pattern) {
            let Item::Field(c, n) = it else {
                items.push(it);
                continue;
            };
            let Some(row) = row_of(c, n) else {
                items.push(it);
                continue;
            };
            let field = row.field;
            if fix_fraction && field == SECOND {
                items.push(Item::Field(c, n));
                let (fc, fnum) = req.orig[FRACTION];
                if fc != '\0' {
                    items.push(Item::Lit(self.decimal.clone()));
                    items.push(Item::Field('S', fnum));
                }
                continue;
            }
            if req.kind[field] == 0 {
                items.push(it);
                continue;
            }
            let (mut req_char, req_len) = req.orig[field];
            let mut req_len = req_len;
            if req_char == 'E' && req_len < 3 {
                req_len = 3;
            }
            let mut adj_len = req_len;
            if matches!(field, MINUTE | SECOND) {
                adj_len = n;
            } else if let Some(spec) = specified
                && req_char != 'c'
                && req_char != 'e'
            {
                let skel_len = spec.orig[field].1;
                let pat_numeric = row.kind > 0;
                let skel_numeric = spec.kind[field] > 0;
                if skel_len == req_len || (pat_numeric && !skel_numeric) || (skel_numeric && !pat_numeric) {
                    adj_len = n;
                }
            }
            let keep_pattern_char = matches!(field, HOUR | MONTH | WEEKDAY) || (field == YEAR && req_char != 'Y');
            let mut ch = if keep_pattern_char { c } else { req_char };
            if ch == 'E' && adj_len < 3 {
                ch = 'e';
            }
            if field == HOUR {
                let def = self.default_hour;
                if req_char == def {
                    ch = def;
                } else if req_char == 'h' && def == 'K' {
                    ch = 'K';
                } else if req_char == 'H' && def == 'k' {
                    ch = 'k';
                } else if req_char == 'k' && def == 'H' {
                    ch = 'H';
                } else if req_char == 'K' && def == 'h' {
                    ch = 'h';
                }
                req_char = ch;
                let _ = req_char;
            }
            items.push(Item::Field(ch, adj_len));
        }
        render(&items)
    }

    /// The pattern for a skeleton (ICU `getBestPattern` with hour-width matching).
    pub fn best_pattern(&self, skeleton: &str) -> String {
        let req = Skeleton::new(skeleton);
        if req.mask() == 0 {
            return String::new();
        }
        let (i, missing, extra) = self.best_raw(&req, u32::MAX);
        if i != usize::MAX && missing == 0 && extra == 0 {
            let e = &self.entries[i];
            return self.adjust(&e.pattern, &req, e.specified.then_some(&e.skel), false);
        }
        let needed = req.mask();
        let date = self.best_appending(&req, needed & DATE_MASK);
        let time = self.best_appending(&req, needed & TIME_MASK);
        if date.is_empty() {
            return time;
        }
        if time.is_empty() {
            return date;
        }
        let month_len = req.base[MONTH].1;
        let style = if month_len == 4 {
            if req.has(WEEKDAY) { 0 } else { 1 }
        } else if month_len == 3 {
            2
        } else {
            3
        };
        self.glue[style].replace("{0}", &time).replace("{1}", &date)
    }

    fn best_appending(&self, req: &Skeleton, fields: u32) -> String {
        if fields == 0 {
            return String::new();
        }
        let (i, mut missing, extra) = self.best_raw(req, fields);
        if i == usize::MAX {
            return String::new();
        }
        let e = &self.entries[i];
        let spec = e.specified.then_some(&e.skel);
        let mut result = self.adjust(&e.pattern, req, spec, false);
        if missing == 0 && extra == 0 {
            return result;
        }
        let second_and_fraction = (1 << SECOND) | (1 << FRACTION);
        let mut guard = 0;
        while missing != 0 && guard < FIELDS {
            guard += 1;
            if missing & second_and_fraction == 1 << FRACTION && fields & second_and_fraction == second_and_fraction {
                result = self.adjust(&e.pattern, req, spec, true);
                missing &= !(1 << FRACTION);
                continue;
            }
            let start = missing;
            let (j, still, _) = self.best_raw(req, missing);
            if j == usize::MAX {
                break;
            }
            let ej = &self.entries[j];
            let temp = self.adjust(&ej.pattern, req, ej.specified.then_some(&ej.skel), false);
            let found = start & !still;
            if found == 0 {
                break;
            }
            let top = 31 - found.leading_zeros() as usize;
            if let Some(fmt) = self.append[top] {
                result = fmt.replace("{0}", &result).replace("{1}", &temp).replace("{2}", FIELD_DISPLAY[top]);
            }
            missing = still;
        }
        result
    }
}

/// V8's `ReplaceHourCycleInPattern`: every hour letter becomes the letter of the hour cycle
/// (`h11` K, `h12` h, `h23` H, `h24` k); a space goes in when an hour follows a day.
pub fn replace_hour_cycle(pattern: &str, hc: char) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut last = '\0';
    for ch in pattern.chars() {
        match ch {
            '\'' => {
                quoted = !quoted;
                out.push(ch);
            }
            'H' | 'h' | 'K' | 'k' if !quoted => {
                if last == 'd' {
                    out.push(' ');
                }
                out.push(hc);
            }
            _ => out.push(ch),
        }
        last = ch;
    }
    out
}

/// The skeleton of a pattern (ICU `staticGetSkeleton`): its fields in canonical order.
pub fn skeleton_of(pattern: &str) -> String {
    let mut fields: [(char, u8); FIELDS] = [NONE; FIELDS];
    for it in parse(pattern) {
        if let Item::Field(c, n) = it
            && let Some(row) = row_of(c, n)
            && fields[row.field] == NONE
        {
            fields[row.field] = (c, n);
        }
    }
    let mut s = String::new();
    for (c, n) in fields {
        for _ in 0..n {
            s.push(c);
        }
    }
    s
}

// ---- Interval patterns -------------------------------------------------------------------

/// The calendar fields an interval pattern is chosen by, from the largest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Diff {
    Era,
    Year,
    Month,
    Day,
    AmPm,
    Hour,
    Minute,
    Second,
    Milli,
}

impl Diff {
    pub fn letter(self) -> char {
        match self {
            Diff::Era => 'G',
            Diff::Year => 'y',
            Diff::Month => 'M',
            Diff::Day => 'd',
            Diff::AmPm => 'a',
            Diff::Hour => 'h',
            Diff::Minute => 'm',
            Diff::Second => 's',
            Diff::Milli => 'S',
        }
    }

    fn level(self) -> u8 {
        match self {
            Diff::Era => 0,
            Diff::Year => 10,
            Diff::Month => 20,
            Diff::Day => 30,
            Diff::AmPm => 40,
            Diff::Hour => 50,
            Diff::Minute => 60,
            Diff::Second => 70,
            Diff::Milli => 80,
        }
    }
}

fn letter_level(c: char) -> Option<u8> {
    Some(match c {
        'G' => 0,
        'y' | 'Y' | 'u' | 'U' | 'r' => 10,
        'Q' | 'q' => 15,
        'M' | 'L' | 'l' => 20,
        'w' | 'W' => 25,
        'd' | 'D' | 'E' | 'c' | 'e' | 'F' | 'g' => 30,
        'a' | 'b' | 'B' => 40,
        'h' | 'H' | 'k' | 'K' => 50,
        'm' => 60,
        's' => 70,
        'S' | 'A' => 80,
        _ => return None,
    })
}

/// ICU `isFieldUnitIgnored`: whether a pattern shows nothing at or below a field's level.
pub fn field_unit_ignored(pattern: &str, d: Diff) -> bool {
    !parse(pattern).iter().any(|it| matches!(it, Item::Field(c, _) if letter_level(*c).is_some_and(|l| l >= d.level())))
}

/// An interval pattern split where the second date starts (the first repeated field).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntervalPattern {
    pub first: String,
    pub second: String,
}

impl IntervalPattern {
    fn split(p: &str) -> IntervalPattern {
        let items = parse(p);
        let mut seen: Vec<char> = Vec::new();
        let mut cut = items.len();
        for (i, it) in items.iter().enumerate() {
            if let Item::Field(c, _) = it {
                let key = if *c == 'L' { 'M' } else { *c };
                if seen.contains(&key) {
                    cut = i;
                    break;
                }
                seen.push(key);
            }
        }
        IntervalPattern { first: render(&items[..cut]), second: render(&items[cut..]) }
    }
}

fn letter_widths(s: &str) -> [u8; 58] {
    let mut w = [0u8; 58];
    for c in s.chars() {
        if c.is_ascii_alphabetic() {
            let i = (c as u8 - b'A') as usize;
            w[i] = w[i].saturating_add(1);
        }
    }
    w
}

/// ICU `DateIntervalInfo::getBestSkeleton`: the interval skeleton nearest to `skeleton`,
/// with 0 (same), 1 (other widths), 2 (only alternate letters) or -1 (other fields).
fn best_interval_skeleton(loc: &DtLocale, cal: &str, skeleton: &str) -> Option<(String, i8)> {
    let mut input = skeleton.to_string();
    let mut replaced = false;
    if input.contains(['z', 'k', 'K', 'A', 'b']) {
        input = input.replace('z', "v").replace('k', "H").replace('K', "h").replace('A', "a").replace('b', "B");
        replaced = true;
    }
    let iw = letter_widths(&input);
    let mut best: Option<(String, i32, i8)> = None;
    for key in interval_skeletons(loc, cal) {
        let kw = letter_widths(&key);
        let mut distance = 0;
        let mut diff: i8 = 1;
        for i in 0..58 {
            let (a, b) = (iw[i], kw[i]);
            if a == b {
                continue;
            }
            if a == 0 || b == 0 {
                diff = -1;
                distance += 0x1000;
            } else if (b'A' + i as u8) == b'M' && ((a <= 2 && b > 2) || (a > 2 && b <= 2)) {
                distance += 0x100;
            } else {
                distance += (i32::from(a) - i32::from(b)).abs();
            }
        }
        if best.as_ref().is_none_or(|(_, d, _)| distance < *d) {
            best = Some((key.clone(), distance, diff));
        }
        if distance == 0 {
            best = Some((key, 0, 0));
            break;
        }
    }
    let (key, _, mut diff) = best?;
    if replaced && diff != -1 {
        diff = 2;
    }
    Some((key, diff))
}

fn interval_skeletons(loc: &DtLocale, cal: &str) -> Vec<String> {
    loc.interval_keys(cal)
}

fn interval_raw(loc: &DtLocale, cal: &str, skeleton: &str, d: Diff) -> Option<&'static str> {
    let letter = d.letter();
    let v = loc.get(cal, &format!("iv:{skeleton}"))?;
    let want: &[char] = match letter {
        'h' => &['h', 'H'],
        'a' => &['a', 'B'],
        _ => std::slice::from_ref(&letter),
    };
    v.split('|').find_map(|item| {
        let (k, p) = item.split_once('=')?;
        let kc = k.chars().next()?;
        want.contains(&kc).then_some(p)
    })
}

/// ICU `adjustFieldWidth`: widens the fields of an interval pattern to the requested widths.
fn adjust_interval_widths(input: &str, best: &str, pattern: &str, diff: i8) -> String {
    let mut p = pattern.to_string();
    if diff == 0 {
        return p;
    }
    if diff == 2 {
        if input.contains('z') {
            p = p.replace('v', "z");
        }
        if input.contains('K') {
            p = p.replace('h', "K");
        }
        if input.contains('k') {
            p = p.replace('H', "k");
        }
        if input.contains('b') {
            p = p.replace('a', "b");
        }
    }
    let iw = letter_widths(input);
    let mut bw = letter_widths(best);
    for c in ['a', 'b'] {
        let i = (c as u8 - b'A') as usize;
        if p.contains(c) && bw[i] == 0 {
            bw[i] = 1;
        }
    }
    let mut items = parse(&p);
    for it in items.iter_mut() {
        if let Item::Field(c, n) = *it {
            let sc = if c == 'L' { 'M' } else { c };
            let i = (sc as u8 - b'A') as usize;
            if i < 58 && bw[i] == n && iw[i] > bw[i] {
                *it = Item::Field(c, iw[i]);
            }
        }
    }
    render(&items)
}

/// The interval formatting plan of one resolved pattern (ICU `DateIntervalFormat`).
#[derive(Clone, Debug, Default)]
pub struct IntervalPlan {
    /// Interval patterns by the greatest differing field.
    pub patterns: Vec<(Diff, IntervalPattern)>,
    /// Fallback patterns: format both dates with the pattern and join them with the
    /// fallback (`{0} – {1}`).
    pub fallbacks: Vec<(Diff, String)>,
    pub fallback: String,
    /// The date and time halves of the pattern, when it has both.
    pub date_pattern: Option<String>,
    pub time_pattern: Option<String>,
    /// The date-time glue for a same-day fallback.
    pub glue: String,
}

/// Splits a skeleton into ICU's normalized date and time skeletons.
fn split_skeleton(skeleton: &str) -> (String, String, String, String) {
    let (mut date, mut time, mut ndate, mut ntime) = (String::new(), String::new(), String::new(), String::new());
    let (mut y, mut m, mut e, mut d, mut h_cap, mut h, mut min, mut z, mut v) = (0, 0, 0, 0, 0, 0, 0, 0, 0);
    for c in skeleton.chars() {
        match c {
            'E' => {
                date.push(c);
                e += 1;
            }
            'd' => {
                date.push(c);
                d += 1;
            }
            'M' => {
                date.push(c);
                m += 1;
            }
            'y' => {
                date.push(c);
                y += 1;
            }
            'G' | 'Y' | 'u' | 'Q' | 'q' | 'L' | 'l' | 'W' | 'w' | 'D' | 'F' | 'g' | 'e' | 'c' | 'U' | 'r' => {
                ndate.push(c);
                date.push(c);
            }
            'a' => time.push(c),
            'h' => {
                time.push(c);
                h += 1;
            }
            'H' => {
                time.push(c);
                h_cap += 1;
            }
            'm' => {
                time.push(c);
                min += 1;
            }
            'z' => {
                z += 1;
                time.push(c);
            }
            'v' => {
                v += 1;
                time.push(c);
            }
            'V' | 'Z' | 'k' | 'K' | 'j' | 's' | 'S' | 'A' | 'b' | 'B' => {
                time.push(c);
                ntime.push(c);
            }
            _ => {}
        }
    }
    for _ in 0..y {
        ndate.push('y');
    }
    if m > 0 {
        if m < 3 {
            ndate.push('M');
        } else {
            for _ in 0..m.min(5) {
                ndate.push('M');
            }
        }
    }
    if e > 0 {
        if e <= 3 {
            ndate.push('E');
        } else {
            for _ in 0..e.min(5) {
                ndate.push('E');
            }
        }
    }
    if d > 0 {
        ndate.push('d');
    }
    if h_cap > 0 {
        ntime.push('H');
    } else if h > 0 {
        ntime.push('h');
    }
    if min > 0 {
        ntime.push('m');
    }
    if z > 0 || v > 0 {
        ntime.push('v');
    }
    (date, time, ndate, ntime)
}

impl IntervalPlan {
    /// Builds the plan for a resolved pattern. `best` finds a pattern for a skeleton with
    /// the same generator that resolved the pattern.
    pub fn new(loc: &DtLocale, cal: &str, pattern: &str, best: &dyn Fn(&str) -> String) -> IntervalPlan {
        let skeleton = skeleton_of(pattern);
        let fallback = loc.get(cal, "ivf").unwrap_or("{0} – {1}").to_string();
        let glue = loc.get(cal, "dt:medium").unwrap_or("{1} {0}").to_string();
        let mut plan = IntervalPlan { fallback, glue, ..Default::default() };
        let (date_sk, time_sk, ndate, ntime) = split_skeleton(&skeleton);
        if !date_sk.is_empty() && !time_sk.is_empty() {
            plan.date_pattern = Some(best(&date_sk));
            plan.time_pattern = Some(best(&time_sk));
        }
        let found = plan.separate(loc, cal, &ndate, &ntime);
        if !found {
            if !time_sk.is_empty() && date_sk.is_empty() {
                let full = best(&format!("yMd{time_sk}"));
                for d in [Diff::Day, Diff::Month, Diff::Year] {
                    plan.fallbacks.push((d, full.clone()));
                }
                plan.fallbacks.push((Diff::Era, best(&format!("GyMd{time_sk}"))));
            }
            return plan;
        }
        if time_sk.is_empty() {
            return plan;
        }
        if date_sk.is_empty() {
            let full = best(&format!("yMd{time_sk}"));
            for d in [Diff::Day, Diff::Month, Diff::Year] {
                plan.fallbacks.push((d, full.clone()));
            }
            plan.fallbacks.push((Diff::Era, best(&format!("GyMd{time_sk}"))));
            return plan;
        }
        // Date and time: a differing date falls back; a differing time joins the date with
        // the time interval.
        let mut sk = skeleton.clone();
        for (d, letter) in [(Diff::Day, 'd'), (Diff::Month, 'M'), (Diff::Year, 'y'), (Diff::Era, 'G')] {
            if !date_sk.contains(letter) {
                sk.insert(0, letter);
                plan.fallbacks.push((d, best(&sk)));
            }
        }
        let date_pattern = best(&date_sk);
        let glue = plan.glue.clone();
        let mut joined = Vec::new();
        for d in [Diff::AmPm, Diff::Hour, Diff::Minute] {
            if let Some((_, ip)) = plan.patterns.iter().find(|(x, _)| *x == d) {
                let first = glue.replace("{0}", &ip.first).replace("{1}", &date_pattern);
                joined.push((d, IntervalPattern { first, second: ip.second.clone() }));
            }
        }
        plan.patterns = joined;
        plan
    }

    fn set(&mut self, d: Diff, p: String) {
        self.patterns.retain(|(x, _)| *x != d);
        self.patterns.push((d, IntervalPattern::split(&p)));
    }

    /// ICU `setSeparateDateTimePtn`.
    fn separate(&mut self, loc: &DtLocale, cal: &str, ndate: &str, ntime: &str) -> bool {
        let skeleton = if ntime.is_empty() { ndate } else { ntime };
        let Some((best, diff)) = best_interval_skeleton(loc, cal, skeleton) else { return false };
        if diff == -1 {
            return false;
        }
        if ntime.is_empty() {
            let mut sk = skeleton.to_string();
            let mut bs = best.clone();
            self.gen_interval(loc, cal, Diff::Day, &mut sk, &mut bs, diff, true);
            self.gen_interval(loc, cal, Diff::Month, &mut sk, &mut bs, diff, true);
            self.gen_interval(loc, cal, Diff::Year, &mut sk, &mut bs, diff, true);
            self.gen_interval(loc, cal, Diff::Era, &mut sk, &mut bs, diff, true);
        } else {
            let mut sk = skeleton.to_string();
            let mut bs = best.clone();
            self.gen_interval(loc, cal, Diff::Minute, &mut sk, &mut bs, diff, false);
            self.gen_interval(loc, cal, Diff::Hour, &mut sk, &mut bs, diff, false);
            self.gen_interval(loc, cal, Diff::AmPm, &mut sk, &mut bs, diff, false);
        }
        true
    }

    /// ICU `genIntervalPattern`.
    #[allow(clippy::too_many_arguments)]
    fn gen_interval(&mut self, loc: &DtLocale, cal: &str, d: Diff, skeleton: &mut String, best: &mut String, diff: i8, extend: bool) {
        let mut pattern = interval_raw(loc, cal, best, d);
        let mut sk = skeleton.clone();
        let mut bs = best.clone();
        let mut diff = diff;
        if pattern.is_none() {
            let single = loc_best_pattern_placeholder(best);
            if field_unit_ignored(&single, d) {
                return;
            }
            if d == Diff::AmPm {
                if let Some(p) = interval_raw(loc, cal, best, Diff::Hour) {
                    let adjusted = adjust_interval_widths(skeleton, best, p, diff);
                    self.set(d, adjusted);
                }
                return;
            }
            if extend {
                let letter = d.letter();
                let ext_sk = format!("{letter}{skeleton}");
                let mut ext_best = format!("{letter}{best}");
                pattern = interval_raw(loc, cal, &ext_best, d);
                if pattern.is_none()
                    && diff == 0
                    && let Some((tmp, tdiff)) = best_interval_skeleton(loc, cal, &ext_best)
                    && tdiff != -1
                {
                    pattern = interval_raw(loc, cal, &tmp, d);
                    ext_best = tmp;
                    diff = tdiff;
                }
                if pattern.is_some() {
                    sk = ext_sk;
                    bs = ext_best;
                    *skeleton = sk.clone();
                    *best = bs.clone();
                }
            }
        }
        if let Some(p) = pattern {
            let adjusted = adjust_interval_widths(&sk, &bs, p, if sk != *skeleton { 1 } else { diff.max(if sk.len() != bs.len() { 1 } else { 0 }) });
            self.set(d, adjusted);
        }
    }

    /// The interval pattern for the greatest differing field, if the plan has one.
    pub fn pattern_for(&self, d: Diff) -> Option<&IntervalPattern> {
        self.patterns.iter().find(|(x, _)| *x == d).map(|(_, p)| p)
    }

    pub fn fallback_for(&self, d: Diff) -> Option<&str> {
        self.fallbacks.iter().find(|(x, _)| *x == d).map(|(_, p)| p.as_str())
    }
}

/// The fields of an interval skeleton as a pattern (for the level test of a field that
/// the skeleton's interval data does not list).
fn loc_best_pattern_placeholder(skeleton: &str) -> String {
    skeleton.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intl::dt_data::for_locale;

    fn generator(tag: &str) -> Generator {
        Generator::new(for_locale(tag), "gregorian", 'h', ".")
    }

    #[test]
    fn parses_and_renders_patterns() {
        let items = parse("h:mm 'o''clock' a");
        assert_eq!(items[0], Item::Field('h', 1));
        assert_eq!(items[3], Item::Lit(" o'clock ".into()));
        assert_eq!(render(&items), "h:mm' o''clock 'a");
        assert_eq!(skeleton_of("EEEE, MMMM d, y 'at' h:mm a"), "yMMMMEEEEdahmm");
    }

    #[test]
    fn best_patterns_match_icu() {
        let g = generator("en");
        assert_eq!(g.best_pattern("yMd"), "M/d/y");
        assert_eq!(g.best_pattern("yMMMd"), "MMM d, y");
        assert_eq!(g.best_pattern("yMMMMEEEEd"), "EEEE, MMMM d, y");
        assert_eq!(g.best_pattern("hm"), "h:mm\u{202f}a");
        assert_eq!(g.best_pattern("Hm"), "HH:mm");
        assert_eq!(g.best_pattern("ms"), "mm:ss");
        assert_eq!(g.best_pattern("msSS"), "mm:ss.SS");
        assert_eq!(g.best_pattern("yMdhms"), "M/d/y, h:mm:ss\u{202f}a");
        assert_eq!(g.best_pattern("MMMM"), "LLLL");
        assert_eq!(g.best_pattern("B"), "B");
        assert_eq!(g.best_pattern("hB"), "h B");
        let de = Generator::new(for_locale("de"), "gregorian", 'H', ",");
        assert_eq!(de.best_pattern("yMMMMd"), "d. MMMM y");
        assert_eq!(de.best_pattern("Hm"), "HH:mm");
    }

    #[test]
    fn interval_plans() {
        let en = for_locale("en");
        let g = generator("en");
        let plan = IntervalPlan::new(en, "gregorian", "MMM d, y", &|s| g.best_pattern(s));
        let p = plan.pattern_for(Diff::Day).unwrap();
        assert_eq!((p.first.as_str(), p.second.as_str()), ("MMM d\u{2009}–\u{2009}", "d, y"));
        assert!(plan.pattern_for(Diff::Year).is_some());
        let t = IntervalPlan::new(en, "gregorian", "MMM d, h:mm\u{202f}a", &|s| g.best_pattern(s));
        let p = t.pattern_for(Diff::Hour).unwrap();
        assert_eq!(p.first, "MMM d, h:mm\u{2009}–\u{2009}");
        assert!(t.fallback_for(Diff::Day).is_none());
        assert!(t.pattern_for(Diff::Day).is_none());
    }
}
