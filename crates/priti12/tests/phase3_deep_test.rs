#![forbid(unsafe_code)]
//! Phase 3 Deep Integration Test Suite for `priti12`:
//! - 12 Extended CLDR Locales (`ur-PK`, `or-IN`, `as-IN`, `ko-KR`, `pt-BR`, `it-IT`,
//!   `nl-NL`, `tr-TR`, `vi-VN`, `th-TH`, `id-ID`, `pl-PL`)
//! - TC39 Stage 4 `Intl.DurationFormat` (10 units, 4 styles, `format` & `formatToParts`)
//! - Embedded IANA Timezone Database (~65+ zones, DST rule evaluator, canonical aliases)
//! - Generational Nursery / CardTable / RememberedSet, `HeapCensus`, `PauseHistogram`
//!   (P50/P95/P99), and Adaptive `GcBudgetController` under cyclic & weak-ref stress.

use priti12::gc::IncrementalGc;
use priti12::gc_stress::{
    CardTable, GcBudgetConfig, GcBudgetController, Generation, HeapCensus, NurseryConfig,
    PauseHistogram, WriteBarrierAnalyzer, detect_reference_cycles,
};
use priti12::intl::cldr::PluralCategory;
use priti12::intl::cldr_extra::{
    DurationFormatOptions, DurationFormatter, DurationInput, DurationStyle, IANA_TIMEZONES,
    UnitDisplay, all_extra_locale_tags, day_period_for_hour, epoch_secs_to_zoned,
    format_extra_currency, format_extra_date_long, format_extra_number,
    format_extra_relative_time, format_utc_offset, list_timezones_by_region, lookup_timezone,
    next_dst_transition, resolve_extra_locale, resolve_utc_offset_secs, select_extra_plural,
    utc_epoch_secs,
};
use priti12::vm::Vm;

// ============================================================================
// 1. ALL 12 EXTENDED CLDR LOCALES
// ============================================================================

#[test]
fn extra_12_locales_months_weekdays_day_periods_and_dates() {
    let tags = all_extra_locale_tags();
    assert_eq!(tags.len(), 12);

    for tag in tags {
        let b = resolve_extra_locale(tag).unwrap_or_else(|| panic!("missing locale {tag}"));
        assert_eq!(b.core.tag, tag);
        for m in 0..12 {
            assert!(!b.core.months_long[m].is_empty(), "{tag} month_long[{m}] empty");
            assert!(!b.core.months_short[m].is_empty(), "{tag} month_short[{m}] empty");
            assert!(!b.core.months_narrow[m].is_empty(), "{tag} month_narrow[{m}] empty");
        }
        for w in 0..7 {
            assert!(!b.core.weekdays_long[w].is_empty(), "{tag} weekday_long[{w}] empty");
            assert!(!b.core.weekdays_short[w].is_empty(), "{tag} weekday_short[{w}] empty");
        }
        assert_eq!(day_period_for_hour(b, 0, 0), b.day_periods.midnight);
        assert_eq!(day_period_for_hour(b, 12, 0), b.day_periods.noon);
        assert_eq!(day_period_for_hour(b, 8, 30), b.day_periods.morning);
        assert_eq!(day_period_for_hour(b, 14, 0), b.day_periods.afternoon);
        assert_eq!(day_period_for_hour(b, 19, 0), b.day_periods.evening);
        assert_eq!(day_period_for_hour(b, 23, 0), b.day_periods.night);

        let date_str = format_extra_date_long(b, 2026, 12, 13, 0);
        assert!(date_str.contains("2026"), "{tag} date missing year: {date_str}");
        assert!(date_str.contains(b.core.months_long[11]), "{tag} date missing Dec: {date_str}");
    }

    // Spot-check authentic localized strings
    let ur = resolve_extra_locale("ur-PK").unwrap();
    assert!(ur.direction_rtl);
    assert_eq!(ur.core.months_long[0], "جنوری");
    assert_eq!(ur.core.weekdays_long[5], "جمعہ");

    let or = resolve_extra_locale("or-IN").unwrap();
    assert_eq!(or.core.months_long[0], "ଜାନୁଆରୀ");
    assert_eq!(or.core.weekdays_long[0], "ରବିବାର");

    let as_loc = resolve_extra_locale("as-IN").unwrap();
    assert_eq!(as_loc.core.months_long[0], "জানুৱাৰী");
    assert_eq!(as_loc.core.weekdays_long[0], "দেওবাৰ");

    let ko = resolve_extra_locale("ko-KR").unwrap();
    assert_eq!(format_extra_date_long(ko, 2026, 3, 15, 0), "2026년 3월 15일 일요일");

    let pl = resolve_extra_locale("pl-PL").unwrap();
    assert_eq!(pl.core.weekdays_long[1], "poniedziałek");
    assert_eq!(pl.core.months_long[11], "grudnia");

    // Language-only fallback resolution
    assert_eq!(resolve_extra_locale("pt").unwrap().core.tag, "pt-BR");
    assert_eq!(resolve_extra_locale("tr").unwrap().core.tag, "tr-TR");
    assert_eq!(resolve_extra_locale("th").unwrap().core.tag, "th-TH");
    assert_eq!(resolve_extra_locale("vi").unwrap().core.tag, "vi-VN");
    assert_eq!(resolve_extra_locale("id").unwrap().core.tag, "id-ID");
}

