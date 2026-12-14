//! Integration tests for Phase 6/10 Part B (`E-13..E-17`):
//! - E-13: Annex B Legacy Web Compatibility
//! - E-14: IEEE 754-2008 Binary16 (`Float16`, `Math.f16round`, `Float16ArrayBuffer`)
//! - E-15: RegExp `/v` Unicode Sets & ES2025 `RegExp.escape`
//! - E-16: ES2025/2026 Built-Ins (`Math.sumPrecise`, `Promise.try`, `Error.isError`,
//!         `Object.groupBy`, `Map.groupBy`, `Array.fromAsync`)
//! - E-17: Unicode Identifiers, Strict-Mode Audit, Early Errors & Conformance Suite

use std::collections::{BTreeMap, HashSet};

use priti12::es_conformance::{
    AnnexBDateYear, AnnexBHoistDecision, AnnexBHtmlParser, AnnexBStringHtmlMethods,
    ArrayFromAsyncCollector, AsyncIteratorStep, BlockFunctionDecl, BlockHoistRuntime,
    BlockLevelFunctionHoister, ClassCheckUnit, ConformanceValue, DataViewFloat16,
    DuplicateNamedGroupValidator, EarlyErrorChecker, EarlyErrorKind, Endianness,
    ErrorBrandKind, ErrorIsErrorClassifier, EsConformanceSuite, EsIdentifierValidator,
    EscapeContext, ExactSuperAccumulator, Float16, Float16ArrayBuffer, FunctionCheckUnit,
    GroupByError, HoistScopeKind, HtmlCommentKind, IdentifierError, LegacyNumericResult,
    MathSumPrecise, NamedGroupError, ObjectGroupByEngine, OctalDecodeError, OctalEscapeDecoder,
    PrivateElementDecl, PrivateElementKind, PromiseState, PromiseTryCoordinator,
    PromiseTryOutcome, RealmId, RegExpEscape, ScopeCheckUnit, ShewchukExpansion,
    StrictModeAudit, SumPreciseError, UnicodeSetError, UnicodeSetEvaluator, f16_bits_to_f64,
    f64_to_f16_bits, math_f16round,
};

// ============================================================================
// E-13: Annex B Legacy Web Compatibility
// ============================================================================

#[test]
fn e13_annex_b_string_html_methods_and_escaping() {
    assert_eq!(
        AnnexBStringHtmlMethods::anchor("hello", "sec\"1\""),
        "<a name=\"sec&quot;1&quot;\">hello</a>"
    );
    assert_eq!(AnnexBStringHtmlMethods::big("x"), "<big>x</big>");
    assert_eq!(AnnexBStringHtmlMethods::blink("x"), "<blink>x</blink>");
    assert_eq!(AnnexBStringHtmlMethods::bold("x"), "<b>x</b>");
    assert_eq!(AnnexBStringHtmlMethods::fixed("x"), "<tt>x</tt>");
    assert_eq!(
        AnnexBStringHtmlMethods::fontcolor("hi", "\"red\""),
        "<font color=\"&quot;red&quot;\">hi</font>"
    );
    assert_eq!(
        AnnexBStringHtmlMethods::fontsize("hi", "7"),
        "<font size=\"7\">hi</font>"
    );
    assert_eq!(AnnexBStringHtmlMethods::italics("x"), "<i>x</i>");
    assert_eq!(
        AnnexBStringHtmlMethods::link("go", "https://a.test/?q=\"1\""),
        "<a href=\"https://a.test/?q=&quot;1&quot;\">go</a>"
    );
    assert_eq!(AnnexBStringHtmlMethods::small("x"), "<small>x</small>");
    assert_eq!(AnnexBStringHtmlMethods::strike("x"), "<strike>x</strike>");
    assert_eq!(AnnexBStringHtmlMethods::sub("2"), "<sub>2</sub>");
    assert_eq!(AnnexBStringHtmlMethods::sup("n"), "<sup>n</sup>");
}

#[test]
fn e13_annex_b_escape_unescape_and_substr() {
    let encoded = AnnexBStringHtmlMethods::escape("abc 123@*_+-./\u{00E9}\u{1234}");
    assert_eq!(encoded, "abc%20123@*_+-./%E9%u1234");
    assert_eq!(
        AnnexBStringHtmlMethods::unescape(&encoded),
        "abc 123@*_+-./\u{00E9}\u{1234}"
    );
    // Invalid escape sequences are left intact by Annex B unescape.
    assert_eq!(AnnexBStringHtmlMethods::unescape("%ZZ%u12G4"), "%ZZ%u12G4");

    assert_eq!(
        AnnexBStringHtmlMethods::substr("Mozilla", -3.0, Some(2.0)),
        "ll"
    );
    assert_eq!(AnnexBStringHtmlMethods::substr("Mozilla", 1.0, Some(2.0)), "oz");
    assert_eq!(AnnexBStringHtmlMethods::substr("Mozilla", 2.0, None), "zilla");
}

