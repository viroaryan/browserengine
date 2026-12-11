//! The string forms of a time value: ISO 8601 (`toISOString`), the ECMAScript forms
//! (`toString`, `toDateString`, `toTimeString`, `toUTCString`), and the time-zone part
//! (`GMT+0530 (India Standard Time)`).

use super::time::{Fields, local_time, offset_ms};
use crate::temporal::tz::TimeZone;

pub const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Date.prototype.toISOString's format; `None` for an invalid date.
pub fn iso(t: f64) -> Option<String> {
    let f = Fields::of(t)?;
    let y = f.year;
    let ys = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!(
        "{ys}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        f.month + 1,
        f.date,
        f.hour,
        f.minute,
        f.second,
        f.ms
    ))
}

/// The year as the ECMAScript string forms print it: at least four digits, with a "-"
/// for years before 1 CE (§21.4.4.41.2 DateString).
pub fn year_string(y: i64) -> String {
    if y >= 0 { format!("{y:04}") } else { format!("-{:04}", -y) }
}

/// DateString (§21.4.4.41.2): `Tue Jan 01 2019`, from local fields.
pub fn date_string(f: &Fields) -> String {
    format!(
        "{} {} {:02} {}",
        DAYS[f.weekday as usize],
        MONTHS[f.month as usize],
        f.date,
        year_string(f.year)
    )
}

/// TimeString (§21.4.4.41.1): `13:05:09 GMT`.
pub fn time_string(f: &Fields) -> String {
    format!("{:02}:{:02}:{:02} GMT", f.hour, f.minute, f.second)
}

/// TimeZoneString (§21.4.4.41.3): `+0530 (India Standard Time)`.
pub fn time_zone_string(tz: &TimeZone, tv: f64) -> String {
    let off = offset_ms(tz, tv);
    let mins = (off / 60_000.0) as i64;
    let sign = if mins < 0 { '-' } else { '+' };
    let a = mins.abs();
    let mut s = format!("{sign}{:02}{:02}", a / 60, a % 60);
    if let Some(name) = super::zone_names::long_name(tz, tv) {
        s.push_str(" (");
        s.push_str(&name);
        s.push(')');
    }
    s
}

/// ToDateString (§21.4.4.41.4): what `String(new Date())` and `Date()` give.
pub fn to_date_string(tz: &TimeZone, tv: f64) -> String {
    let Some(f) = Fields::of(local_time(tz, tv)) else { return "Invalid Date".into() };
    format!("{} {}{}", date_string(&f), time_string(&f), time_zone_string(tz, tv))
}

/// Date.prototype.toDateString.
pub fn to_date_only_string(tz: &TimeZone, tv: f64) -> String {
    match Fields::of(local_time(tz, tv)) {
        Some(f) => date_string(&f),
        None => "Invalid Date".into(),
    }
}

/// Date.prototype.toTimeString.
pub fn to_time_string(tz: &TimeZone, tv: f64) -> String {
    match Fields::of(local_time(tz, tv)) {
        Some(f) => format!("{}{}", time_string(&f), time_zone_string(tz, tv)),
        None => "Invalid Date".into(),
    }
}

/// Date.prototype.toUTCString: `Tue, 01 Jan 2019 00:00:00 GMT`.
pub fn to_utc_string(tv: f64) -> String {
    let Some(f) = Fields::of(tv) else { return "Invalid Date".into() };
    format!(
        "{}, {:02} {} {} {}",
        DAYS[f.weekday as usize],
        f.date,
        MONTHS[f.month as usize],
        year_string(f.year),
        time_string(&f)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_in_utc() {
        let tz = TimeZone::utc();
        assert_eq!(iso(0.0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(-62_198_755_200_000.0).unwrap(), "-000001-01-01T00:00:00.000Z");
        assert_eq!(iso(8.64e15).unwrap(), "+275760-09-13T00:00:00.000Z");
        assert!(iso(f64::NAN).is_none());
        assert_eq!(to_date_string(&tz, 0.0), "Thu Jan 01 1970 00:00:00 GMT+0000 (Coordinated Universal Time)");
        assert_eq!(to_utc_string(0.0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(to_date_only_string(&tz, -62_198_755_200_000.0), "Fri Jan 01 -0001");
        assert_eq!(to_utc_string(-62_198_755_200_000.0), "Fri, 01 Jan -0001 00:00:00 GMT");
        assert_eq!(to_time_string(&tz, f64::NAN), "Invalid Date");
    }

    #[test]
    fn forms_with_an_offset() {
        let tz = TimeZone::Offset(330);
        assert_eq!(to_date_string(&tz, 0.0), "Thu Jan 01 1970 05:30:00 GMT+0530");
        let tz = TimeZone::Offset(-90);
        assert_eq!(to_time_string(&tz, 0.0), "22:30:00 GMT-0130");
    }
}
