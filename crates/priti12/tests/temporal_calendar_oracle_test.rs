//! Checks the Temporal calendars against ICU4X 2.3 (`tests/data/calendar_oracle.txt`):
//! dates sampled over about ±11,000 years in every calendar, with their year, month,
//! month code, day, era and month and year lengths, plus `add` with both overflow modes
//! and `until` with years and months as the largest unit.

use priti12::temporal::calendar::arith::{self, Largest};
use priti12::temporal::calendar::{Cal, CalDate};

fn lines() -> impl Iterator<Item = Vec<&'static str>> {
    include_str!("data/calendar_oracle.txt")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| l.split(' ').collect())
}

fn cal(id: &str) -> Cal {
    Cal::from_id(id).unwrap_or_else(|| panic!("unknown calendar {id}"))
}

#[test]
fn dates_match_icu() {
    let mut checked = 0;
    for f in lines().filter(|f| f[0] == "D") {
        let c = cal(f[1]);
        let ed: i64 = f[2].parse().unwrap();
        let d = c.from_epoch_days(ed);
        let yd = c.year_data(d.year);
        let era = c.era(d, ed);
        let (era_s, era_year) = match era {
            Some((e, y)) => (e.to_string(), y.to_string()),
            None => ("-".to_string(), "-".to_string()),
        };
        let day_of_year = ed - c.year_start(d.year) + 1;
        let got = format!(
            "{} {} {} {} {era_s} {era_year} {} {} {} {} {day_of_year}",
            d.year,
            d.month,
            c.month_code(d.year, d.month),
            d.day,
            c.days_in_month(d.year, d.month),
            if c.iso_months() { 365 + i64::from(c.days_in_month(d.year, 2) == 29) } else { yd.days() },
            c.months_in_year(d.year),
            u8::from(leap_year(c, d.year)),
        );
        let want = f[3..].join(" ");
        assert_eq!(got, want, "{} at epoch day {ed}", f[1]);
        assert_eq!(c.to_epoch_days(d.year, d.month, d.day), ed, "round trip {} {ed}", f[1]);
        checked += 1;
    }
    assert!(checked >= 2000, "{checked}");
}

/// ICU's leap-year flag: a leap month, a leap day, or (Islamic) a 355-day year.
fn leap_year(c: Cal, y: i64) -> bool {
    let yd = c.year_data(y);
    match c {
        Cal::Hebrew | Cal::Chinese | Cal::Dangi => yd.leap > 0,
        Cal::IslamicCivil | Cal::IslamicTbla | Cal::IslamicUmalqura => yd.days() == 355,
        Cal::Persian => yd.lens[11] == 30,
        Cal::Indian => yd.lens[0] == 31,
        Cal::Coptic | Cal::Ethiopic | Cal::Ethioaa => yd.lens[12] == 6,
        _ => c.days_in_month(y, 2) == 29,
    }
}

#[test]
fn add_matches_icu() {
    let mut checked = 0;
    for f in lines().filter(|f| f[0] == "A") {
        let c = cal(f[1]);
        let ed: i64 = f[2].parse().unwrap();
        let n: Vec<i64> = f[3..7].iter().map(|s| s.parse().unwrap()).collect();
        let constrain = f[7] == "constrain";
        let start = c.from_epoch_days(ed);
        let got = match arith::add(c, start, n[0], n[1], n[2], n[3], constrain) {
            Ok(d) => c.to_epoch_days(d.year, d.month, d.day).to_string(),
            Err(_) => "ERR".to_string(),
        };
        assert_eq!(got, f[8], "{} {ed} + {:?} {}", f[1], n, f[7]);
        checked += 1;
    }
    assert!(checked >= 1500, "{checked}");
}

#[test]
fn until_matches_icu() {
    let mut checked = 0;
    for f in lines().filter(|f| f[0] == "U") {
        let c = cal(f[1]);
        let a: i64 = f[2].parse().unwrap();
        let b: i64 = f[3].parse().unwrap();
        let largest = match f[4] {
            "year" => Largest::Year,
            "month" => Largest::Month,
            "week" => Largest::Week,
            _ => Largest::Day,
        };
        let got = arith::until(c, c.from_epoch_days(a), c.from_epoch_days(b), largest).unwrap();
        let want: Vec<i64> = f[5..9].iter().map(|s| s.parse().unwrap()).collect();
        assert_eq!(got.to_vec(), want, "{} {a} -> {b} by {}", f[1], f[4]);
        checked += 1;
    }
    assert!(checked >= 3000, "{checked}");
}

#[test]
fn every_calendar_round_trips_day_by_day() {
    // Consecutive days stay consecutive in every calendar across year boundaries, from
    // the far past through the table edges of the observational calendars.
    for &(c, _) in priti12::temporal::calendar::ALL.iter() {
        for &(lo, len) in &[(-800_000i64, 800), (-25_600, 1500), (-1_000, 1500), (47_400, 1500), (2_900_000, 800)] {
            let mut prev: Option<CalDate> = None;
            for ed in lo..lo + len {
                let d = c.from_epoch_days(ed);
                assert_eq!(c.to_epoch_days(d.year, d.month, d.day), ed, "{c:?} {ed}");
                if let Some(p) = prev {
                    let next_day = d.day == p.day + 1 && d.month == p.month && d.year == p.year;
                    let next_month = d.day == 1 && (d.month == p.month + 1 && d.year == p.year || d.month == 1 && d.year == p.year + 1);
                    assert!(next_day || next_month, "{c:?} {ed}: {p:?} -> {d:?}");
                }
                prev = Some(d);
            }
        }
    }
}