#[test]
fn e13_annex_b_html_comments_script_vs_module() {
    let script_src = "let x = 1; <!-- trailing html open comment\n  --> leading html close comment\nlet y = 2;";
    let script_res = AnnexBHtmlParser::script().scan(script_src);
    assert!(script_res.diagnostics.is_empty());
    assert_eq!(script_res.comments.len(), 2);
    assert_eq!(script_res.comments[0].kind, HtmlCommentKind::SingleLineOpen);
    assert_eq!(script_res.comments[1].kind, HtmlCommentKind::SingleLineClose);
    assert!(script_res.stripped_source.contains("let x = 1;"));
    assert!(script_res.stripped_source.contains("let y = 2;"));
    assert!(!script_res.stripped_source.contains("trailing html"));

    // Modules forbid HTML-like comments per ES2025 §B.1.1.
    let mod_res = AnnexBHtmlParser::module().scan("<!-- forbidden in module\nexport const a = 1;");
    assert!(!mod_res.diagnostics.is_empty());
}

#[test]
fn e13_annex_b_legacy_octal_escapes_and_numeric_literals() {
    assert_eq!(
        OctalEscapeDecoder::decode_string_body("\\101\\0\\142\\377", EscapeContext::SloppyString),
        Ok("A\0b\u{00FF}".to_string())
    );
    assert_eq!(
        OctalEscapeDecoder::decode_string_body("\\8\\9", EscapeContext::SloppyString),
        Ok("89".to_string())
    );
    assert!(matches!(
        OctalEscapeDecoder::decode_string_body("\\01", EscapeContext::StrictString),
        Err(OctalDecodeError::LegacyOctalInStrictMode { .. })
    ));
    assert!(matches!(
        OctalEscapeDecoder::decode_string_body("\\01", EscapeContext::TemplateLiteral),
        Err(OctalDecodeError::LegacyOctalInTemplate { .. })
    ));
    assert_eq!(
        OctalEscapeDecoder::decode_string_body("\\0a", EscapeContext::StrictString),
        Ok("\0a".to_string())
    );

    // Legacy octal numeric literals vs non-octal decimal integer literals.
    assert_eq!(
        OctalEscapeDecoder::parse_numeric_literal("077", false),
        Ok(LegacyNumericResult::LegacyOctal(63.0))
    );
    assert_eq!(
        OctalEscapeDecoder::parse_numeric_literal("089", false),
        Ok(LegacyNumericResult::NonOctalDecimal(89.0))
    );
    assert!(OctalEscapeDecoder::parse_numeric_literal("077", true).is_err());
    assert!(OctalEscapeDecoder::parse_numeric_literal("089", true).is_err());
}

#[test]
fn e13_annex_b_date_get_year_set_year_to_gmt_string() {
    assert_eq!(AnnexBDateYear::get_year(0.0), 70.0);
    assert!(AnnexBDateYear::get_year(f64::NAN).is_nan());

    let t_1999 = AnnexBDateYear::set_year(0.0, 99.0);
    assert_eq!(AnnexBDateYear::get_year(t_1999), 99.0);
    assert_eq!(
        AnnexBDateYear::to_gmt_string(t_1999),
        "Fri, 01 Jan 1999 00:00:00 GMT"
    );

    let t_2025 = AnnexBDateYear::set_year(0.0, 2025.0);
    assert_eq!(AnnexBDateYear::get_year(t_2025), 125.0);
    assert_eq!(AnnexBDateYear::to_gmt_string(f64::NAN), "Invalid Date");
}