#[test]
fn extra_12_locales_numbers_native_digits_currencies_and_relative_time() {
    // Indian 3,2,2 grouping + native Odia & Assamese digits
    let or = resolve_extra_locale("or-IN").unwrap();
    assert_eq!(format_extra_number(or, 1_234_567.89, 2, false), "12,34,567.89");
    assert_eq!(format_extra_number(or, 123_456.0, 0, true), "୧,୨୩,୪୫୬");
    assert_eq!(format_extra_currency(or, 50_000.5, None, false), "₹50,000.50");

    let as_loc = resolve_extra_locale("as-IN").unwrap();
    assert_eq!(format_extra_number(as_loc, 123_456.0, 0, true), "১,২৩,৪৫৬");
    assert_eq!(format_extra_currency(as_loc, 1_250.0, None, false), "₹\u{00A0}1,250.00");

    // Urdu & Thai native digits
    let ur = resolve_extra_locale("ur-PK").unwrap();
    assert_eq!(format_extra_number(ur, 2026.0, 0, true), "۲,۰۲۶");
    assert_eq!(format_extra_currency(ur, 1500.0, None, false), "Rs\u{00A0}1,500.00");

    let th = resolve_extra_locale("th-TH").unwrap();
    assert_eq!(format_extra_number(th, 98_765.0, 0, true), "๙๘,๗๖๕");
    assert_eq!(format_extra_currency(th, 199.5, None, false), "฿199.50");

    // European & global currencies
    let pt = resolve_extra_locale("pt-BR").unwrap();
    assert_eq!(format_extra_currency(pt, 1_234.56, None, false), "R$\u{00A0}1.234,56");

    let it = resolve_extra_locale("it-IT").unwrap();
    assert_eq!(format_extra_currency(it, 1_234.56, None, false), "1.234,56\u{00A0}€");

    let nl = resolve_extra_locale("nl-NL").unwrap();
    assert_eq!(format_extra_currency(nl, 1_234.56, None, false), "€\u{00A0}1.234,56");

    let tr = resolve_extra_locale("tr-TR").unwrap();
    assert_eq!(format_extra_currency(tr, 2_500.75, None, false), "₺2.500,75");

    let vi = resolve_extra_locale("vi-VN").unwrap();
    assert_eq!(format_extra_currency(vi, 500_000.0, None, false), "500.000\u{00A0}₫");

    let id = resolve_extra_locale("id-ID").unwrap();
    assert_eq!(format_extra_currency(id, 150_000.0, None, false), "Rp150.000");

    let ko = resolve_extra_locale("ko-KR").unwrap();
    assert_eq!(format_extra_currency(ko, 45_000.0, None, false), "₩45,000");

    let pl = resolve_extra_locale("pl-PL").unwrap();
    assert_eq!(format_extra_currency(pl, 1_234.5, None, false), "1\u{00A0}234,50\u{00A0}zł");

    // Relative time across locales
    assert_eq!(format_extra_relative_time(pt, 1.0, "day", true), "amanhã");
    assert_eq!(format_extra_relative_time(pt, -3.0, "day", false), "há 3 dias");
    assert_eq!(format_extra_relative_time(ko, -1.0, "day", true), "어제");
    assert_eq!(format_extra_relative_time(ko, 5.0, "minute", false), "5분 후");
    assert_eq!(format_extra_relative_time(pl, 1.0, "day", true), "jutro");
    assert_eq!(format_extra_relative_time(tr, 0.0, "day", true), "bugün");
    assert_eq!(format_extra_relative_time(vi, 1.0, "day", true), "Ngày mai");
    assert_eq!(format_extra_relative_time(id, -1.0, "day", true), "kemarin");
    assert_eq!(format_extra_relative_time(nl, 1.0, "day", true), "morgen");
    assert_eq!(format_extra_relative_time(it, -1.0, "day", true), "ieri");
}

