//! Comprehensive tests for Phase 3: Multi-Locale CLDR `Intl` (18 locales incl. Indian locales)
//! and Incremental Tri-Color Mark-Sweep GC (bounded slices, write barrier, ephemerons).

use crate::gc::GcPhase;
use crate::vm::Vm;

fn eval_str(src: &str) -> String {
    let mut vm = Vm::new();
    let val = vm.eval(src).unwrap_or_else(|e| panic!("eval failed: {e}\n{src}"));
    vm.to_string(&val).map(|s| s.to_string()).unwrap_or_else(|_| format!("{val:?}"))
}

#[test]
fn intl_indian_number_format_lakh_crore_currency_and_scripts() {
    let out = eval_str(
        r#"
        JSON.stringify({
            enIn: new Intl.NumberFormat('en-IN').format(1234567.89),
            hiIn: new Intl.NumberFormat('hi-IN', { style: 'currency', currency: 'INR' }).format(1234567.5),
            hiDeva: new Intl.NumberFormat('hi-IN-u-nu-deva').format(123456),
            bnIn: new Intl.NumberFormat('bn-IN').format(123456),
            enInCompact: new Intl.NumberFormat('en-IN', { notation: 'compact' }).format(1250000),
            enInCrore: new Intl.NumberFormat('en-IN', { notation: 'compact' }).format(25000000),
            hiCompactLong: new Intl.NumberFormat('hi-IN', { notation: 'compact', compactDisplay: 'long' }).format(500000),
            enUs: new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(1234567.89),
            deDe: new Intl.NumberFormat('de-DE', { style: 'currency', currency: 'EUR' }).format(1234.5),
            unitKm: new Intl.NumberFormat('en-US', { style: 'unit', unit: 'kilometer', unitDisplay: 'short' }).format(42),
            parts: new Intl.NumberFormat('en-IN', { style: 'currency', currency: 'INR' }).formatToParts(123456).map(p => p.type + ':' + p.value).join('|')
        });
        "#,
    );
    assert!(out.contains(r#""enIn":"12,34,567.89""#), "got: {out}");
    assert!(out.contains(r#""hiIn":"₹12,34,567.50""#), "got: {out}");
    assert!(out.contains(r#""hiDeva":"१,२३,४५६""#), "got: {out}");
    assert!(out.contains(r#""bnIn":"১,২৩,৪৫৬""#), "got: {out}");
    assert!(out.contains(r#""enInCompact":"12.5L""#), "got: {out}");
    assert!(out.contains(r#""enInCrore":"2.5Cr""#), "got: {out}");
    assert!(out.contains(r#""hiCompactLong":"5 लाख""#), "got: {out}");
    assert!(out.contains(r#""enUs":"$1,234,567.89""#), "got: {out}");
    assert!(out.contains(r#""unitKm":"42 km""#), "got: {out}");
    assert!(out.contains(r#"currency:₹|integer:1|group:,|integer:23|group:,|integer:456"#), "got: {out}");
}

#[test]
fn intl_datetime_multilocale_and_timezone_ist() {
    let out = eval_str(
        r#"
        const d = Date.UTC(2026, 11, 13, 10, 30, 0); // 2026-12-13 10:30:00 UTC = 16:00 IST (Sunday)
        JSON.stringify({
            hiDate: new Intl.DateTimeFormat('hi-IN', { dateStyle: 'full', timeZone: 'Asia/Kolkata' }).format(d),
            hiTime: new Intl.DateTimeFormat('hi-IN', { timeStyle: 'short', timeZone: 'Asia/Kolkata' }).format(d),
            taDate: new Intl.DateTimeFormat('ta-IN', { month: 'long', day: 'numeric', year: 'numeric', timeZone: 'UTC' }).format(d),
            jaDate: new Intl.DateTimeFormat('ja-JP', { dateStyle: 'long', timeZone: 'UTC' }).format(d),
            frDate: new Intl.DateTimeFormat('fr-FR', { weekday: 'long', day: 'numeric', month: 'long', timeZone: 'UTC' }).format(d),
            partsCount: new Intl.DateTimeFormat('en-US', { year: 'numeric', month: 'long', day: 'numeric', timeZone: 'UTC' }).formatToParts(d).length
        });
        "#,
    );
    assert!(out.contains("रविवार"), "Hindi Sunday missing: {out}");
    assert!(out.contains("दिसंबर"), "Hindi December missing: {out}");
    assert!(out.contains("4:00 pm"), "IST +05:30 offset missing: {out}");
    assert!(out.contains("டிசம்பர்"), "Tamil December missing: {out}");
    assert!(out.contains("2026年12月13日"), "Japanese date missing: {out}");
    assert!(out.contains("dimanche"), "French Sunday missing: {out}");
    assert!(out.contains(r#""partsCount":5"#), "formatToParts mismatch: {out}");
}

#[test]
fn intl_plural_rules_collator_relative_list_display_segmenter_and_locale() {
    let out = eval_str(
        r#"
        const prAr = new Intl.PluralRules('ar-SA');
        const prRu = new Intl.PluralRules('ru-RU');
        const prHi = new Intl.PluralRules('hi-IN');
        const prEnOrd = new Intl.PluralRules('en-US', { type: 'ordinal' });
        const colNum = new Intl.Collator('en-US', { numeric: true });
        const colBase = new Intl.Collator('fr-FR', { sensitivity: 'base' });
        const rtfHi = new Intl.RelativeTimeFormat('hi-IN', { numeric: 'auto' });
        const rtfFr = new Intl.RelativeTimeFormat('fr-FR', { numeric: 'auto' });
        const lfHi = new Intl.ListFormat('hi-IN', { type: 'conjunction' });
        const dnHi = new Intl.DisplayNames('hi-IN', { type: 'region' });
        const segG = new Intl.Segmenter('hi-IN', { granularity: 'grapheme' });
        const segW = new Intl.Segmenter('en-US', { granularity: 'word' });
        const loc = new Intl.Locale('hi-u-nu-deva');
        JSON.stringify({
            arPlurals: [0, 1, 2, 5, 15, 100].map(n => prAr.select(n)).join(','),
            ruPlurals: [1, 2, 5, 21, 22, 25].map(n => prRu.select(n)).join(','),
            hiPlurals: [0, 1, 2].map(n => prHi.select(n)).join(','),
            enOrd: [1, 2, 3, 4, 11, 21].map(n => prEnOrd.select(n)).join(','),
            sorted: ['item10', 'item2', 'item1'].sort((a, b) => colNum.compare(a, b)).join(','),
            accentEq: colBase.compare('café', 'CAFE'),
            hiTomorrow: rtfHi.format(1, 'day'),
            hiAgo: rtfHi.format(-3, 'day'),
            frTomorrow: rtfFr.format(1, 'day'),
            hiList: lfHi.format(['दिल्ली', 'मुंबई', 'बेंगलुरु']),
            hiIndia: dnHi.of('IN'),
            devaClusters: Array.from(segG.segment('नमस्ते')).length,
            flagCluster: Array.from(segG.segment('🇮🇳')).length,
            words: Array.from(segW.segment('Hello, world!')).filter(s => s.isWordLike).map(s => s.segment).join('|'),
            locMax: loc.maximize().baseName,
            locMin: loc.maximize().minimize().baseName,
            canon: Intl.getCanonicalLocales(['hi_in', 'en_us', 'HI-IN']).join(','),
            supported: Intl.NumberFormat.supportedLocalesOf(['hi-IN', 'ta-IN', 'xx-ZZ']).join(',')
        });
        "#,
    );
    assert!(out.contains(r#""arPlurals":"zero,one,two,few,many,other""#), "got: {out}");
    assert!(out.contains(r#""ruPlurals":"one,few,many,one,few,many""#), "got: {out}");
    assert!(out.contains(r#""hiPlurals":"one,one,other""#), "got: {out}");
    assert!(out.contains(r#""enOrd":"one,two,few,other,other,one""#), "got: {out}");
    assert!(out.contains(r#""sorted":"item1,item2,item10""#), "got: {out}");
    assert!(out.contains(r#""accentEq":0"#), "got: {out}");
    assert!(out.contains(r#""hiTomorrow":"आने वाला कल""#), "got: {out}");
    assert!(out.contains(r#""hiAgo":"3 दिन पहले""#), "got: {out}");
    assert!(out.contains(r#""frTomorrow":"demain""#), "got: {out}");
    assert!(out.contains(r#""hiList":"दिल्ली, मुंबई और बेंगलुरु""#), "got: {out}");
    assert!(out.contains(r#""hiIndia":"भारत""#), "got: {out}");
    // "नमस्ते" = न, म, स्ते -> 3 grapheme clusters!
    assert!(out.contains(r#""devaClusters":3"#), "got: {out}");
    assert!(out.contains(r#""flagCluster":1"#), "got: {out}");
    assert!(out.contains(r#""words":"Hello|world""#), "got: {out}");
    assert!(out.contains(r#""locMax":"hi-Deva-IN""#), "got: {out}");
    assert!(out.contains(r#""locMin":"hi""#), "got: {out}");
    assert!(out.contains(r#""canon":"hi-IN,en-US""#), "got: {out}");
    assert!(out.contains(r#""supported":"hi-IN,ta-IN""#), "got: {out}");
}

#[test]
fn incremental_tricolor_gc_collects_across_bounded_slices_with_write_barrier() {
    let mut vm = Vm::new();
    // Allocate a graph of 12,000 temporary garbage objects + 200 live rooted objects + WeakMap.
    vm.eval(
        r#"
        globalThis.live = [];
        globalThis.wm = new WeakMap();
        for (let i = 0; i < 200; i++) {
            const obj = { id: i, nested: { v: i * 2 } };
            globalThis.live.push(obj);
            globalThis.wm.set(obj, { payload: i * 10 });
        }
        for (let i = 0; i < 12000; i++) {
            const dead = { a: i, b: [i, i + 1] };
            globalThis.wm.set(dead, { shouldBeReclaimed: true });
        }
        "#,
    )
    .expect("setup ok");

    // Step incremental GC in small 512-object mark slices & 1024-slot sweep slices,
    // mutating a live object mid-marking to exercise the Dijkstra write barrier!
    let mut steps = 0;
    let mut mutated = false;
    loop {
        let done = vm.gc_step(512, 1024);
        steps += 1;
        if !mutated && vm.gc.phase == GcPhase::Marking {
            vm.eval("globalThis.live[0].freshChild = { kept: 777 };").expect("mid-mark write");
            mutated = true;
        }
        if done || steps > 500 {
            break;
        }
    }

    let stats = vm.gc_stats();
    assert_eq!(vm.gc.phase, GcPhase::Idle);
    assert!(stats.completed_cycles >= 1, "expected completed cycle: {stats:?}");
    assert!(stats.incremental_mark_slices >= 2, "expected multi-slice mark: {stats:?}");
    assert!(stats.incremental_sweep_slices >= 2, "expected multi-slice sweep: {stats:?}");
    assert!(stats.total_objects_freed >= 10_000, "expected dead objects freed: {stats:?}");

    // Verify all live objects, WeakMap entries, and mid-mark newly attached child survived intact!
    let check = vm
        .eval("globalThis.live.length + ':' + globalThis.live[199].nested.v + ':' + globalThis.wm.get(globalThis.live[50]).payload + ':' + globalThis.live[0].freshChild.kept")
        .expect("verify ok");
    assert_eq!(vm.to_string(&check).unwrap().as_ref(), "200:398:500:777");
}