#[test]
fn e13_annex_b_block_level_function_hoisting() {
    let mut hoister = BlockLevelFunctionHoister::new();
    let fn_scope = hoister.add_scope(None, HoistScopeKind::Function, false);
    let blk_scope = hoister.add_scope(Some(fn_scope), HoistScopeKind::Block, false);
    hoister.add_block_function(blk_scope, "foo", "fn_foo_v1");

    // A second function blocked by a lexical `let bar` in the function scope.
    hoister.add_lexical(fn_scope, "bar");
    hoister.add_block_function(blk_scope, "bar", "fn_bar_blocked");

    let plan = hoister.analyze();
    let foo_decision = plan.decisions.iter().find(|d| {
        matches!(
            d,
            AnnexBHoistDecision::HoistAndAssignOnExecution { name, .. } if name == "foo"
        )
    });
    assert!(foo_decision.is_some());

    let bar_blocked = plan.decisions.iter().find(|d| {
        matches!(
            d,
            AnnexBHoistDecision::SuppressedLexicalConflict { name, .. } if name == "bar"
        )
    });
    assert!(bar_blocked.is_some());

    let mut rt = BlockHoistRuntime::new(plan, fn_scope);
    // Before block execution, var-hoisted `foo` is initialized to undefined (`None`).
    assert_eq!(rt.read_var("foo"), Some(&None));
    rt.enter_block(
        blk_scope,
        &[BlockFunctionDecl {
            name: "foo".to_string(),
            block_id: blk_scope,
            fn_tag: "fn_foo_v1".to_string(),
        }],
    );
    rt.execute_function_declaration(blk_scope, "foo");
    assert_eq!(
        rt.read_var("foo"),
        Some(&Some("fn_foo_v1".to_string()))
    );
}

// ============================================================================
// E-14: IEEE 754-2008 Binary16 Float16 & Float16ArrayBuffer
// ============================================================================

#[test]
fn e14_float16_ieee754_exact_values_zeros_infinities_nans() {
    assert_eq!(f64_to_f16_bits(0.0), 0x0000);
    assert_eq!(f64_to_f16_bits(-0.0), 0x8000);
    assert!(f16_bits_to_f64(0x8000).is_sign_negative());
    assert_eq!(f16_bits_to_f64(0x8000), 0.0);

    assert_eq!(f64_to_f16_bits(1.0), 0x3C00);
    assert_eq!(f64_to_f16_bits(-2.0), 0xC000);
    assert_eq!(f64_to_f16_bits(65504.0), 0x7BFF); // max finite binary16
    assert_eq!(f16_bits_to_f64(0x7BFF), 65504.0);

    // Overflow threshold: 65520.0 is midpoint between 65504 and 65536 (even=inf).
    assert_eq!(f64_to_f16_bits(65519.9999), 0x7BFF);
    assert_eq!(f64_to_f16_bits(65520.0), 0x7C00); // +Infinity
    assert_eq!(f64_to_f16_bits(-65520.0), 0xFC00); // -Infinity
    assert_eq!(f64_to_f16_bits(f64::INFINITY), 0x7C00);
    assert_eq!(f64_to_f16_bits(f64::NEG_INFINITY), 0xFC00);

    let nan_bits = f64_to_f16_bits(f64::NAN);
    assert_eq!(nan_bits, Float16::CANONICAL_NAN.0);
    assert!(f16_bits_to_f64(nan_bits).is_nan());
}

#[test]
fn e14_float16_subnormals_and_round_to_nearest_ties_to_even() {
    // Smallest positive subnormal: 2^-24
    let min_sub = 2.0_f64.powi(-24);
    assert_eq!(f64_to_f16_bits(min_sub), 0x0001);
    assert_eq!(f16_bits_to_f64(0x0001), min_sub);

    // Half of smallest subnormal (2^-25) ties to even -> 0x0000.
    assert_eq!(f64_to_f16_bits(2.0_f64.powi(-25)), 0x0000);
    // Slightly above 2^-25 rounds up to 0x0001.
    assert_eq!(f64_to_f16_bits(2.0_f64.powi(-25) * 1.0001), 0x0001);
    // 1.5 * 2^-24 ties to even -> 0x0002 (LSB 0).
    assert_eq!(f64_to_f16_bits(1.5 * min_sub), 0x0002);

    // Normal ties-to-even around 1.0 (ULP = 2^-10, half-ULP = 2^-11):
    // 1.0 has even significand -> tie rounds down to 1.0 (0x3C00).
    assert_eq!(f64_to_f16_bits(1.0 + 2.0_f64.powi(-11)), 0x3C00);
    // 1.0 + 2^-10 (0x3C01) has odd significand -> tie rounds up to 0x3C02.
    assert_eq!(
        f64_to_f16_bits(1.0 + 2.0_f64.powi(-10) + 2.0_f64.powi(-11)),
        0x3C02
    );

    // Math.f16round matches round-trip through binary16.
    assert_eq!(math_f16round(1.337), f16_bits_to_f64(f64_to_f16_bits(1.337)));
    assert!(math_f16round(-0.0).is_sign_negative());
}

