//! Time zones for Temporal (§11): UTC offsets (`+05:30`) and named zones.
//!
//! Named zones come from a built-in table of fixed-offset zones (`UTC` and its
//! aliases, `Etc/GMT±N`) and, where the host has one, from the IANA database in
//! `/usr/share/zoneinfo` (TZif files, RFC 8536), read lazily and cached.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::iso::{IsoDateTime, NS_PER_DAY};
use super::{TErr, TRes};

/// Transition rules of a named zone with daylight-saving or historical changes.
#[derive(Debug)]
pub struct ZoneRules {
    /// Epoch seconds of each transition, ascending.
    pub transitions: Vec<i64>,
    /// UTC offset in seconds that applies from the matching transition on.
    pub offsets: Vec<i32>,
    /// Offset before the first transition.
    pub initial: i32,
    /// POSIX TZ string for times after the last transition, if any.
    pub tail: Option<PosixTz>,
    /// Every transition of the file with whether daylight saving time starts or goes on
    /// (kept apart from `transitions`, which drops changes that keep the offset).
    pub dst: Vec<(i64, bool)>,
    /// Whether the time before the first transition is daylight saving time.
    pub initial_dst: bool,
}

/// A parsed POSIX TZ rule (`EST5EDT,M3.2.0,M11.1.0`).
#[derive(Debug, Clone)]
pub struct PosixTz {
    pub std_offset: i32,
    pub dst: Option<(i32, PosixRule, PosixRule)>,
}

/// A transition date rule in a POSIX TZ string, with the local time of day (seconds).
#[derive(Debug, Clone, Copy)]
pub enum PosixRule {
    /// `Jn`: day n of a non-leap year (1-365), Feb 29 never counted.
    Julian1(u16, i32),
    /// `n`: zero-based day of year (0-365).
    Julian0(u16, i32),
    /// `Mm.w.d`: day d (0 = Sunday) of week w (5 = last) of month m.
    MonthWeekDay(u8, u8, u8, i32),
}

/// A time zone: a fixed UTC offset written as `±HH:MM`, or a named zone.
#[derive(Clone, Debug)]
pub enum TimeZone {
    /// Offset in minutes.
    Offset(i64),
    Named {
        /// The identifier, case-normalized as it is reported back.
        id: Rc<str>,
        /// The primary identifier this one is an alias of (for equality).
        primary: Rc<str>,
        zone: Zone,
    },
}

#[derive(Clone, Debug)]
pub enum Zone {
    /// A fixed offset in seconds.
    Fixed(i32),
    Rules(Rc<ZoneRules>),
}

/// Fixed zones known without a database: (id, primary, offset seconds).
fn fixed_zone(lower: &str) -> Option<(String, &'static str, i32)> {
    const UTC_ALIASES: &[&str] = &[
        "UTC",
        "Etc/UTC",
        "Etc/GMT",
        "GMT",
        "Etc/Universal",
        "Universal",
        "Etc/Zulu",
        "Zulu",
        "Etc/UCT",
        "UCT",
        "Etc/Greenwich",
        "Greenwich",
        "GMT0",
        "GMT+0",
        "GMT-0",
        "Etc/GMT0",
        "Etc/GMT+0",
        "Etc/GMT-0",
    ];
    for a in UTC_ALIASES {
        if a.eq_ignore_ascii_case(lower) {
            return Some(((*a).to_string(), "UTC", 0));
        }
    }
    let rest = lower.strip_prefix("etc/gmt")?;
    let (sign, digits) = match rest.as_bytes().first()? {
        b'+' => (1, &rest[1..]),
        b'-' => (-1, &rest[1..]),
        _ => return None,
    };
    if digits.is_empty() || digits.len() > 2 || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.starts_with('0') {
        return None;
    }
    let n: i32 = digits.parse().ok()?;
    if (sign > 0 && n > 12) || (sign < 0 && n > 14) {
        return None;
    }
    // POSIX-style sign: Etc/GMT+5 is UTC-05:00.
    let id = format!("Etc/GMT{}{}", if sign > 0 { '+' } else { '-' }, n);
    Some((id, "", -sign * n * 3600))
}

