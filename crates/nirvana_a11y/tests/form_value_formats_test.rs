//! HTML §2.3.5 dates and times and §4.10.5.1 input value formats, checked against the
//! microsyntaxes: only ASCII digits, fixed field widths, real calendar limits.

use nirvana_a11y::forms::{
    is_valid_color, is_valid_email, parse_html_date, parse_html_datetime_local, parse_html_month, parse_html_time,
    parse_html_week,
};

#[test]
fn dates_follow_the_calendar() {
    assert_eq!(parse_html_date("2024-02-29"), Some((2024, 2, 29)));
    assert_eq!(parse_html_date("2000-02-29"), Some((2000, 2, 29)));
    assert_eq!(parse_html_date("20240-12-31"), Some((20240, 12, 31)));
    for bad in ["2023-02-29", "1900-02-29", "0000-01-01", "2024-13-01", "2024-00-10", "2024-04-31", "2024-1-01", "2024-01-1", "24-01-01", "2024-01-01T"] {
        assert_eq!(parse_html_date(bad), None, "{bad}");
    }
}

#[test]
fn a_sign_is_not_a_digit() {
    // Rust's integer parse takes a leading `+`; the HTML microsyntax takes only digits.
    for bad in ["+024-01-01", "2024-+1-01", "2024-01-+1", "-024-01-01"] {
        assert_eq!(parse_html_date(bad), None, "{bad}");
    }
    assert_eq!(parse_html_month("2024-+1"), None);
    assert_eq!(parse_html_month("+024-01"), None);
    assert_eq!(parse_html_week("+024-W01"), None);
    assert_eq!(parse_html_week("2024-W+1"), None);
    assert_eq!(parse_html_time("+1:00"), None);
    assert_eq!(parse_html_time("01:+5"), None);
    assert_eq!(parse_html_time("01:05:+7"), None);
    assert_eq!(parse_html_datetime_local("2024-01-01T+1:00"), None);
}

#[test]
fn months_and_weeks() {
    assert_eq!(parse_html_month("1970-01"), Some(0));
    assert_eq!(parse_html_month("2024-12"), Some((2024 - 1970) * 12 + 11));
    assert_eq!(parse_html_month("2024-13"), None);
    assert_eq!(parse_html_week("2020-W53"), Some((2020, 53)));
    assert_eq!(parse_html_week("2021-W53"), None);
    assert_eq!(parse_html_week("2024-W00"), None);
    assert_eq!(parse_html_week("2024-w01"), None);
    assert_eq!(parse_html_week("2024-W1"), None);
}

#[test]
fn times() {
    assert_eq!(parse_html_time("00:00"), Some(0.0));
    assert_eq!(parse_html_time("23:59:59.999"), Some(86_399.999));
    assert_eq!(parse_html_time("12:30:05.5"), Some(45_005.5));
    for bad in ["24:00", "12:60", "12:00:60", "1:00", "12:3", "12:00:5", "12:00:05.", "12:00:05.1234", "12:00:05.1a"] {
        assert_eq!(parse_html_time(bad), None, "{bad}");
    }
    assert_eq!(parse_html_datetime_local("1970-01-02T00:00"), Some(86_400.0));
    assert_eq!(parse_html_datetime_local("1970-01-02 00:00"), Some(86_400.0));
    assert_eq!(parse_html_datetime_local("1970-01-02t00:00"), None);
}

#[test]
fn emails_and_colours() {
    for good in ["a@b", "first.last+tag@example.co.uk", "a..b@c.d", "x@123.45"] {
        assert!(is_valid_email(good), "{good}");
    }
    for bad in ["", "a", "@b", "a@", "a@b.", "a@.b", "a@b..c", "a@-b.com", "a@b-.com", "a b@c", "a@b@c", "ä@b.c"] {
        assert!(!is_valid_email(bad), "{bad}");
    }
    let long_label = format!("a@{}.com", "x".repeat(64));
    assert!(!is_valid_email(&long_label));
    assert!(is_valid_color("#00ff7F"));
    for bad in ["#fff", "00ff7f", "#00ff7g", "#00ff7f0", "red"] {
        assert!(!is_valid_color(bad), "{bad}");
    }
}

#[test]
fn a_number_field_takes_only_valid_floating_point_numbers() {
    use nirvana_a11y::{FormControl, InputType};
    let bad = |v: &str| FormControl::new_input(InputType::Number, "n", v).validate().bad_input;
    for good in ["5", "-5", "0.5", ".5", "1e3", "1E-3", "-2.5e+2", " 7 "] {
        assert!(!bad(good), "{good}");
    }
    // HTML §2.3.4.3; Rust's float parse accepted every one of these.
    for v in ["+5", "1.", ".", "-", "inf", "NaN", "infinity", "1e", "1e+", "0x10", "1,5", "--1"] {
        assert!(bad(v), "{v}");
    }
}