#[test]
fn e14_float16_array_buffer_operations_and_sort_order() {
    let mut arr = Float16ArrayBuffer::from_f64_slice(&[
        f64::NAN,
        3.5,
        0.0,
        -0.0,
        f64::NEG_INFINITY,
        -1.5,
        f64::INFINITY,
    ]);
    arr.sort();

    assert_eq!(arr.get(0), Some(f64::NEG_INFINITY));
    assert_eq!(arr.get(1), Some(-1.5));
    // Spec: -0.0 must sort strictly before +0.0!
    assert_eq!(arr.get_bits(2), Some(0x8000));
    assert_eq!(arr.get_bits(3), Some(0x0000));
    assert_eq!(arr.get(4), Some(3.5));
    assert_eq!(arr.get(5), Some(f64::INFINITY));
    assert!(arr.get(6).unwrap().is_nan());

    // Subarray, slice, fill
    let sub = arr.subarray(1, Some(5));
    assert_eq!(sub.len(), 4);
    assert_eq!(sub.get(0), Some(-1.5));

    let mut sliced = arr.slice(0, Some(4));
    sliced.fill(2.0, 1, Some(3));
    assert_eq!(sliced.get(1), Some(2.0));
    assert_eq!(sliced.get(2), Some(2.0));
}

#[test]
fn e14_data_view_float16_endianness() {
    let mut buf = [0u8; 4];
    assert!(DataViewFloat16::set_float16(&mut buf, 0, 1.5, true));
    assert!(DataViewFloat16::set_float16(&mut buf, 2, -2.0, false));
    assert_eq!(DataViewFloat16::get_float16(&buf, 0, true), Some(1.5));
    assert_eq!(DataViewFloat16::get_float16(&buf, 2, false), Some(-2.0));
    // Out-of-bounds access returns None / false.
    assert_eq!(DataViewFloat16::get_float16(&buf, 3, true), None);

    let be_arr = Float16ArrayBuffer::with_endianness(2, Endianness::Big);
    assert_eq!(be_arr.byte_length(), 4);
}

// ============================================================================
// E-15: RegExp /v Unicode Sets & ES2025 RegExp.escape
// ============================================================================

#[test]
fn e15_regexp_v_unicode_set_union_intersection_subtraction() {
    let eval = UnicodeSetEvaluator::new();

    // Subtraction: lowercase ASCII letters minus vowels.
    let consonants = eval.eval_pattern("[[a-z]--[aeiou]]").unwrap();
    assert!(consonants.contains_char('b'));
    assert!(consonants.contains_char('z'));
    assert!(!consonants.contains_char('a'));
    assert!(!consonants.contains_char('e'));

    // Intersection: [a-f] && [d-z] => [d-f].
    let inter = eval.eval_pattern("[[a-f]&&[d-z]]").unwrap();
    assert!(inter.contains_char('d'));
    assert!(inter.contains_char('f'));
    assert!(!inter.contains_char('c'));
    assert!(!inter.contains_char('g'));

    // Nested Unicode property intersection: Greek letters minus alpha.
    let greek_no_alpha = eval
        .eval_pattern("[\\p{Script=Greek}--[\\u{03B1}]]")
        .unwrap();
    assert!(greek_no_alpha.contains_char('\u{03B2}'));
    assert!(!greek_no_alpha.contains_char('\u{03B1}'));
}

#[test]
fn e15_regexp_v_string_properties_and_negated_string_error() {
    let eval = UnicodeSetEvaluator::new();
    let set = eval.eval_pattern("[\\q{ch|ll|rr}]").unwrap();
    assert!(set.may_contain_strings());
    assert_eq!(set.matches_prefix("churro"), Some(2));
    assert_eq!(set.matches_prefix("llama"), Some(2));
    assert_eq!(set.matches_prefix("apple"), None);

    // ES2024 /v spec: negating a character class that may contain strings is a SyntaxError!
    let err = eval.eval_pattern("[^\\q{ab|cd}]");
    assert!(matches!(
        err,
        Err(UnicodeSetError::ComplementOfStringsNotAllowed)
    ));
}