/// A loaded zone: its canonical name and rules.
type LoadedZone = (Rc<str>, Rc<ZoneRules>);

thread_local! {
    static ZONE_CACHE: RefCell<HashMap<String, Option<LoadedZone>>> = RefCell::new(HashMap::new());
    static ZONE_INDEX: RefCell<Option<Rc<HashMap<String, String>>>> = const { RefCell::new(None) };
}

const ZONEINFO_DIR: &str = "/usr/share/zoneinfo";

/// Lowercase id → id as named on disk, for every zone in the host database.
fn zone_index() -> Rc<HashMap<String, String>> {
    ZONE_INDEX.with(|c| {
        if let Some(i) = &*c.borrow() {
            return i.clone();
        }
        let mut map = HashMap::new();
        fn walk(dir: &std::path::Path, prefix: &str, map: &mut HashMap<String, String>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || name.contains('.') && !name.starts_with("GMT") {
                    continue;
                }
                let id = if prefix.is_empty() { name.clone() } else { format!("{prefix}/{name}") };
                let path = e.path();
                if path.is_dir() {
                    if matches!(name.as_str(), "posix" | "right" | "Etc" | "SystemV") && prefix.is_empty() {
                        if name == "Etc" {
                            walk(&path, &id, map);
                        }
                        continue;
                    }
                    walk(&path, &id, map);
                } else if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    map.insert(id.to_ascii_lowercase(), id);
                }
            }
        }
        walk(std::path::Path::new(ZONEINFO_DIR), "", &mut map);
        let rc = Rc::new(map);
        *c.borrow_mut() = Some(rc.clone());
        rc
    })
}

/// Loads a named zone from the host database (case-insensitive id).
fn load_zone(lower: &str) -> Option<(Rc<str>, Rc<ZoneRules>)> {
    if let Some(hit) = ZONE_CACHE.with(|c| c.borrow().get(lower).cloned()) {
        return hit;
    }
    let found = (|| {
        let id = zone_index().get(lower)?.clone();
        let data = std::fs::read(format!("{ZONEINFO_DIR}/{id}")).ok()?;
        let rules = parse_tzif(&data)?;
        Some((Rc::<str>::from(id), Rc::new(rules)))
    })();
    ZONE_CACHE.with(|c| c.borrow_mut().insert(lower.to_string(), found.clone()));
    found
}

/// Parses a TZif file (versions 1-4), preferring the 64-bit data block.
pub fn parse_tzif(d: &[u8]) -> Option<ZoneRules> {
    fn be32(d: &[u8], i: usize) -> Option<i64> {
        Some(i64::from(i32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?)))
    }
    fn be64(d: &[u8], i: usize) -> Option<i64> {
        Some(i64::from_be_bytes(d.get(i..i + 8)?.try_into().ok()?))
    }
    if d.get(0..4)? != b"TZif" {
        return None;
    }
    let version = d[4];
    let counts = |base: usize| -> Option<[usize; 6]> {
        let mut c = [0usize; 6];
        for (k, v) in c.iter_mut().enumerate() {
            *v = be32(d, base + 20 + 4 * k)? as usize;
        }
        Some(c)
    };
    let c1 = counts(0)?;
    let [isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt] = c1;
    let v1_len = 44 + timecnt * 4 + timecnt + typecnt * 6 + charcnt + leapcnt * 8 + isstdcnt + isutcnt;
    let (base, tsize) = if version >= b'2' { (v1_len, 8) } else { (0, 4) };
    let [isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt] = counts(base)?;
    let mut p = base + 44;
    let mut times = Vec::with_capacity(timecnt);
    for k in 0..timecnt {
        times.push(if tsize == 8 { be64(d, p + 8 * k)? } else { be32(d, p + 4 * k)? });
    }
    p += timecnt * tsize;
    let idx: Vec<u8> = d.get(p..p + timecnt)?.to_vec();
    p += timecnt;
    let mut types = Vec::with_capacity(typecnt);
    for k in 0..typecnt {
        let off = be32(d, p + 6 * k)? as i32;
        let isdst = d[p + 6 * k + 4] != 0;
        types.push((off, isdst));
    }
    p += typecnt * 6 + charcnt + leapcnt * (tsize + 4) + isstdcnt + isutcnt;
    if types.is_empty() {
        return None;
    }
    // RFC 8536 3.2: time type 0 applies before the first transition.
    let initial = types[0].0;
    let initial_dst = types[0].1;
    let mut dst = Vec::with_capacity(times.len());
    for (t, i) in times.iter().zip(&idx) {
        dst.push((*t, types.get(*i as usize)?.1));
    }
    let mut transitions = Vec::new();
    let mut offsets = Vec::new();
    let mut prev = initial;
    for (t, i) in times.iter().zip(&idx) {
        let off = types.get(*i as usize)?.0;
        // A transition that only renames the offset (LMT to PMT in Paris) is no
        // transition for Temporal: the offset has to change.
        if off == prev {
            continue;
        }
        transitions.push(*t);
        offsets.push(off);
        prev = off;
    }
    let tail = if version >= b'2' {
        let start = d.get(p..)?.iter().position(|&b| b == b'\n')? + p + 1;
        let end = d.get(start..)?.iter().position(|&b| b == b'\n')? + start;
        parse_posix_tz(std::str::from_utf8(&d[start..end]).ok()?)
    } else {
        None
    };
    Some(ZoneRules { transitions, offsets, initial, tail, dst, initial_dst })
}

