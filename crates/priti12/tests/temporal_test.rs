//! Temporal and the Uint8Array base64/hex methods, end to end through the VM:
//! construction, string forms, arithmetic, rounding, time zones and the errors
//! the spec requires.

use priti12::Vm;

fn val(src: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval(src) {
        Ok(v) => vm.display(&v),
        Err(e) => panic!("script failed: {e}\n--- source ---\n{src}"),
    }
}

/// The name of the error `src` throws (or "none").
fn throws(src: &str) -> String {
    let wrapped = format!("try {{ {src}; 'none' }} catch (e) {{ e.name }}");
    val(&wrapped)
}

#[test]
fn namespace_shape() {
    assert_eq!(val("Object.prototype.toString.call(Temporal)"), "[object Temporal]");
    assert_eq!(
        val("['Duration','Instant','PlainDate','PlainDateTime','PlainMonthDay','PlainTime','PlainYearMonth','ZonedDateTime'].every(n => typeof Temporal[n] === 'function')"),
        "true"
    );
    assert_eq!(val("typeof Temporal.Now.instant"), "function");
    assert_eq!(throws("Temporal.PlainDate(2020, 1, 1)"), "TypeError");
}

#[test]
fn plain_date_basics() {
    assert_eq!(val("new Temporal.PlainDate(2024, 2, 29).toString()"), "2024-02-29");
    assert_eq!(throws("new Temporal.PlainDate(2023, 2, 29)"), "RangeError");
    assert_eq!(val("Temporal.PlainDate.from({ year: 2023, month: 2, day: 31 }).toString()"), "2023-02-28");
    assert_eq!(throws("Temporal.PlainDate.from({ year: 2023, month: 2, day: 31 }, { overflow: 'reject' })"), "RangeError");
    assert_eq!(val("var d = Temporal.PlainDate.from('2024-03-15'); [d.dayOfWeek, d.dayOfYear, d.weekOfYear, d.daysInMonth, d.inLeapYear].join()"), "5,75,11,31,true");
    assert_eq!(val("Temporal.PlainDate.from('2024-01-31').add({ months: 1 }).toString()"), "2024-02-29");
    assert_eq!(val("Temporal.PlainDate.from('2020-01-01').until('2024-03-15', { largestUnit: 'years' }).toString()"), "P4Y2M14D");
    assert_eq!(val("Temporal.PlainDate.compare('2024-01-01', '2023-12-31')"), "1");
    assert_eq!(throws("Temporal.PlainDate.from('2024-01-01').valueOf()"), "TypeError");
}

#[test]
fn plain_time_and_date_time() {
    assert_eq!(val("new Temporal.PlainTime(13, 5, 9, 1, 2, 3).toString()"), "13:05:09.001002003");
    assert_eq!(val("Temporal.PlainTime.from('23:30').add({ hours: 1 }).toString()"), "00:30:00");
    assert_eq!(val("Temporal.PlainTime.from('12:34:56.789').round('second').toString()"), "12:34:57");
    assert_eq!(val("Temporal.PlainDateTime.from('2024-12-31T23:59:59').add({ seconds: 1 }).toString()"), "2025-01-01T00:00:00");
    assert_eq!(val("Temporal.PlainDateTime.from('2024-06-01T10:00').toString({ smallestUnit: 'minute' })"), "2024-06-01T10:00");
    assert_eq!(val("Temporal.PlainDateTime.from('2024-06-01T10:00').with({ hour: 15 }).toString()"), "2024-06-01T15:00:00");
}

#[test]
fn year_month_and_month_day() {
    assert_eq!(val("Temporal.PlainYearMonth.from('2024-05').add({ months: 9 }).toString()"), "2025-02");
    assert_eq!(throws("Temporal.PlainYearMonth.from('2024-05').add({ days: 1 })"), "RangeError");
    assert_eq!(val("Temporal.PlainMonthDay.from('--02-29').toPlainDate({ year: 2023 }).toString()"), "2023-02-28");
    assert_eq!(val("Temporal.PlainMonthDay.from({ monthCode: 'M12', day: 25 }).toString()"), "12-25");
}

#[test]
fn durations() {
    assert_eq!(val("Temporal.Duration.from('P1Y2M3DT4H5M6.5S').toString()"), "P1Y2M3DT4H5M6.5S");
    assert_eq!(val("Temporal.Duration.from({ minutes: 130 }).round({ largestUnit: 'hours' }).toString()"), "PT2H10M");
    assert_eq!(val("Temporal.Duration.from({ hours: 36 }).total('days')"), "1.5");
    assert_eq!(val("Temporal.Duration.from('P1M').total({ unit: 'days', relativeTo: '2024-02-01' })"), "29");
    assert_eq!(throws("new Temporal.Duration(1, -1)"), "RangeError");
    assert_eq!(throws("Temporal.Duration.from('P1Y').total('days')"), "RangeError");
    assert_eq!(val("Temporal.Duration.compare({ hours: 25 }, { days: 1 })"), "1");
    assert_eq!(val("Temporal.Duration.from('-PT1H').abs().negated().toString()"), "-PT1H");
}

#[test]
fn instants_and_zones() {
    assert_eq!(val("Temporal.Instant.fromEpochMilliseconds(0).toString()"), "1970-01-01T00:00:00Z");
    assert_eq!(val("Temporal.Instant.from('2024-01-01T00:00:00+05:30').epochMilliseconds"), "1704047400000");
    assert_eq!(val("new Date(86400000).toTemporalInstant().toString()"), "1970-01-02T00:00:00Z");
    assert_eq!(throws("new Date(NaN).toTemporalInstant()"), "RangeError");
    assert_eq!(val("Temporal.ZonedDateTime.from('2024-06-01T12:00[+05:30]').toString()"), "2024-06-01T12:00:00+05:30[+05:30]");
    assert_eq!(val("Temporal.ZonedDateTime.from('2024-06-01T12:00[UTC]').add({ days: 1 }).toString()"), "2024-06-02T12:00:00+00:00[UTC]");
    assert_eq!(val("Temporal.ZonedDateTime.from('2024-06-01T12:00[UTC]').hoursInDay"), "24");
    assert_eq!(val("typeof Temporal.Now.timeZoneId()"), "string");
}

#[test]
fn uint8array_base64_and_hex() {
    assert_eq!(val("new Uint8Array([72, 105, 33]).toBase64()"), "SGkh");
    assert_eq!(val("Uint8Array.fromBase64('SGkh').join()"), "72,105,33");
    assert_eq!(val("new Uint8Array([251, 255]).toBase64({ alphabet: 'base64url', omitPadding: true })"), "-_8");
    assert_eq!(val("new Uint8Array([0, 15, 255]).toHex()"), "000fff");
    assert_eq!(val("Uint8Array.fromHex('cafe').join()"), "202,254");
    assert_eq!(throws("Uint8Array.fromHex('abc')"), "SyntaxError");
    assert_eq!(val("var t = new Uint8Array(4); var r = t.setFromHex('aabb'); r.read + ',' + r.written + ',' + t.join()"), "4,2,170,187,0,0");
}