#[test]
fn e15_regexp_v_duplicate_named_capture_groups() {
    // Allowed across distinct alternation branches.
    let ok = DuplicateNamedGroupValidator::validate("(?:(?<year>\\d{4})-\\d{2}|\\d{2}-(?<year>\\d{4}))");
    assert!(ok.is_ok());
    let analysis = ok.unwrap();
    assert_eq!(analysis.group_indices.get("year"), Some(&vec![1, 2]));

    // Forbidden within the same branch.
    let dup = DuplicateNamedGroupValidator::validate("(?<x>a)(?<x>b)");
    assert!(matches!(
        dup,
        Err(NamedGroupError::DuplicateGroupInSameAlternative { ref name, .. }) if name == "x"
    ));

    // Nested same-branch duplicate is also forbidden.
    let nested_dup = DuplicateNamedGroupValidator::validate("(?<x>(?<x>a))");
    assert!(nested_dup.is_err());
}

#[test]
fn e15_regexp_escape_es2025_spec_cases() {
    // Leading ASCII alphanumeric is hex-escaped so it cannot merge with a preceding \1 or \x.
    assert_eq!(RegExpEscape::escape("foo"), "\\x66oo");
    assert_eq!(RegExpEscape::escape("0abc"), "\\x30abc");
    // Syntax characters and '/' get backslash-escaped.
    assert_eq!(RegExpEscape::escape("a.b+c/d"), "\\x61\\.b\\+c\\/d");
    // Control escapes and other punctuators.
    assert_eq!(RegExpEscape::escape("\t\n\r"), "\\t\\n\\r");
    assert_eq!(RegExpEscape::escape("-=<>"), "\\x2d\\x3d\\x3c\\x3e");
    // Lone UTF-16 surrogate escapes as \uXXXX.
    assert_eq!(RegExpEscape::escape_utf16(&[0xD800]), "\\ud800");
}

// ============================================================================
// E-16: ES2025/2026 Built-Ins
// ============================================================================

#[test]
fn e16_math_sum_precise_cancellation_and_extreme_exponents() {
    // Classic catastrophic cancellation: naive left-to-right gives 0.0, exact is 1.0!
    assert_eq!(MathSumPrecise::sum_slice(&[1e20, 1.0, -1e20]), 1.0);
    assert_eq!(MathSumPrecise::sum_slice(&[1e20, 0.1, 0.2, -1e20]), 0.1 + 0.2);

    // Extreme magnitudes that would overflow naive f64 addition:
    // [1e308, 1e308, -1e308, -1e308] === 0.0, and [f64::MAX, f64::MAX, -f64::MAX] === f64::MAX!
    assert_eq!(
        MathSumPrecise::sum_slice(&[1e308, 1e308, -1e308, -1e308]),
        0.0
    );
    assert_eq!(
        MathSumPrecise::sum_slice(&[f64::MAX, f64::MAX, -f64::MAX]),
        f64::MAX
    );

    // Direct ShewchukExpansion check.
    let mut exp = ShewchukExpansion::new();
    exp.grow(1e16);
    exp.grow(1.0);
    exp.grow(-1e16);
    assert_eq!(exp.to_rounded_f64(), 1.0);

    // Direct ExactSuperAccumulator subnormal precision check.
    let mut super_acc = ExactSuperAccumulator::new();
    super_acc.add_finite(1e20);
    super_acc.add_finite(f64::from_bits(1)); // 2^-1074
    super_acc.add_finite(-1e20);
    assert_eq!(super_acc.to_rounded_f64(), Some(f64::from_bits(1)));
}

#[test]
fn e16_math_sum_precise_edge_cases_and_type_validation() {
    // Empty iterable -> -0.0 per TC39 spec!
    let empty = MathSumPrecise::sum_slice(&[]);
    assert_eq!(empty, 0.0);
    assert!(empty.is_sign_negative());

    // All -0.0 -> -0.0; mixing -0.0 and +0.0 -> +0.0.
    assert!(MathSumPrecise::sum_slice(&[-0.0, -0.0]).is_sign_negative());
    assert!(MathSumPrecise::sum_slice(&[-0.0, 0.0]).is_sign_positive());

    // Infinities and NaN.
    assert!(MathSumPrecise::sum_slice(&[f64::INFINITY, f64::NEG_INFINITY]).is_nan());
    assert!(MathSumPrecise::sum_slice(&[1.0, f64::NAN]).is_nan());
    assert_eq!(MathSumPrecise::sum_slice(&[1.0, f64::INFINITY]), f64::INFINITY);
    assert_eq!(
        MathSumPrecise::sum_slice(&[1.0, f64::NEG_INFINITY]),
        f64::NEG_INFINITY
    );

    // Non-Number ConformanceValue must fail with TypeError.
    let bad = MathSumPrecise::sum_values(&[
        ConformanceValue::Number(1.0),
        ConformanceValue::String("2".to_string()),
    ]);
    assert!(matches!(bad, Err(SumPreciseError::NotANumber { index: 1, .. })));
}