/// Parses a POSIX TZ string such as `CET-1CEST,M3.5.0,M10.5.0/3`.
pub fn parse_posix_tz(s: &str) -> Option<PosixTz> {
    let b = s.as_bytes();
    let mut i = 0;
    let name = |i: &mut usize| -> Option<()> {
        if b.get(*i) == Some(&b'<') {
            let e = b[*i..].iter().position(|&c| c == b'>')?;
            *i += e + 1;
        } else {
            let st = *i;
            while b.get(*i).is_some_and(|c| c.is_ascii_alphabetic()) {
                *i += 1;
            }
            if *i - st < 3 {
                return None;
            }
        }
        Some(())
    };
    // [+-]hh[:mm[:ss]] → seconds.
    let hms = |i: &mut usize, allow_big: bool| -> Option<i32> {
        let mut sign = 1;
        match b.get(*i) {
            Some(b'+') => *i += 1,
            Some(b'-') => {
                sign = -1;
                *i += 1
            }
            _ => {}
        }
        let mut parts = [0i32; 3];
        for (k, part) in parts.iter_mut().enumerate() {
            if k > 0 {
                if b.get(*i) != Some(&b':') {
                    break;
                }
                *i += 1;
            }
            let st = *i;
            while b.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            if st == *i {
                return None;
            }
            *part = std::str::from_utf8(&b[st..*i]).ok()?.parse().ok()?;
        }
        if !allow_big && parts[0] > 24 {
            return None;
        }
        Some(sign * (parts[0] * 3600 + parts[1] * 60 + parts[2]))
    };
    name(&mut i)?;
    let std_offset = -hms(&mut i, false)?;
    if i == b.len() {
        return Some(PosixTz { std_offset, dst: None });
    }
    name(&mut i)?;
    let dst_offset = if b.get(i).is_some_and(|c| *c != b',') { -hms(&mut i, false)? } else { std_offset + 3600 };
    let rule = |i: &mut usize| -> Option<PosixRule> {
        if b.get(*i) != Some(&b',') {
            return None;
        }
        *i += 1;
        let num = |i: &mut usize| -> Option<u16> {
            let st = *i;
            while b.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            std::str::from_utf8(&b[st..*i]).ok()?.parse().ok()
        };
        let r = match b.get(*i)? {
            b'J' => {
                *i += 1;
                (0, num(i)?, 0u8, 0u8)
            }
            b'M' => {
                *i += 1;
                let m = num(i)?;
                if b.get(*i) != Some(&b'.') {
                    return None;
                }
                *i += 1;
                let w = num(i)?;
                if b.get(*i) != Some(&b'.') {
                    return None;
                }
                *i += 1;
                let dd = num(i)?;
                (2, m, w as u8, dd as u8)
            }
            _ => (1, num(i)?, 0, 0),
        };
        let time = if b.get(*i) == Some(&b'/') {
            *i += 1;
            hms(i, true)?
        } else {
            7200
        };
        Some(match r.0 {
            0 => PosixRule::Julian1(r.1, time),
            1 => PosixRule::Julian0(r.1, time),
            _ => PosixRule::MonthWeekDay(r.1 as u8, r.2, r.3, time),
        })
    };
    let start = rule(&mut i)?;
    let end = rule(&mut i)?;
    Some(PosixTz { std_offset, dst: Some((dst_offset, start, end)) })
}

