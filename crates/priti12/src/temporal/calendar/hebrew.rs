//! The Hebrew calendar (the arithmetic calendar of Maimonides, as in Reingold and
//! Dershowitz, "Calendrical Calculations").
//!
//! Years count from creation (anno mundi). Temporal numbers the months from Tishri, the
//! first month of the civil year: `M01` Tishri .. `M05` Shevat, `M05L` Adar I (leap years
//! only), `M06` Adar (Adar II in leap years), `M07` Nisan .. `M12` Elul. Leap years have 13
//! months, 7 in every 19 years.

use super::{YearData, RD_OFFSET};

/// Epoch day of 1 Tishri AM 1 (Julian 7 October 3761 BCE).
const EPOCH: i64 = -1_373_427 - RD_OFFSET;
/// Parts (1/1080 hour) in a day and in a mean lunar month (29d 12h 793p).
const PARTS_PER_DAY: i64 = 25_920;
const MONTH_PARTS: i64 = 29 * PARTS_PER_DAY + 13_753;

/// Whether year `y` has 13 months.
pub fn is_leap(y: i64) -> bool {
    (7 * y + 1).rem_euclid(19) < 7
}

/// Days from the epoch to the molad of Tishri of year `y`, moved by the first
/// postponement rule (Rosh Hashanah is not on Sunday, Wednesday or Friday).
fn elapsed_days(y: i64) -> i64 {
    let months = (235 * y - 234).div_euclid(19);
    let parts = 12_084 + 13_753 * months;
    let days = 29 * months + parts.div_euclid(PARTS_PER_DAY);
    if (3 * (days + 1)).rem_euclid(7) < 3 {
        days + 1
    } else {
        days
    }
}

/// The remaining postponements, which keep every year between 353 and 385 days long.
fn year_length_correction(y: i64) -> i64 {
    let ny0 = elapsed_days(y - 1);
    let ny1 = elapsed_days(y);
    let ny2 = elapsed_days(y + 1);
    if ny2 - ny1 == 356 {
        2
    } else if ny1 - ny0 == 382 {
        1
    } else {
        0
    }
}

/// Epoch day of 1 Tishri of year `y`.
pub fn new_year(y: i64) -> i64 {
    EPOCH + elapsed_days(y) + year_length_correction(y)
}

/// A year within one of the year containing epoch day `ed`.
pub fn year_guess(ed: i64) -> i64 {
    let days = i128::from(ed - EPOCH);
    // Mean year = 235 mean months / 19.
    let y = days * 19 * i128::from(PARTS_PER_DAY) / (235 * i128::from(MONTH_PARTS));
    y as i64 + 1
}

/// The months of year `y`, from Tishri.
pub fn year_data(y: i64) -> YearData {
    let start = new_year(y);
    let len = new_year(y + 1) - start;
    // Marheshvan has 30 days in a complete year (355 or 385 days); Kislev has 29 days in a
    // deficient year (353 or 383 days).
    let heshvan = if len % 10 == 5 { 30 } else { 29 };
    let kislev = if len % 10 == 3 { 29 } else { 30 };
    let leap = is_leap(y);
    let mut lens = [0u8; 13];
    let common = [30, heshvan, kislev, 29, 30, 29, 30, 29, 30, 29, 30, 29];
    if leap {
        lens[..5].copy_from_slice(&common[..5]);
        lens[5] = 30;
        lens[6..].copy_from_slice(&common[5..]);
    } else {
        lens[..12].copy_from_slice(&common);
    }
    YearData { start, months: if leap { 13 } else { 12 }, lens, leap: if leap { 6 } else { 0 } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn year_lengths_are_the_six_kinds() {
        for y in 1..20_000 {
            let len = new_year(y + 1) - new_year(y);
            let ok = if is_leap(y) { [383, 384, 385].contains(&len) } else { [353, 354, 355].contains(&len) };
            assert!(ok, "year {y} has {len} days");
            assert_eq!(year_data(y).days(), len);
        }
    }

    #[test]
    fn rosh_hashanah_dates() {
        // 1 Tishri 5785 = 2024-10-03, 5784 = 2023-09-16, 5760 = 1999-09-11.
        assert_eq!(new_year(5785), 19_999);
        assert_eq!(new_year(5784), 19_616);
        assert_eq!(new_year(5760), 10_845);
    }

    #[test]
    fn guess_is_close() {
        for y in [-3000i64, 1, 3000, 5785, 200_000] {
            let g = year_guess(new_year(y));
            assert!((g - y).abs() <= 1, "{y} -> {g}");
        }
    }
}