#[test]
fn e16_promise_try_and_with_resolvers_microtask_ordering() {
    let mut coord = PromiseTryCoordinator::new();

    // 1. Promise.try captures synchronous throw without panicking/throwing.
    let p_err = coord.promise_try(RealmId(1), &[], |_| {
        PromiseTryOutcome::Throw(ConformanceValue::String("sync fail".to_string()))
    });
    assert_eq!(
        coord.state(p_err),
        Some(&PromiseState::Rejected(ConformanceValue::String(
            "sync fail".to_string()
        )))
    );
    assert_eq!(coord.unhandled_rejections(), vec![p_err]);

    // 2. Promise.withResolvers + Promise.try adopting a pending promise + .then chain.
    let wr = coord.with_resolvers(RealmId(1));
    let p_adopted = coord.promise_try(RealmId(1), &[], |_| {
        PromiseTryOutcome::AdoptPromise(wr.promise)
    });
    let p_doubled = coord.then(
        p_adopted,
        Some(|v| match v {
            ConformanceValue::Number(n) => PromiseTryOutcome::Value(ConformanceValue::Number(n * 2.0)),
            other => PromiseTryOutcome::Value(other),
        }),
        None::<fn(ConformanceValue) -> PromiseTryOutcome>,
    );

    assert!(coord.invoke_capability(wr.resolve_capability_id, ConformanceValue::Number(21.0)));
    // Second resolve call is ignored per spec.
    assert!(!coord.invoke_capability(wr.resolve_capability_id, ConformanceValue::Number(99.0)));

    let ran = coord.drain_microtasks();
    assert!(ran >= 2);
    assert_eq!(
        coord.state(p_doubled),
        Some(&PromiseState::Fulfilled(ConformanceValue::Number(42.0)))
    );
}

#[test]
fn e16_error_is_error_cross_realm_and_spoof_rejection() {
    let cross_realm_err = ErrorIsErrorClassifier::create_error(
        10,
        RealmId(2),
        ErrorBrandKind::RangeError,
        "out of bounds",
        None,
    );
    assert!(ErrorIsErrorClassifier::is_error(&cross_realm_err));
    let cls = ErrorIsErrorClassifier::classify(&cross_realm_err, RealmId(1));
    assert!(cls.is_error);
    assert!(cls.is_cross_realm);
    assert_eq!(cls.brand, Some(ErrorBrandKind::RangeError));

    let dom_ex = ErrorIsErrorClassifier::create_error(
        11,
        RealmId(1),
        ErrorBrandKind::DomException,
        "AbortError",
        None,
    );
    assert!(ErrorIsErrorClassifier::is_error(&dom_ex));
    assert!(ErrorIsErrorClassifier::is_dom_exception(&dom_ex));

    // Spoofed Object.create(Error.prototype) lacks [[ErrorData]] -> false!
    let spoof = ConformanceValue::Object {
        id: 12,
        realm: RealmId(1),
        prototype_name: Some("Error.prototype".to_string()),
        properties: BTreeMap::new(),
        is_proxy: false,
    };
    assert!(!ErrorIsErrorClassifier::is_error(&spoof));

    // Proxy wrapping an Error does NOT have [[ErrorData]] -> false!
    let proxy = ConformanceValue::Object {
        id: 13,
        realm: RealmId(1),
        prototype_name: Some("Error.prototype".to_string()),
        properties: BTreeMap::new(),
        is_proxy: true,
    };
    assert!(!ErrorIsErrorClassifier::is_error(&proxy));
    assert!(!ErrorIsErrorClassifier::is_error(&ConformanceValue::Null));
}