impl PosixRule {
    /// Epoch seconds (local wall time, as UTC) of this rule's transition in `year`.
    fn local_seconds(self, year: i64) -> i64 {
        use super::iso::{IsoDate, days_in_month, epoch_days, is_leap_year};
        let (days, time) = match self {
            PosixRule::Julian1(n, t) => {
                let mut d = i64::from(n) - 1;
                if is_leap_year(year) && n >= 60 {
                    d += 1;
                }
                (epoch_days(year, 1, 1) + d, t)
            }
            PosixRule::Julian0(n, t) => (epoch_days(year, 1, 1) + i64::from(n), t),
            PosixRule::MonthWeekDay(m, w, wd, t) => {
                let first = IsoDate::new(year, m, 1);
                // ISO weekday 1..7 (Mon..Sun) → POSIX 0..6 (Sun..Sat).
                let first_wd = i64::from(first.day_of_week() % 7);
                let mut day = 1 + (i64::from(wd) - first_wd).rem_euclid(7) + 7 * (i64::from(w) - 1);
                let dim = i64::from(days_in_month(year, m));
                while day > dim {
                    day -= 7;
                }
                (epoch_days(year, m, day as u8), t)
            }
        };
        days * 86_400 + i64::from(time)
    }
}

impl PosixTz {
    /// The two transitions of `year` in UTC seconds: (dst start, dst end) with offsets.
    fn year_transitions(&self, year: i64) -> Option<[(i64, i32); 2]> {
        let (dst, start, end) = self.dst.as_ref()?;
        let s = start.local_seconds(year) - i64::from(self.std_offset);
        let e = end.local_seconds(year) - i64::from(*dst);
        let mut v = [(s, *dst), (e, self.std_offset)];
        v.sort_by_key(|x| x.0);
        Some(v)
    }

    fn offset_at(&self, t: i64) -> i32 {
        let Some((dst, ..)) = &self.dst else { return self.std_offset };
        let year = super::iso::date_from_epoch_days(t.div_euclid(86_400)).year;
        let Some(tr) = self.year_transitions(year) else { return self.std_offset };
        // Before the first transition of the year the offset is the one in force at
        // the end of the previous year (the second transition's offset).
        let mut cur = tr[1].1;
        for (at, off) in tr {
            if t >= at {
                cur = off;
            }
        }
        let _ = dst;
        cur
    }
}

impl ZoneRules {
    /// Whether daylight saving time is in effect at epoch second `t`.
    fn is_dst_at(&self, t: i64) -> bool {
        let k = self.dst.partition_point(|&(x, _)| x <= t);
        if k == self.dst.len()
            && let Some(tail) = &self.tail
        {
            return tail.dst.is_some() && tail.offset_at(t) != tail.std_offset;
        }
        if k == 0 { self.initial_dst } else { self.dst[k - 1].1 }
    }

    fn offset_at(&self, t: i64) -> i32 {
        match self.transitions.binary_search(&t) {
            Ok(k) => self.offsets[k],
            Err(k) => {
                // After the last listed transition (or with none listed) the POSIX rule
                // decides.
                if k == self.transitions.len()
                    && let Some(tail) = &self.tail
                {
                    return tail.offset_at(t);
                }
                if k == 0 { self.initial } else { self.offsets[k - 1] }
            }
        }
    }

    /// The first transition strictly after `t` (epoch seconds), if any.
    fn next_transition(&self, t: i64) -> Option<i64> {
        let k = self.transitions.partition_point(|&x| x <= t);
        if k < self.transitions.len() {
            return Some(self.transitions[k]);
        }
        let tail = self.tail.as_ref()?;
        tail.dst.as_ref()?;
        let year = super::iso::date_from_epoch_days(t.div_euclid(86_400)).year;
        for y in year..=year + 1 {
            for (at, _) in tail.year_transitions(y)? {
                if at > t && self.offset_at(at) != self.offset_at(at - 1) {
                    return Some(at);
                }
            }
        }
        None
    }