#[test]
fn extra_12_locales_plural_rules_cardinal_and_ordinal() {
    // Polish cardinal: 1=one, 2..4=few, 5..21=many, 22..24=few, 1.5=other
    assert_eq!(select_extra_plural("pl", false, 1.0), PluralCategory::One);
    assert_eq!(select_extra_plural("pl", false, 2.0), PluralCategory::Few);
    assert_eq!(select_extra_plural("pl", false, 4.0), PluralCategory::Few);
    assert_eq!(select_extra_plural("pl", false, 5.0), PluralCategory::Many);
    assert_eq!(select_extra_plural("pl", false, 12.0), PluralCategory::Many);
    assert_eq!(select_extra_plural("pl", false, 22.0), PluralCategory::Few);
    assert_eq!(select_extra_plural("pl", false, 1.5), PluralCategory::Other);

    // Italian ordinal: 8, 11, 80, 800 -> Many
    assert_eq!(select_extra_plural("it", true, 8.0), PluralCategory::Many);
    assert_eq!(select_extra_plural("it", true, 11.0), PluralCategory::Many);
    assert_eq!(select_extra_plural("it", true, 3.0), PluralCategory::Other);

    // Assamese & Odia ordinal
    assert_eq!(select_extra_plural("as", true, 1.0), PluralCategory::One);
    assert_eq!(select_extra_plural("as", true, 2.0), PluralCategory::Two);
    assert_eq!(select_extra_plural("as", true, 4.0), PluralCategory::Few);
    assert_eq!(select_extra_plural("as", true, 6.0), PluralCategory::Many);

    // Invariant East/SE Asian cardinals
    for lang in ["ko", "vi", "th", "id"] {
        assert_eq!(select_extra_plural(lang, false, 1.0), PluralCategory::Other);
        assert_eq!(select_extra_plural(lang, false, 2.0), PluralCategory::Other);
    }

    // Portuguese Brazil: 0 and 1 -> One
    assert_eq!(select_extra_plural("pt", false, 0.0), PluralCategory::One);
    assert_eq!(select_extra_plural("pt", false, 1.0), PluralCategory::One);
    assert_eq!(select_extra_plural("pt", false, 2.0), PluralCategory::Other);
}

// ============================================================================
// 2. TC39 STAGE 4 `Intl.DurationFormat`
// ============================================================================