#[test]
fn e16_object_and_map_group_by_canonical_keys() {
    let items = vec![
        ConformanceValue::Number(1.0),
        ConformanceValue::Number(2.0),
        ConformanceValue::Number(3.0),
        ConformanceValue::Number(4.0),
    ];
    let obj_groups = ObjectGroupByEngine::object_group_by(&items, |v, _| {
        let n = match v {
            ConformanceValue::Number(x) => *x as i64,
            _ => 0,
        };
        Ok(ConformanceValue::String(
            if n % 2 == 0 { "even" } else { "odd" }.to_string(),
        ))
    })
    .unwrap();
    assert_eq!(obj_groups.keys(), vec!["odd", "even"]);
    assert_eq!(obj_groups.get("even").unwrap().len(), 2);
    let materialized = obj_groups.to_conformance_object(1, RealmId(1));
    assert!(matches!(
        materialized,
        ConformanceValue::Object {
            prototype_name: None,
            ..
        }
    ));

    // Map.groupBy: -0.0 and +0.0 group together under canonical +0.0; NaN groups with NaN.
    let map_items = vec![
        ConformanceValue::Number(-0.0),
        ConformanceValue::Number(0.0),
        ConformanceValue::Number(f64::NAN),
        ConformanceValue::Number(f64::NAN),
    ];
    let map_groups = ObjectGroupByEngine::map_group_by(&map_items, |v, _| Ok(v.clone())).unwrap();
    assert_eq!(map_groups.len(), 2);
    assert_eq!(
        map_groups.get(&ConformanceValue::Number(0.0)).unwrap().len(),
        2
    );
    assert_eq!(
        map_groups
            .get(&ConformanceValue::Number(f64::NAN))
            .unwrap()
            .len(),
        2
    );
    // Stored key for zero must be +0.0 (not -0.0).
    if let ConformanceValue::Number(k0) = map_groups.entries()[0].0 {
        assert!(k0 == 0.0 && k0.is_sign_positive());
    } else {
        panic!("expected numeric key");
    }

    // Callback error propagation.
    let err = ObjectGroupByEngine::object_group_by(&items, |_, idx| {
        if idx == 2 {
            Err(ConformanceValue::String("stop".to_string()))
        } else {
            Ok(ConformanceValue::String("ok".to_string()))
        }
    });
    assert!(matches!(err, Err(GroupByError::CallbackThrew { index: 2, .. })));
}

#[test]
fn e16_array_from_async_ordering_and_iterator_close() {
    let steps = vec![
        AsyncIteratorStep::Value(ConformanceValue::Number(10.0)),
        AsyncIteratorStep::Value(ConformanceValue::Number(20.0)),
        AsyncIteratorStep::Value(ConformanceValue::Number(30.0)),
        AsyncIteratorStep::Done,
    ];
    let res = ArrayFromAsyncCollector::collect_async(
        &steps,
        Some(|v, idx| match v {
            ConformanceValue::Number(n) => Ok(ConformanceValue::Number(n + idx as f64)),
            other => Ok(other),
        }),
    )
    .unwrap();
    assert_eq!(
        res.elements,
        vec![
            ConformanceValue::Number(10.0),
            ConformanceValue::Number(21.0),
            ConformanceValue::Number(32.0),
        ]
    );
    assert!(!res.iterator_closed);

    // If mapfn fails on element 1, AsyncIteratorClose must be marked true.
    let err = ArrayFromAsyncCollector::collect_async(
        &steps,
        Some(|_, idx| {
            if idx == 1 {
                Err(ConformanceValue::String("map failed".to_string()))
            } else {
                Ok(ConformanceValue::Number(idx as f64))
            }
        }),
    )
    .unwrap_err();
    assert_eq!(err.index, 1);
    assert!(err.iterator_closed);
}

// ============================================================================
// E-17: Unicode Identifiers, Strict-Mode Audit & Early Errors
// ============================================================================

#[test]
fn e17_unicode_identifiers_escapes_and_reserved_words() {
    assert!(EsIdentifierValidator::is_valid_identifier_name("$foo_1"));
    assert!(EsIdentifierValidator::is_valid_identifier_name("π_val"));
    assert!(EsIdentifierValidator::is_valid_identifier_name("\\u0061\\u{62}c"));
    assert!(!EsIdentifierValidator::is_valid_identifier_name("1abc"));

    // Escaped reserved word `\u0069f` decodes to `if` and is rejected as a BindingIdentifier.
    let escaped_if =
        EsIdentifierValidator::validate_binding_identifier("\\u0069f", false, false, false, false);
    assert!(matches!(
        escaped_if,
        Err(IdentifierError::ReservedWord { ref name }) if name == "if"
    ));

    // `eval` allowed in sloppy mode, forbidden in strict mode.
    assert!(
        EsIdentifierValidator::validate_binding_identifier("eval", false, false, false, false)
            .is_ok()
    );
    assert!(matches!(
        EsIdentifierValidator::validate_binding_identifier("eval", true, false, false, false),
        Err(IdentifierError::RestrictedStrictBinding { .. })
    ));

    // `await` allowed in non-async script, forbidden in module or async function.
    assert!(
        EsIdentifierValidator::validate_binding_identifier("await", false, false, false, false)
            .is_ok()
    );
    assert!(
        EsIdentifierValidator::validate_binding_identifier("await", false, true, false, false)
            .is_err()
    );
    assert!(
        EsIdentifierValidator::validate_binding_identifier("await", false, false, true, false)
            .is_err()
    );

    // Private identifiers.
    assert_eq!(
        EsIdentifierValidator::validate_private_identifier("#secret", true),
        Ok("#secret".to_string())
    );
    assert!(EsIdentifierValidator::validate_private_identifier("#constructor", true).is_err());
}