    /// The last transition strictly before `t`, if any.
    fn prev_transition(&self, t: i64) -> Option<i64> {
        let last_listed = self.transitions.last().copied();
        if let Some(tail) = &self.tail
            && tail.dst.is_some()
            && last_listed.is_none_or(|l| t > l)
        {
            let year = super::iso::date_from_epoch_days((t - 1).div_euclid(86_400)).year;
            for y in (year - 1..=year).rev() {
                if let Some(tr) = tail.year_transitions(y) {
                    for (at, _) in tr.iter().rev() {
                        if *at < t && last_listed.is_none_or(|l| *at > l) && self.offset_at(*at) != self.offset_at(at - 1) {
                            return Some(*at);
                        }
                    }
                }
            }
        }
        let k = self.transitions.partition_point(|&x| x < t);
        (k > 0).then(|| self.transitions[k - 1])
    }
}

impl TimeZone {
    pub fn utc() -> TimeZone {
        TimeZone::Named { id: Rc::from("UTC"), primary: Rc::from("UTC"), zone: Zone::Fixed(0) }
    }

    /// The identifier reported by `timeZoneId`.
    pub fn id(&self) -> String {
        match self {
            TimeZone::Offset(m) => format_offset_minutes(*m),
            TimeZone::Named { id, .. } => id.to_string(),
        }
    }

    /// TimeZoneEquals.
    pub fn equals(&self, other: &TimeZone) -> bool {
        match (self, other) {
            (TimeZone::Offset(a), TimeZone::Offset(b)) => a == b,
            (TimeZone::Named { primary: a, .. }, TimeZone::Named { primary: b, .. }) => a == b,
            _ => false,
        }
    }

    /// GetOffsetNanosecondsFor.
    pub fn offset_ns(&self, epoch_ns: i128) -> i64 {
        match self {
            TimeZone::Offset(m) => m * 60_000_000_000,
            TimeZone::Named { zone: Zone::Fixed(s), .. } => i64::from(*s) * 1_000_000_000,
            TimeZone::Named { zone: Zone::Rules(r), .. } => {
                let secs = epoch_ns.div_euclid(1_000_000_000) as i64;
                i64::from(r.offset_at(secs)) * 1_000_000_000
            }
        }
    }

    /// Whether daylight saving time is in effect at an instant (false for fixed offsets).
    pub fn is_dst(&self, epoch_ns: i128) -> bool {
        match self {
            TimeZone::Named { zone: Zone::Rules(r), .. } => r.is_dst_at(epoch_ns.div_euclid(1_000_000_000) as i64),
            _ => false,
        }
    }

    /// GetPossibleEpochNanoseconds (without the range check).
    pub fn possible_epoch_ns(&self, dt: IsoDateTime) -> Vec<i128> {
        let local = dt.utc_epoch_ns();
        match self {
            TimeZone::Offset(_) | TimeZone::Named { zone: Zone::Fixed(_), .. } => {
                vec![local - i128::from(self.offset_ns(local))]
            }
            TimeZone::Named { .. } => {
                // Try the offsets in force a day either side of the wall-clock reading.
                let mut cands: Vec<i64> = Vec::with_capacity(2);
                for probe in [local - NS_PER_DAY, local + NS_PER_DAY] {
                    let o = self.offset_ns(probe);
                    if !cands.contains(&o) {
                        cands.push(o);
                    }
                }
                let mut out: Vec<i128> = cands
                    .into_iter()
                    .map(|o| local - i128::from(o))
                    .filter(|&ns| i128::from(self.offset_ns(ns)) == local - ns)
                    .collect();
                out.sort();
                out.dedup();
                out
            }
        }
    }