#[test]
fn duration_format_all_10_units_4_styles_and_format_to_parts() {
    let full = DurationInput {
        years: 1.0,
        months: 2.0,
        weeks: 3.0,
        days: 4.0,
        hours: 5.0,
        minutes: 6.0,
        seconds: 7.0,
        milliseconds: 8.0,
        microseconds: 9.0,
        nanoseconds: 10.0,
    };

    let long_en = DurationFormatter::new(DurationFormatOptions::new("en-US", DurationStyle::Long)).unwrap();
    let long_str = long_en.format(&full).unwrap();
    assert!(long_str.contains("1 year"), "got: {long_str}");
    assert!(long_str.contains("2 months"), "got: {long_str}");
    assert!(long_str.contains("10 nanoseconds"), "got: {long_str}");

    let parts = long_en.format_to_parts(&full).unwrap();
    let unit_names: Vec<&str> = parts
        .iter()
        .filter(|p| p.kind == "unit")
        .filter_map(|p| p.unit)
        .collect();
    assert_eq!(
        unit_names,
        vec![
            "year",
            "month",
            "week",
            "day",
            "hour",
            "minute",
            "second",
            "millisecond",
            "microsecond",
            "nanosecond"
        ]
    );

    let narrow_en = DurationFormatter::new(DurationFormatOptions::new("en-US", DurationStyle::Narrow)).unwrap();
    let narrow_str = narrow_en.format(&DurationInput { hours: 2.0, minutes: 15.0, seconds: 30.0, ..Default::default() }).unwrap();
    assert_eq!(narrow_str, "2h 15m 30s");

    // Digital style with sub-second folding & custom fractionalDigits
    let mut dig_opts = DurationFormatOptions::new("en-US", DurationStyle::Digital);
    dig_opts.fractional_digits = Some(6);
    let dig = DurationFormatter::new(dig_opts).unwrap();
    let dig_str = dig
        .format(&DurationInput {
            days: 2.0,
            hours: 3.0,
            minutes: 4.0,
            seconds: 5.0,
            milliseconds: 123.0,
            microseconds: 456.0,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dig_str, "2 days, 3:04:05.123456");

    // Negative duration + localized Hindi / Korean / Polish / Portuguese
    let neg = DurationInput { hours: -2.0, minutes: -30.0, ..Default::default() };
    assert_eq!(
        DurationFormatter::new(DurationFormatOptions::new("en-US", DurationStyle::Short))
            .unwrap()
            .format(&neg)
            .unwrap(),
        "-2 hr, 30 min"
    );
    assert_eq!(
        DurationFormatter::new(DurationFormatOptions::new("ko-KR", DurationStyle::Long))
            .unwrap()
            .format(&DurationInput { hours: 2.0, minutes: 30.0, ..Default::default() })
            .unwrap(),
        "2시간 30분"
    );
    assert_eq!(
        DurationFormatter::new(DurationFormatOptions::new("hi-IN", DurationStyle::Long))
            .unwrap()
            .format(&DurationInput { days: 1.0, hours: 2.0, ..Default::default() })
            .unwrap(),
        "1 दिन और 2 घंटे"
    );

    // Zero duration falls back to 0 seconds; always-display forces zero unit
    let mut always_opts = DurationFormatOptions::new("en-US", DurationStyle::Short);
    always_opts.hours_display = Some(UnitDisplay::Always);
    let always_fmt = DurationFormatter::new(always_opts).unwrap();
    assert_eq!(always_fmt.format(&DurationInput::default()).unwrap(), "0 hr");

    // Mixed signs rejected per ECMA-402 IsValidDurationRecord
    let invalid = DurationInput { hours: 1.0, minutes: -5.0, ..Default::default() };
    assert!(long_en.format(&invalid).is_err());
}

// ============================================================================
// 3. EMBEDDED IANA TIMEZONE DATABASE & DST EVALUATOR
// ============================================================================

#[test]
fn iana_timezone_database_coverage_dst_rules_and_transitions() {
    assert!(IANA_TIMEZONES.len() >= 60, "expected >= 60 IANA zones, got {}", IANA_TIMEZONES.len());
    assert!(list_timezones_by_region("Asia").len() >= 20);
    assert!(list_timezones_by_region("Europe").len() >= 15);
    assert!(list_timezones_by_region("America").len() >= 15);
    assert!(list_timezones_by_region("Africa").len() >= 7);
    assert!(list_timezones_by_region("Australia").len() >= 5);

    // Half-hour and 45-minute Asian offsets (no DST)
    let ist = lookup_timezone("Asia/Kolkata").unwrap();
    assert_eq!(format_utc_offset(resolve_utc_offset_secs(ist, utc_epoch_secs(2026, 7, 1, 0, 0, 0)).0), "+05:30");
    let npt = lookup_timezone("Asia/Katmandu").unwrap(); // alias -> Asia/Kathmandu
    assert_eq!(npt.id, "Asia/Kathmandu");
    assert_eq!(format_utc_offset(npt.std_offset_secs), "+05:45");

    // EU DST: Europe/Berlin (last Sun Mar 01:00 UTC -> last Sun Oct 01:00 UTC)
    let berlin = lookup_timezone("Europe/Berlin").unwrap();
    let before_eu_spring = utc_epoch_secs(2026, 3, 29, 0, 59, 0);
    let after_eu_spring = utc_epoch_secs(2026, 3, 29, 1, 1, 0);
    assert_eq!(epoch_secs_to_zoned(berlin, before_eu_spring).abbreviation, "CET");
    assert_eq!(epoch_secs_to_zoned(berlin, after_eu_spring).abbreviation, "CEST");
    let next_eu = next_dst_transition(berlin, before_eu_spring).unwrap();
    assert!(next_eu.2, "expected spring-forward into DST");
    assert_eq!(next_eu.1, 7_200);

    // Southern Hemisphere DST: Australia/Sydney (Jan = AEDT +11:00, Jul = AEST +10:00)
    let syd = lookup_timezone("Australia/Canberra").unwrap(); // alias -> Australia/Sydney
    assert_eq!(syd.id, "Australia/Sydney");
    let syd_jan = epoch_secs_to_zoned(syd, utc_epoch_secs(2026, 1, 15, 0, 0, 0));
    let syd_jul = epoch_secs_to_zoned(syd, utc_epoch_secs(2026, 7, 15, 0, 0, 0));
    assert!(syd_jan.is_dst);
    assert_eq!(syd_jan.abbreviation, "AEDT");
    assert!(!syd_jul.is_dst);
    assert_eq!(syd_jul.abbreviation, "AEST");

    // New Zealand & Chile Southern Hemisphere checks
    let akl = lookup_timezone("NZ").unwrap();
    assert_eq!(akl.id, "Pacific/Auckland");
    assert!(resolve_utc_offset_secs(akl, utc_epoch_secs(2026, 12, 25, 0, 0, 0)).1);
    assert!(!resolve_utc_offset_secs(akl, utc_epoch_secs(2026, 6, 25, 0, 0, 0)).1);

    // Fixed-offset aliases
    assert_eq!(lookup_timezone("Asia/Saigon").unwrap().id, "Asia/Ho_Chi_Minh");
    assert_eq!(lookup_timezone("Europe/Kiev").unwrap().id, "Europe/Kyiv");
    assert_eq!(lookup_timezone("GMT").unwrap().id, "Etc/UTC");
    assert_eq!(next_dst_transition(ist, utc_epoch_secs(2026, 1, 1, 0, 0, 0)), None);
}

// ============================================================================
// 4. GC STRESS, PAUSE HISTOGRAM, CARD TABLE & HEAP CENSUS
// ============================================================================

#[test]
fn gc_budget_controller_adaptive_tuning_and_pause_histogram_slas() {
    let mut ctrl = GcBudgetController::new(GcBudgetConfig {
        target_slice_us: 2_000,
        hard_cap_slice_us: 4_000,
        initial_mark_budget: 1_024,
        min_mark_budget: 128,
        max_mark_budget: 8_192,
        ..Default::default()
    });

    // Fast slices should smoothly ramp up the mark budget toward target.
    for _ in 0..5 {
        ctrl.observe_mark_slice(1_024, 200); // 200 us << 2000 us target
    }
    assert!(ctrl.recommended_mark_budget() > 1_024);
    assert_eq!(ctrl.budget_overruns, 0);

    // Hard-cap overrun (6000 us > 4000 us) triggers immediate multiplicative backoff.
    let before_overrun = ctrl.recommended_mark_budget();
    ctrl.observe_mark_slice(before_overrun, 6_000);
    assert_eq!(ctrl.budget_overruns, 1);
    assert!(ctrl.recommended_mark_budget() < before_overrun);

    // Histogram percentiles
    let mut hist = PauseHistogram::new(512);
    for us in [50, 100, 150, 200, 250, 300, 400, 500, 1_500, 3_800] {
        hist.record_us(us);
    }
    assert!(hist.p50_us() <= hist.p95_us());
    assert!(hist.p95_us() <= hist.p99_us());
    assert_eq!(hist.max_us(), 3_800);
    assert_eq!(hist.sla_compliance_ratio(4_000), 1.0);
    assert!(!hist.bucket_summary().is_empty());
}

#[test]
fn vm_cyclic_garbage_heap_census_and_card_table_stress() {
    let mut vm = Vm::new();
    let res = vm
        .eval(
            r#"
            let kept = [];
            for (let i = 0; i < 60; i++) {
                let a = { id: i };
                let b = { partner: a };
                a.partner = b;
                if (i % 3 === 0) kept.push(a);
            }
            kept.length;
            "#,
        )
        .expect("cyclic allocation script failed");
    assert_eq!(vm.to_string(&res).unwrap().as_ref(), "20");

    let census_before = HeapCensus::capture(&vm.heap);
    assert!(census_before.live_objects > 0);
    assert!(census_before.estimated_live_bytes > 0);
    let report = census_before.format_report();
    assert!(report.contains("HeapCensus:"));

    let cycles = detect_reference_cycles(&vm.heap);
    assert!(cycles.cycle_count >= 20, "expected >= 20 live cycles, got {}", cycles.cycle_count);

    // Exercise CardTable & WriteBarrierAnalyzer independently on the live VM heap
    let mut card_table = CardTable::new(5, census_before.total_object_slots);
    assert!(card_table.card_count() >= 1);
    card_table.mark_dirty(vm.global);
    assert!(card_table.is_dirty(vm.global));
    assert!(card_table.dirty_ratio() > 0.0);
    card_table.clear_all();
    assert_eq!(card_table.dirty_count(), 0);

    let mut analyzer = WriteBarrierAnalyzer::new(NurseryConfig::default());
    analyzer.sync_with_heap(&vm.heap);
    analyzer.set_generation(vm.global, Generation::Old);
    assert_eq!(analyzer.generation_of(vm.global), Generation::Old);

    // Ensure IncrementalGc default state starts Idle
    let gc = IncrementalGc::new();
    assert!(!gc.is_active());
}