#[test]
fn e17_strict_mode_early_errors_and_private_fields() {
    assert!(StrictModeAudit::has_use_strict_directive(&["\"use strict\""]));
    // Escaped `"use\x20strict"` does NOT activate strict mode!
    assert!(!StrictModeAudit::has_use_strict_directive(&[
        "\"use\\x20strict\""
    ]));

    let bad_fn = FunctionCheckUnit {
        name: "badFn".to_string(),
        enclosing_strict: false,
        has_use_strict_directive: true,
        is_simple_parameter_list: false,
        is_async: true,
        parameters: vec!["x".to_string(), "x".to_string(), "arguments".to_string()],
        contains_with_statement: true,
        assignment_targets: vec!["eval".to_string()],
        uses_await_in_default_param: true,
        ..Default::default()
    };
    let errs = EarlyErrorChecker::check_function(&bad_fn);
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::UseStrictWithNonSimpleParameters)));
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::DuplicateParameter { ref name } if name == "x")));
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::WithStatementInStrictMode)));
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::RestrictedStrictBinding { ref name } if name == "arguments")));
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::RestrictedStrictAssignment { ref name } if name == "eval")));
    assert!(errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::AwaitInAsyncDefaultParameter)));

    // Private field validation: matching getter+setter allowed; duplicate field, #constructor,
    // delete obj.#x, and undeclared #missing are all caught!
    let cls = ClassCheckUnit {
        name: "Demo".to_string(),
        private_declarations: vec![
            PrivateElementDecl {
                raw_name: "#prop".to_string(),
                kind: PrivateElementKind::Getter,
                is_static: false,
            },
            PrivateElementDecl {
                raw_name: "#prop".to_string(),
                kind: PrivateElementKind::Setter,
                is_static: false,
            },
            PrivateElementDecl {
                raw_name: "#dup".to_string(),
                kind: PrivateElementKind::Field,
                is_static: false,
            },
            PrivateElementDecl {
                raw_name: "#dup".to_string(),
                kind: PrivateElementKind::Field,
                is_static: false,
            },
            PrivateElementDecl {
                raw_name: "#constructor".to_string(),
                kind: PrivateElementKind::Field,
                is_static: false,
            },
        ],
        private_references: vec!["#prop".to_string(), "#missing".to_string()],
        deleted_private_fields: vec!["#prop".to_string()],
        ..Default::default()
    };
    let cls_errs = EarlyErrorChecker::check_class(&cls, &HashSet::new());
    assert!(cls_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::DuplicatePrivateName { ref name } if name == "#dup")));
    assert!(cls_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::PrivateConstructorForbidden)));
    assert!(cls_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::UndeclaredPrivateName { ref name } if name == "#missing")));
    assert!(cls_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::DeletePrivateFieldForbidden { ref name } if name == "#prop")));

    // Scope checks: lexical/var collision, const without initializer, duplicate export.
    let scope = ScopeCheckUnit {
        label: "mod".to_string(),
        is_module: true,
        let_bindings: vec!["a".to_string()],
        const_bindings: vec![("c".to_string(), false)],
        var_bindings: vec!["a".to_string()],
        exported_names: vec!["x".to_string(), "x".to_string()],
        ..Default::default()
    };
    let scope_errs = EarlyErrorChecker::check_scope(&scope);
    assert!(scope_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::LexicalVarCollision { ref name } if name == "a")));
    assert!(scope_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::ConstWithoutInitializer { ref name } if name == "c")));
    assert!(scope_errs
        .iter()
        .any(|e| matches!(e.kind, EarlyErrorKind::DuplicateExportName { ref name } if name == "x")));
}

#[test]
fn e17_conformance_suite_full_pass() {
    let report = EsConformanceSuite::run_all();
    assert!(
        report.all_passed(),
        "conformance suite had failures: {:?}",
        report.categories
    );
    assert_eq!(report.categories.len(), 5);
    assert_eq!(report.pass_rate_percent(), 100.0);
    assert!(report.total_passed >= 18);
}