    /// GetNamedTimeZoneNextTransition / PreviousTransition (epoch ns), for zones with
    /// rules; `None` for fixed zones or when there is no such transition.
    pub fn transition(&self, epoch_ns: i128, next: bool) -> Option<i128> {
        let TimeZone::Named { zone: Zone::Rules(r), .. } = self else { return None };
        let t = if next {
            let s = epoch_ns.div_euclid(1_000_000_000) as i64;
            r.next_transition(s)?
        } else {
            // Strictly before: a transition at exactly epoch_ns does not count.
            let s = (epoch_ns + 999_999_999).div_euclid(1_000_000_000) as i64;
            r.prev_transition(s)?
        };
        Some(i128::from(t) * 1_000_000_000)
    }

    /// GetEpochNanosecondsFor with a disambiguation mode.
    pub fn epoch_ns_for(&self, dt: IsoDateTime, disambiguation: Disambiguation) -> TRes<i128> {
        let possible = self.possible_epoch_ns(dt);
        disambiguate(self, &possible, dt, disambiguation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disambiguation {
    Compatible,
    Earlier,
    Later,
    Reject,
}

/// DisambiguatePossibleEpochNanoseconds.
pub fn disambiguate(tz: &TimeZone, possible: &[i128], dt: IsoDateTime, d: Disambiguation) -> TRes<i128> {
    let check = |ns: i128| -> TRes<i128> {
        if super::iso::valid_epoch_ns(ns) { Ok(ns) } else { Err(TErr::range("date-time is outside the representable range")) }
    };
    match possible.len() {
        1 => return check(possible[0]),
        n if n > 1 => {
            return match d {
                Disambiguation::Earlier | Disambiguation::Compatible => check(possible[0]),
                Disambiguation::Later => check(possible[n - 1]),
                Disambiguation::Reject => Err(TErr::range("ambiguous wall-clock time")),
            };
        }
        _ => {}
    }
    if d == Disambiguation::Reject {
        return Err(TErr::range("wall-clock time does not exist in this time zone"));
    }
    // A gap: use the offsets before and after it.
    let local = dt.utc_epoch_ns();
    let before = tz.offset_ns(local - NS_PER_DAY);
    let after = tz.offset_ns(local + NS_PER_DAY);
    let gap = i128::from(after - before);
    if d == Disambiguation::Earlier {
        let moved = dt.add_ns(-gap);
        let p = tz.possible_epoch_ns(moved);
        return check(*p.first().ok_or_else(|| TErr::range("time zone gap"))?);
    }
    let moved = dt.add_ns(gap);
    let p = tz.possible_epoch_ns(moved);
    check(*p.last().ok_or_else(|| TErr::range("time zone gap"))?)
}

/// FormatOffsetTimeZoneIdentifier: `±HH:MM`.
pub fn format_offset_minutes(m: i64) -> String {
    let sign = if m < 0 { '-' } else { '+' };
    let a = m.abs();
    format!("{sign}{:02}:{:02}", a / 60, a % 60)
}

/// FormatUTCOffsetNanoseconds: `±HH:MM`, with `:SS(.fff)` only when not whole minutes.
pub fn format_offset_ns(ns: i64) -> String {
    let sign = if ns < 0 { '-' } else { '+' };
    let a = ns.unsigned_abs();
    let h = a / 3_600_000_000_000;
    let m = a / 60_000_000_000 % 60;
    let s = a / 1_000_000_000 % 60;
    let frac = a % 1_000_000_000;
    if s == 0 && frac == 0 {
        return format!("{sign}{h:02}:{m:02}");
    }
    let mut out = format!("{sign}{h:02}:{m:02}:{s:02}");
    if frac != 0 {
        let f = format!("{frac:09}");
        out.push('.');
        out.push_str(f.trim_end_matches('0'));
    }
    out
}

/// ToTemporalTimeZoneIdentifier on a parsed identifier: resolves names case-insensitively.
pub fn time_zone_from_id(id: &super::parse::TzId) -> TRes<TimeZone> {
    match id {
        super::parse::TzId::Offset(m) => Ok(TimeZone::Offset(*m)),
        super::parse::TzId::Name(name) => {
            let lower = name.to_ascii_lowercase();
            if let Some((id, primary, secs)) = fixed_zone(&lower) {
                let primary: Rc<str> = if primary.is_empty() { Rc::from(id.as_str()) } else { Rc::from(primary) };
                return Ok(TimeZone::Named { id: Rc::from(id.as_str()), primary, zone: Zone::Fixed(secs) });
            }
            if let Some((id, rules)) = load_zone(&lower) {
                let primary = primary_of(&id);
                // A link keeps the rules of the zone it names, so the two never disagree
                // (the host's rearguard data can still hold old rules for a merged name).
                let rules = if primary != id {
                    load_zone(&primary.to_ascii_lowercase()).map_or(rules, |(_, r)| r)
                } else {
                    rules
                };
                return Ok(TimeZone::Named { id: id.clone(), primary, zone: Zone::Rules(rules) });
            }
            // No host database (or not this zone in it): the built-in table of current rules.
            if let Some((id, info)) = crate::date::zone_names::find(&lower)
                && let Some(rule) = parse_posix_tz(info.posix)
            {
                let id: Rc<str> = Rc::from(id);
                let primary = primary_of(&id);
                let zone = if rule.dst.is_none() {
                    Zone::Fixed(rule.std_offset)
                } else {
                    Zone::Rules(Rc::new(ZoneRules {
                        transitions: Vec::new(),
                        offsets: Vec::new(),
                        initial: rule.std_offset,
                        tail: Some(rule),
                        dst: Vec::new(),
                        initial_dst: false,
                    }))
                };
                return Ok(TimeZone::Named { id, primary, zone });
            }
            Err(TErr::range(&format!("unknown time zone: {name}")))
        }
    }
}

/// The primary zone of a time zone name: the zone that an IANA Link names, so that a
/// link and its zone compare equal. The name keeps its own spelling as the zone's id.
fn primary_of(id: &Rc<str>) -> Rc<str> {
    match super::tz_links::TZ_LINKS.binary_search_by(|(alias, _)| (*alias).cmp(&**id)) {
        Ok(i) => Rc::from(super::tz_links::TZ_LINKS[i].1),
        Err(_) => id.clone(),
    }
}

/// The host's time zone (from `TZ` or `/etc/localtime`), UTC when unknown.
pub fn system_time_zone() -> TimeZone {
    let name = std::env::var("TZ").ok().map(|s| s.trim_start_matches(':').to_string()).or_else(|| {
        let target = std::fs::read_link("/etc/localtime").ok()?;
        let s = target.to_string_lossy().into_owned();
        let pos = s.find("zoneinfo/")?;
        Some(s[pos + 9..].to_string())
    });
    name.and_then(|n| time_zone_from_id(&super::parse::TzId::Name(n)).ok()).unwrap_or_else(TimeZone::utc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_rules() {
        let tz = parse_posix_tz("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!(tz.std_offset, -5 * 3600);
        // 2021-03-14T07:00:00Z: DST starts in New York.
        assert_eq!(tz.offset_at(1_615_705_200 - 1), -5 * 3600);
        assert_eq!(tz.offset_at(1_615_705_200), -4 * 3600);
        let tz = parse_posix_tz("<+0530>-5:30").unwrap();
        assert_eq!(tz.std_offset, 19_800);
    }

    #[test]
    fn links_resolve_to_their_zones() {
        assert!(super::super::tz_links::TZ_LINKS.windows(2).all(|w| w[0].0 < w[1].0), "table is sorted");
        assert_eq!(&*primary_of(&Rc::from("Asia/Calcutta")), "Asia/Kolkata");
        assert_eq!(&*primary_of(&Rc::from("Australia/Canberra")), "Australia/Sydney");
        assert_eq!(&*primary_of(&Rc::from("CET")), "Europe/Brussels");
        assert_eq!(&*primary_of(&Rc::from("Europe/Paris")), "Europe/Paris");
    }

    #[test]
    fn fixed_names() {
        let z = time_zone_from_id(&super::super::parse::TzId::Name("etc/gmt+5".into())).unwrap();
        assert_eq!(z.id(), "Etc/GMT+5");
        assert_eq!(z.offset_ns(0), -5 * 3_600_000_000_000);
        assert_eq!(format_offset_ns(-3_630_500_000_000), "-01:00:30.5");
    }
}
