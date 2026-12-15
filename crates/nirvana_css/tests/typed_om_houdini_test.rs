#![forbid(unsafe_code)]

use std::f64::consts::PI;

use nirvana_css::typed_om_houdini::{
    Color5Evaluator, Color5Space, Color5Value, CssBaseType, CssKeywordValue, CssMathClamp,
    CssMathMax, CssMathMin, CssMathProduct, CssMathSum, CssNumericType, CssNumericValue,
    CssStyleValue, CssTransformComponent, CssTransformValue, CssUnit, CssUnitValue, GamutMapper,
    HueInterpolationMethod, Matrix4x4, PropertyDefinition, PropertyRegistry, Quaternion,
    RegisteredPropertyValidator, ResolutionContext, StylePropertyMap, SyntaxDataType,
    SyntaxDefinition, SyntaxMultiplier, TypedOmError, TypedPropertyInterpolator,
};

fn approx(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

// ============================================================================
// 1. W3C CSS Typed OM Level 1 — Dimensional Type Algebra & Unit Conversions
// ============================================================================

#[test]
fn test_numeric_type_algebra_and_percent_hints() {
    let len = CssNumericType::from_base_type(CssBaseType::Length);
    let pct = CssNumericType::from_base_type(CssBaseType::Percent);
    let time = CssNumericType::from_base_type(CssBaseType::Time);
    let angle = CssNumericType::from_base_type(CssBaseType::Angle);

    // length + length => length
    assert_eq!(len.add_type(len).unwrap(), len);

    // length + percent => length with percent_hint = Length
    let lp = len.add_type(pct).unwrap();
    assert_eq!(lp.length, 1);
    assert_eq!(lp.percent, 0);
    assert_eq!(lp.percent_hint, Some(CssBaseType::Length));
    assert!(lp.matches_base_or_percentage(CssBaseType::Length));

    // length + time => TypeError
    assert!(matches!(len.add_type(time), Err(TypedOmError::TypeError(_))));

    // Conflicting percent hints (length-percentage + angle-percentage) => TypeError
    let ap = angle.add_type(pct).unwrap();
    assert!(matches!(lp.add_type(ap), Err(TypedOmError::TypeError(_))));

    // Multiplication and division: (length / time) * time => length
    let velocity = len.divide(time).unwrap();
    assert_eq!(velocity.length, 1);
    assert_eq!(velocity.time, -1);
    let back_to_len = velocity.multiply(time).unwrap();
    assert_eq!(back_to_len, len);

    // length / length => number
    let ratio = len.divide(len).unwrap();
    assert!(ratio.matches_number());

    // pow
    let area = len.pow(2);
    assert_eq!(area.length, 2);
    assert_eq!(area.total_degree(), 2);
}

#[test]
fn test_unit_conversions_across_all_categories() {
    // Absolute lengths
    assert!(approx(
        CssUnitValue::new(1.0, CssUnit::In).unwrap().to(CssUnit::Px).unwrap().value,
        96.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(2.54, CssUnit::Cm).unwrap().to(CssUnit::In).unwrap().value,
        1.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(25.4, CssUnit::Mm).unwrap().to(CssUnit::Px).unwrap().value,
        96.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(72.0, CssUnit::Pt).unwrap().to(CssUnit::In).unwrap().value,
        1.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(6.0, CssUnit::Pc).unwrap().to(CssUnit::Px).unwrap().value,
        96.0,
        1e-9
    ));

    // Angles
    assert!(approx(
        CssUnitValue::turn(0.5).to(CssUnit::Deg).unwrap().value,
        180.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::deg(180.0).to(CssUnit::Rad).unwrap().value,
        PI,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::grad(100.0).to(CssUnit::Deg).unwrap().value,
        90.0,
        1e-9
    ));

    // Time
    assert!(approx(
        CssUnitValue::s(1.5).to(CssUnit::Ms).unwrap().value,
        1500.0,
        1e-9
    ));

    // Frequency
    assert!(approx(
        CssUnitValue::khz(2.4).to(CssUnit::Hz).unwrap().value,
        2400.0,
        1e-9
    ));

    // Resolution
    assert!(approx(
        CssUnitValue::dpi(192.0).to(CssUnit::Dppx).unwrap().value,
        2.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::dppx(1.0).to(CssUnit::Dpcm).unwrap().value,
        96.0 / 2.54,
        1e-9
    ));
    assert_eq!(CssUnit::parse("x").unwrap(), CssUnit::Dppx);

    // Incompatible conversions fail
    assert!(CssUnitValue::px(10.0).to(CssUnit::Deg).is_err());
    assert!(CssUnitValue::s(1.0).to(CssUnit::Hz).is_err());
    assert!(CssUnitValue::em(2.0).to(CssUnit::Px).is_err());
}

#[test]
fn test_relative_unit_resolution_context() {
    let mut ctx = ResolutionContext::with_viewport_and_font(1920.0, 1080.0, 20.0);
    ctx.root_font_size_px = 16.0;
    ctx.container_width_px = 600.0;
    ctx.container_height_px = 400.0;
    ctx.percentage_basis_px = Some(500.0);

    assert!(approx(CssUnitValue::em(2.5).resolve_to_px(&ctx).unwrap(), 50.0, 1e-9));
    assert!(approx(CssUnitValue::rem(2.0).resolve_to_px(&ctx).unwrap(), 32.0, 1e-9));
    assert!(approx(
        CssUnitValue::new(10.0, CssUnit::Vw).unwrap().resolve_to_px(&ctx).unwrap(),
        192.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(50.0, CssUnit::Vh).unwrap().resolve_to_px(&ctx).unwrap(),
        540.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(10.0, CssUnit::Vmin).unwrap().resolve_to_px(&ctx).unwrap(),
        108.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::new(25.0, CssUnit::Cqw).unwrap().resolve_to_px(&ctx).unwrap(),
        150.0,
        1e-9
    ));
    assert!(approx(
        CssUnitValue::percent(40.0).resolve_to_px(&ctx).unwrap(),
        200.0,
        1e-9
    ));
}

#[test]
fn test_math_ast_simplification_and_sum_value_expansion() {
    // 1in + 24px => 120px (or 1.25in)
    let sum = CssNumericValue::unit(CssUnitValue::new(1.0, CssUnit::In).unwrap())
        .checked_add(CssNumericValue::unit(CssUnitValue::px(24.0)))
        .unwrap();
    let in_px = sum.to(CssUnit::Px).unwrap();
    assert!(approx(in_px.value, 120.0, 1e-9));

    // Unit cancellation: (100px) / (25px) => 4 (dimensionless number)
    let ratio = CssNumericValue::unit(CssUnitValue::px(100.0))
        .checked_div(CssNumericValue::unit(CssUnitValue::px(25.0)))
        .unwrap();
    let ratio_num = ratio.to(CssUnit::Number).unwrap();
    assert!(approx(ratio_num.value, 4.0, 1e-9));

    // Distributive expansion via to_sum_value(): 2 * (10px + 50%) => [20px, 100%]
    let inner = CssMathSum::new(vec![
        CssNumericValue::unit(CssUnitValue::px(10.0)),
        CssNumericValue::unit(CssUnitValue::percent(50.0)),
    ])
    .unwrap();
    let prod = CssMathProduct::new(vec![
        CssNumericValue::unit(CssUnitValue::number(2.0)),
        CssNumericValue::Sum(inner),
    ])
    .unwrap();
    let items = CssNumericValue::Product(prod).to_sum_value().unwrap();
    assert_eq!(items.len(), 2);
    let px_term = items.iter().find(|i| i.units.contains_key("px")).unwrap();
    let pct_term = items.iter().find(|i| i.units.contains_key("percent")).unwrap();
    assert!(approx(px_term.value, 20.0, 1e-9));
    assert!(approx(pct_term.value, 100.0, 1e-9));

    // Constant folding of min / max / clamp
    let min_v = CssNumericValue::Min(
        CssMathMin::new(vec![
            CssNumericValue::unit(CssUnitValue::new(1.0, CssUnit::In).unwrap()),
            CssNumericValue::unit(CssUnitValue::px(50.0)),
        ])
        .unwrap(),
    )
    .simplify();
    assert!(approx(min_v.to(CssUnit::Px).unwrap().value, 50.0, 1e-9));

    let max_v = CssNumericValue::Max(
        CssMathMax::new(vec![
            CssNumericValue::unit(CssUnitValue::s(0.25)),
            CssNumericValue::unit(CssUnitValue::ms(400.0)),
        ])
        .unwrap(),
    )
    .simplify();
    assert!(approx(max_v.to(CssUnit::Ms).unwrap().value, 400.0, 1e-9));

    let clamp_v = CssNumericValue::Clamp(
        CssMathClamp::new(
            CssNumericValue::unit(CssUnitValue::px(10.0)),
            CssNumericValue::unit(CssUnitValue::px(250.0)),
            CssNumericValue::unit(CssUnitValue::new(1.0, CssUnit::In).unwrap()),
        )
        .unwrap(),
    )
    .simplify();
    assert!(approx(clamp_v.to(CssUnit::Px).unwrap().value, 96.0, 1e-9));
}

#[test]
fn test_calc_min_max_clamp_parser_and_evaluation() {
    let mut ctx = ResolutionContext::with_viewport_and_font(1000.0, 800.0, 16.0);
    ctx.percentage_basis_px = Some(400.0);

    let expr = CssNumericValue::parse("calc(100% - 2rem + 10px * 3)").unwrap();
    let evaluated = expr.evaluate(&ctx).unwrap();
    // 400 - 32 + 30 = 398px
    assert_eq!(evaluated.unit, CssUnit::Px);
    assert!(approx(evaluated.value, 398.0, 1e-9));

    let clamped = CssNumericValue::parse("clamp(16px, 5vw, 40px)").unwrap();
    // 5vw of 1000 = 50px -> clamped to 40px
    assert!(approx(clamped.evaluate(&ctx).unwrap().value, 40.0, 1e-9));

    let nested = CssNumericValue::parse("calc(min(100px, 20vw) + max(1rem, 24px))").unwrap();
    // min(100, 200) + max(16, 24) = 124px
    assert!(approx(nested.evaluate(&ctx).unwrap().value, 124.0, 1e-9));

    // Serialization roundtrip
    let serialized = expr.to_css_string();
    let reparsed = CssNumericValue::parse(&serialized).unwrap();
    assert!(approx(reparsed.evaluate(&ctx).unwrap().value, 398.0, 1e-9));

    // Type error in calc() rejected at parse time
    assert!(CssNumericValue::parse("calc(10px + 2s)").is_err());
}

// ============================================================================
// 2. W3C CSS Typed OM Level 1 — 4x4 Matrices, Transforms & StylePropertyMap
// ============================================================================

#[test]
fn test_matrix4x4_inverse_determinant_and_points() {
    let t = Matrix4x4::translation(15.0, -25.0, 40.0);
    let r = Matrix4x4::rotation_3d(1.0, 2.0, 3.0, 0.75);
    let s = Matrix4x4::scaling(2.0, 0.5, 3.0);
    let p = Matrix4x4::perspective(800.0).unwrap();

    let combined = p.multiply(&t).multiply(&r).multiply(&s);
    assert!(combined.determinant().abs() > 1e-6);

    let inv = combined.inverse().unwrap();
    let prod = combined.multiply(&inv);
    assert!(prod.is_identity(1e-9));

    // Point roundtrip through M then M^-1
    let (x1, y1, z1) = combined.transform_point_3d(12.0, -7.0, 5.0);
    let (x0, y0, z0) = inv.transform_point_3d(x1, y1, z1);
    assert!(approx(x0, 12.0, 1e-8));
    assert!(approx(y0, -7.0, 1e-8));
    assert!(approx(z0, 5.0, 1e-8));

    // Singular matrix rejected
    let singular = Matrix4x4::scaling(1.0, 0.0, 1.0);
    assert!(matches!(singular.inverse(), Err(TypedOmError::RangeError(_))));
}

#[test]
fn test_matrix4x4_2d_and_3d_decomposition_recomposition() {
    let m2d = Matrix4x4::translation(50.0, 100.0, 0.0)
        .multiply(&Matrix4x4::rotation_z(35.0_f64.to_radians()))
        .multiply(&Matrix4x4::scaling(1.5, 2.0, 1.0));
    let d2d = m2d.decompose_2d().unwrap();
    let r2d = d2d.recompose();
    assert!(m2d.approx_eq(&r2d, 1e-9));

    let m3d = Matrix4x4::translation(10.0, 20.0, -30.0)
        .multiply(&Matrix4x4::rotation_3d(0.0, 1.0, 0.0, 60.0_f64.to_radians()))
        .multiply(&Matrix4x4::scaling(1.25, 0.75, 2.0));
    let d3d = m3d.decompose_3d().unwrap();
    let r3d = d3d.recompose();
    assert!(m3d.approx_eq(&r3d, 1e-9));

    // Quaternion SLERP midpoint check
    let q0 = Quaternion::from_axis_angle(0.0, 0.0, 1.0, 0.0);
    let q1 = Quaternion::from_axis_angle(0.0, 0.0, 1.0, PI / 2.0);
    let qmid = q0.slerp(q1, 0.5);
    let expected = Quaternion::from_axis_angle(0.0, 0.0, 1.0, PI / 4.0);
    assert!(qmid.to_matrix4x4().approx_eq(&expected.to_matrix4x4(), 1e-9));
}

#[test]
fn test_css_transform_value_parse_matrix_and_interpolation() {
    let ctx = ResolutionContext::default();
    let tf = CssTransformValue::parse("translate(10px, 20px) rotate(90deg) scale(2)").unwrap();
    assert!(tf.is_2d());
    assert_eq!(tf.components.len(), 3);

    // Point (1, 0) -> scale(2) => (2, 0) -> rotate(90deg) => (0, 2) -> translate(10, 20) => (10, 22)
    let mat = tf.to_matrix(&ctx).unwrap();
    let (px, py) = mat.transform_point_2d(1.0, 0.0);
    assert!(approx(px, 10.0, 1e-9));
    assert!(approx(py, 22.0, 1e-9));

    // 3D transform with perspective
    let tf3d = CssTransformValue::parse("perspective(500px) translate3d(10px, 0, -100px) rotateY(45deg)").unwrap();
    assert!(!tf3d.is_2d());
    let m3d = tf3d.to_matrix(&ctx).unwrap();
    assert!(!m3d.is_2d());

    // Interpolation between translate(0, 0) and translate(100px, 200px) at t=0.25
    let a = CssTransformValue::parse("translate(0px, 0px)").unwrap();
    let b = CssTransformValue::parse("translate(100px, 200px)").unwrap();
    let mid = a.interpolate(&b, 0.25, &ctx).unwrap();
    let (mx, my) = mid.to_matrix(&ctx).unwrap().transform_point_2d(0.0, 0.0);
    assert!(approx(mx, 25.0, 1e-9));
    assert!(approx(my, 50.0, 1e-9));
}

#[test]
fn test_style_property_map_crud_and_validation() {
    let mut map = StylePropertyMap::new();
    map.set_css_text("Width", "calc(100% - 20px)").unwrap();
    map.set_css_text("--ThemeColor", "oklch(0.65 0.2 250)").unwrap();
    map.set_css_text("--themecolor", "red").unwrap();

    // Standard property normalized to lowercase; custom properties stay case-sensitive
    assert!(map.has("width"));
    assert!(map.has("WIDTH"));
    assert!(map.has("--ThemeColor"));
    assert!(map.has("--themecolor"));
    assert_eq!(map.size(), 3);

    // Append works on list-valued properties
    map.append(
        "transition-duration",
        vec![CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::ms(200.0)))],
    )
    .unwrap();
    map.append(
        "transition-duration",
        vec![CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::s(0.5)))],
    )
    .unwrap();
    assert_eq!(map.get_all("transition-duration").len(), 2);

    // Append fails on non-list-valued properties
    let bad_append = map.append(
        "width",
        vec![CssStyleValue::Keyword(CssKeywordValue::new("auto").unwrap())],
    );
    assert!(matches!(bad_append, Err(TypedOmError::TypeError(_))));

    // Delete & clear
    assert!(map.delete("width").unwrap());
    assert!(!map.has("width"));

    // Read-only enforcement
    let mut ro = map.clone().into_read_only();
    assert!(ro.is_read_only());
    assert!(matches!(
        ro.set_css_text("height", "10px"),
        Err(TypedOmError::InvalidModificationError(_))
    ));
    assert!(matches!(
        ro.delete("--ThemeColor"),
        Err(TypedOmError::InvalidModificationError(_))
    ));
    assert!(matches!(
        ro.clear(),
        Err(TypedOmError::InvalidModificationError(_))
    ));

    map.clear().unwrap();
    assert!(map.is_empty());
}

// ============================================================================
// 3. W3C CSS Properties & Values API (`@property`)
// ============================================================================

#[test]
fn test_at_property_syntax_parser_valid_and_invalid() {
    assert_eq!(SyntaxDefinition::parse("*").unwrap(), SyntaxDefinition::Universal);

    let alt = SyntaxDefinition::parse("<length-percentage> | auto | none").unwrap();
    if let SyntaxDefinition::Components(comps) = &alt {
        assert_eq!(comps.len(), 3);
        assert_eq!(comps[0].data_type, SyntaxDataType::LengthPercentage);
        assert_eq!(comps[1].data_type, SyntaxDataType::CustomIdent("auto".to_string()));
        assert_eq!(comps[2].data_type, SyntaxDataType::CustomIdent("none".to_string()));
    } else {
        panic!("expected Components");
    }

    let list_hash = SyntaxDefinition::parse("<color>#").unwrap();
    if let SyntaxDefinition::Components(comps) = &list_hash {
        assert_eq!(comps[0].multiplier, SyntaxMultiplier::CommaSeparated);
    } else {
        panic!("expected Components");
    }

    let list_plus = SyntaxDefinition::parse("<length>+").unwrap();
    if let SyntaxDefinition::Components(comps) = &list_plus {
        assert_eq!(comps[0].multiplier, SyntaxMultiplier::SpaceSeparated);
    } else {
        panic!("expected Components");
    }

    // Invalid syntax strings must be rejected per W3C spec
    assert!(SyntaxDefinition::parse("").is_err());
    assert!(SyntaxDefinition::parse("* | <length>").is_err());
    assert!(SyntaxDefinition::parse("<transform-list>+").is_err());
    assert!(SyntaxDefinition::parse("<transform-list>#").is_err());
    assert!(SyntaxDefinition::parse("<length> |").is_err());
    assert!(SyntaxDefinition::parse("<length>++").is_err());
    assert!(SyntaxDefinition::parse("initial").is_err());
    assert!(SyntaxDefinition::parse("inherit").is_err());
    assert!(SyntaxDefinition::parse("<unknown-type>").is_err());
    assert!(SyntaxDefinition::parse("<length> <color>").is_err());
}

#[test]
fn test_at_property_initial_value_computational_independence() {
    // Valid computationally independent initial values
    assert!(PropertyDefinition::new("--gap", "<length>", false, Some("16px")).is_ok());
    assert!(PropertyDefinition::new("--gap-in", "<length>", false, Some("1in")).is_ok());
    assert!(PropertyDefinition::new("--zero", "<length>", false, Some("0")).is_ok());
    assert!(PropertyDefinition::new("--ratio", "<percentage>", true, Some("50%")).is_ok());
    assert!(PropertyDefinition::new("--hue", "<angle>", true, Some("0.5turn")).is_ok());
    assert!(PropertyDefinition::new("--accent", "<color>", true, Some("oklch(0.6 0.2 260)")).is_ok());
    assert!(PropertyDefinition::new("--any", "*", true, None).is_ok());

    // Missing initial-value for non-universal syntax rejected
    assert!(PropertyDefinition::new("--missing", "<length>", false, None).is_err());

    // Computationally dependent initial values MUST be rejected
    assert!(matches!(
        PropertyDefinition::new("--bad-em", "<length>", false, Some("2em")),
        Err(TypedOmError::ComputationallyDependentInitialValue(_))
    ));
    assert!(matches!(
        PropertyDefinition::new("--bad-rem", "<length>", false, Some("1.5rem")),
        Err(TypedOmError::ComputationallyDependentInitialValue(_))
    ));
    assert!(matches!(
        PropertyDefinition::new("--bad-vw", "<length-percentage>", false, Some("calc(10px + 5vw)")),
        Err(TypedOmError::ComputationallyDependentInitialValue(_))
    ));
    assert!(matches!(
        PropertyDefinition::new("--bad-var", "<length>", false, Some("var(--other)")),
        Err(TypedOmError::ComputationallyDependentInitialValue(_))
    ));
    assert!(matches!(
        PropertyDefinition::new("--bad-cc", "<color>", true, Some("currentcolor")),
        Err(TypedOmError::ComputationallyDependentInitialValue(_))
    ));

    // Invalid custom property name
    assert!(matches!(
        PropertyDefinition::new("no-dashes", "<length>", false, Some("10px")),
        Err(TypedOmError::InvalidPropertyName(_))
    ));
}

#[test]
fn test_at_property_rule_parser_registry_and_inheritance() {
    let mut reg = PropertyRegistry::new();
    reg.register_from_at_rule(
        r#"@property --card-pad {
            syntax: "<length>";
            inherits: false;
            initial-value: 12px;
        }"#,
    )
    .unwrap();
    reg.register_from_at_rule(
        r#"@property --brand {
            syntax: "<color>";
            inherits: true;
            initial-value: #336699;
        }"#,
    )
    .unwrap();

    assert_eq!(reg.len(), 2);
    assert!(reg.is_registered("--card-pad"));
    assert!(reg.is_registered("--brand"));

    // JS register() rejects duplicate registration
    let dup = PropertyDefinition::new("--brand", "<color>", true, Some("red")).unwrap();
    assert!(matches!(
        reg.register(dup),
        Err(TypedOmError::InvalidModificationError(_))
    ));

    let ctx = ResolutionContext::with_viewport_and_font(1280.0, 720.0, 20.0);

    // Specified relative unit (2em) resolves to 40px at computed-value time!
    let computed_pad = reg
        .resolve_computed_value("--card-pad", Some("2em"), None, &ctx)
        .unwrap();
    assert_eq!(
        computed_pad,
        CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::px(40.0)))
    );

    // Non-inheriting property ignores parent computed value when unspecified
    let child_pad = reg
        .resolve_computed_value("--card-pad", None, Some(&computed_pad), &ctx)
        .unwrap();
    assert_eq!(
        child_pad,
        CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::px(12.0)))
    );

    // Inheriting property inherits parent computed value when unspecified
    let parent_brand = reg
        .resolve_computed_value("--brand", Some("crimson"), None, &ctx)
        .unwrap();
    let child_brand = reg
        .resolve_computed_value("--brand", None, Some(&parent_brand), &ctx)
        .unwrap();
    assert_eq!(child_brand, parent_brand);

    // IACVT fallback: invalid specified value ("not-a-color") falls back to inherited/initial
    let iacvt_brand = reg
        .resolve_computed_value("--brand", Some("42px"), Some(&parent_brand), &ctx)
        .unwrap();
    assert_eq!(iacvt_brand, parent_brand);

    // Explicit `initial` keyword resets even inheriting property
    let reset_brand = reg
        .resolve_computed_value("--brand", Some("initial"), Some(&parent_brand), &ctx)
        .unwrap();
    assert_eq!(
        reset_brand,
        CssStyleValue::Color(Color5Value::srgb_u8(0x33, 0x66, 0x99, 0xff))
    );
}

#[test]
fn test_typed_property_interpolation_and_keyframes() {
    let mut reg = PropertyRegistry::new();
    reg.register(PropertyDefinition::new("--progress", "<percentage>", false, Some("0%")).unwrap())
        .unwrap();
    reg.register(PropertyDefinition::new("--step", "<integer>", false, Some("0")).unwrap())
        .unwrap();
    reg.register(PropertyDefinition::new("--angle", "<angle>", false, Some("0deg")).unwrap())
        .unwrap();
    reg.register(PropertyDefinition::new("--tint", "<color>", true, Some("red")).unwrap())
        .unwrap();
    reg.register(PropertyDefinition::new("--stops", "<length>+", false, Some("0px 0px")).unwrap())
        .unwrap();

    let ctx = ResolutionContext::default();

    // <percentage> interpolation
    let mid_pct = TypedPropertyInterpolator::interpolate_registered(
        &reg,
        "--progress",
        "20%",
        "80%",
        0.5,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        mid_pct,
        CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::percent(50.0)))
    );

    // <integer> rounds to nearest integer
    let step_val = TypedPropertyInterpolator::interpolate_registered(
        &reg,
        "--step",
        "0",
        "10",
        0.36,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        step_val,
        CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::number(4.0)))
    );

    // <angle> mixed unit interpolation (0deg -> 1turn at t=0.25 => 90deg)
    let angle_val = TypedPropertyInterpolator::interpolate_registered(
        &reg,
        "--angle",
        "0deg",
        "1turn",
        0.25,
        &ctx,
    )
    .unwrap();
    if let CssStyleValue::Numeric(CssNumericValue::Unit(u)) = angle_val {
        assert!(approx(u.to(CssUnit::Deg).unwrap().value, 90.0, 1e-6));
    } else {
        panic!("expected numeric angle");
    }

    // <color> interpolation in OKLab
    let tint_val = TypedPropertyInterpolator::interpolate_registered(
        &reg,
        "--tint",
        "red",
        "blue",
        0.5,
        &ctx,
    )
    .unwrap();
    assert!(matches!(tint_val, CssStyleValue::Color(c) if c.space == Color5Space::Oklab));

    // <length>+ list interpolation
    let list_val = TypedPropertyInterpolator::interpolate_registered(
        &reg,
        "--stops",
        "10px 100px",
        "30px 200px",
        0.5,
        &ctx,
    )
    .unwrap();
    assert_eq!(
        list_val,
        CssStyleValue::List(vec![
            CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::px(20.0))),
            CssStyleValue::Numeric(CssNumericValue::unit(CssUnitValue::px(150.0))),
        ])
    );

    // Multi-stop @keyframes sampling
    let keyframes = &[(0.0, "0deg"), (0.5, "180deg"), (1.0, "360deg")];
    let sample = TypedPropertyInterpolator::sample_keyframes(&reg, "--angle", keyframes, 0.75, &ctx)
        .unwrap();
    if let CssStyleValue::Numeric(CssNumericValue::Unit(u)) = sample {
        assert!(approx(u.to(CssUnit::Deg).unwrap().value, 270.0, 1e-6));
    } else {
        panic!("expected numeric angle");
    }
}

// ============================================================================
// 4. W3C CSS Color Module Level 4 & 5
// ============================================================================

#[test]
fn test_all_14_color_spaces_roundtrip_precision() {
    let all_spaces = [
        Color5Space::Srgb,
        Color5Space::SrgbLinear,
        Color5Space::DisplayP3,
        Color5Space::A98Rgb,
        Color5Space::ProphotoRgb,
        Color5Space::Rec2020,
        Color5Space::XyzD50,
        Color5Space::XyzD65,
        Color5Space::Lab,
        Color5Space::Lch,
        Color5Space::Oklab,
        Color5Space::Oklch,
        Color5Space::Hsl,
        Color5Space::Hwb,
    ];

    let sample = Color5Value::srgb(0.42, 0.71, 0.28, 0.85);
    for &space in &all_spaces {
        let converted = sample.convert_to(space);
        assert_eq!(converted.space, space);
        assert!(approx(converted.resolved_alpha(), 0.85, 1e-9));

        let back = converted.convert_to(Color5Space::Srgb);
        let orig = sample.resolved_channels();
        let rt = back.resolved_channels();
        for i in 0..3 {
            assert!(
                approx(orig[i], rt[i], 1e-5),
                "Roundtrip failed for space {space}: channel {i} got {} expected {}",
                rt[i],
                orig[i]
            );
        }
    }
}

#[test]
fn test_polar_hue_interpolation_all_four_methods() {
    // 350deg -> 10deg
    assert!(approx(
        HueInterpolationMethod::Shorter.interpolate(350.0, 10.0, 0.5),
        0.0,
        1e-9
    ));
    assert!(approx(
        HueInterpolationMethod::Longer.interpolate(350.0, 10.0, 0.5),
        180.0,
        1e-9
    ));
    assert!(approx(
        HueInterpolationMethod::Increasing.interpolate(350.0, 10.0, 0.5),
        0.0,
        1e-9
    ));
    assert!(approx(
        HueInterpolationMethod::Decreasing.interpolate(350.0, 10.0, 0.5),
        180.0,
        1e-9
    ));

    // 30deg -> 90deg
    assert!(approx(
        HueInterpolationMethod::Shorter.interpolate(30.0, 90.0, 0.5),
        60.0,
        1e-9
    ));
    assert!(approx(
        HueInterpolationMethod::Longer.interpolate(30.0, 90.0, 0.5),
        240.0,
        1e-9
    ));
}

#[test]
fn test_color_mix_spaces_premultiplied_alpha_and_percentages() {
    // 50/50 srgb mix of red and blue => (0.5, 0, 0.5)
    let purple = Color5Evaluator::evaluate_str("color-mix(in srgb, red, blue)").unwrap();
    let ch = purple.resolved_channels();
    assert!(approx(ch[0], 0.5, 1e-6));
    assert!(approx(ch[1], 0.0, 1e-6));
    assert!(approx(ch[2], 0.5, 1e-6));

    // Percentage sum < 100% scales resulting alpha by sum/100
    let semi = Color5Evaluator::evaluate_str("color-mix(in srgb, red 20%, blue 30%)").unwrap();
    assert!(approx(semi.resolved_alpha(), 0.5, 1e-6));
    let semi_ch = semi.resolved_channels();
    assert!(approx(semi_ch[0], 0.4, 1e-6));
    assert!(approx(semi_ch[2], 0.6, 1e-6));

    // Percentage sum > 100% normalizes proportionally with alpha multiplier 1.0
    let over = Color5Evaluator::evaluate_str("color-mix(in srgb, red 60%, blue 60%)").unwrap();
    assert!(approx(over.resolved_alpha(), 1.0, 1e-6));
    assert!(approx(over.resolved_channels()[0], 0.5, 1e-6));

    // Premultiplied alpha: opaque red mixed 50/50 with transparent blue => pure red at alpha 0.5
    let premul =
        Color5Evaluator::evaluate_str("color-mix(in srgb, rgb(255 0 0 / 1), rgb(0 0 255 / 0))")
            .unwrap();
    assert!(approx(premul.resolved_alpha(), 0.5, 1e-6));
    assert!(approx(premul.resolved_channels()[0], 1.0, 1e-6));
    assert!(approx(premul.resolved_channels()[2], 0.0, 1e-6));

    // Polar hue interpolation in oklch (longer hue)
    let polar = Color5Evaluator::evaluate_str(
        "color-mix(in oklch longer hue, oklch(0.7 0.2 30), oklch(0.7 0.2 90))",
    )
    .unwrap();
    assert_eq!(polar.space, Color5Space::Oklch);
    assert!(approx(polar.resolved_channels()[2], 240.0, 1e-6));

    // 0% + 0% must fail
    assert!(Color5Evaluator::evaluate_str("color-mix(in srgb, red 0%, blue 0%)").is_err());
}

#[test]
fn test_relative_color_syntax_and_nested_expressions() {
    // oklch(from ...) with calc() on lightness and alpha
    let rel = Color5Evaluator::evaluate_str(
        "oklch(from oklch(0.5 0.15 200 / 0.8) calc(l + 0.2) c calc(h + 40) / calc(alpha * 0.5))",
    )
    .unwrap();
    assert_eq!(rel.space, Color5Space::Oklch);
    let ch = rel.resolved_channels();
    assert!(approx(ch[0], 0.7, 1e-6));
    assert!(approx(ch[1], 0.15, 1e-6));
    assert!(approx(ch[2], 240.0, 1e-6));
    assert!(approx(rel.resolved_alpha(), 0.4, 1e-6));

    // rgb(from ...) with 0-255 channel math
    let rgb_rel =
        Color5Evaluator::evaluate_str("rgb(from #102030 calc(r + 16) g calc(b * 2))").unwrap();
    assert_eq!(rgb_rel.to_srgb_u8(), [0x20, 0x20, 0x60, 0xff]);

    // hsl(from ...) hue rotation by 180deg (complementary color)
    let comp = Color5Evaluator::evaluate_str("hsl(from hsl(30 100% 50%) calc(h + 180) s l)").unwrap();
    assert!(approx(comp.resolved_channels()[0], 210.0, 1e-6));

    // Nested color-mix() as origin inside relative color syntax
    let nested = Color5Evaluator::evaluate_str(
        "oklch(from color-mix(in oklch, red, blue) clamp(0.2, l, 0.8) calc(c * 0.5) h)",
    )
    .unwrap();
    assert_eq!(nested.space, Color5Space::Oklch);
    assert!(nested.resolved_channels()[0] >= 0.2 && nested.resolved_channels()[0] <= 0.8);

    // color(from ... display-p3 ...)
    let p3_rel =
        Color5Evaluator::evaluate_str("color(from color(display-p3 0.2 0.4 0.6) display-p3 r calc(g + 0.1) b)")
            .unwrap();
    assert_eq!(p3_rel.space, Color5Space::DisplayP3);
    assert!(approx(p3_rel.resolved_channels()[1], 0.5, 1e-6));
}

#[test]
fn test_wcag_luminance_contrast_color_apca_and_light_dark() {
    let white = Color5Value::srgb(1.0, 1.0, 1.0, 1.0);
    let black = Color5Value::srgb(0.0, 0.0, 0.0, 1.0);
    let navy = Color5Value::srgb_u8(0, 0, 128, 255);
    let yellow = Color5Value::srgb(1.0, 1.0, 0.0, 1.0);

    assert!(approx(Color5Evaluator::wcag_relative_luminance(&white), 1.0, 1e-9));
    assert!(approx(Color5Evaluator::wcag_relative_luminance(&black), 0.0, 1e-9));
    assert!(approx(Color5Evaluator::wcag_contrast_ratio(&white, &black), 21.0, 1e-6));

    // contrast-color() chooses white on dark navy, black on bright yellow
    assert_eq!(
        Color5Evaluator::evaluate_str("contrast-color(navy)").unwrap().to_srgb_u8(),
        [255, 255, 255, 255]
    );
    assert_eq!(
        Color5Evaluator::evaluate_str("contrast-color(yellow)").unwrap().to_srgb_u8(),
        [0, 0, 0, 255]
    );
    assert_eq!(Color5Evaluator::contrast_color(&navy).to_srgb_u8(), [255, 255, 255, 255]);
    assert_eq!(Color5Evaluator::contrast_color(&yellow).to_srgb_u8(), [0, 0, 0, 255]);

    // Custom candidates in contrast-color()
    let best = Color5Evaluator::evaluate_str("contrast-color(#111111, #222222, #eeeeee, #777777)").unwrap();
    assert_eq!(best.to_srgb_u8(), [0xee, 0xee, 0xee, 0xff]);

    // APCA polarity check: dark text on white => positive Lc; white text on black => negative Lc
    assert!(Color5Evaluator::apca_contrast_lc(&black, &white) > 100.0);
    assert!(Color5Evaluator::apca_contrast_lc(&white, &black) < -100.0);

    // light-dark() scheme resolution
    let ld = Color5Evaluator::parse_expr("light-dark(#ffffff, #121212)").unwrap();
    assert_eq!(
        Color5Evaluator::evaluate_with_scheme(&ld, false).unwrap().to_srgb_u8(),
        [255, 255, 255, 255]
    );
    assert_eq!(
        Color5Evaluator::evaluate_with_scheme(&ld, true).unwrap().to_srgb_u8(),
        [0x12, 0x12, 0x12, 0xff]
    );
}

#[test]
fn test_oklch_binary_search_gamut_mapping_and_delta_e() {
    // Vivid Display-P3 green is outside sRGB gamut
    let p3_green = Color5Value::display_p3(0.0, 1.0, 0.0, 1.0);
    assert!(!GamutMapper::is_in_gamut(&p3_green, Color5Space::Srgb));
    assert!(GamutMapper::is_in_gamut(&p3_green, Color5Space::DisplayP3));

    let mapped = GamutMapper::map_to_srgb(&p3_green);
    assert_eq!(mapped.space, Color5Space::Srgb);
    assert!(GamutMapper::is_in_gamut(&mapped, Color5Space::Srgb));

    // Mapped color stays close in hue to original OKLCH hue
    let orig_oklch = p3_green.convert_to(Color5Space::Oklch).resolved_channels();
    let mapped_oklch = mapped.convert_to(Color5Space::Oklch).resolved_channels();
    let hue_diff = (orig_oklch[2] - mapped_oklch[2]).abs().min(360.0 - (orig_oklch[2] - mapped_oklch[2]).abs());
    assert!(hue_diff < 5.0, "Gamut mapping shifted hue too much: {hue_diff} deg");

    // Extreme OKLCH chroma color (e.g. oklch(0.7 0.45 145)) maps cleanly into sRGB & Display P3
    let hyper = Color5Value::oklch(0.7, 0.45, 145.0, 0.75);
    let srgb_mapped = GamutMapper::map_to_srgb(&hyper);
    assert!(GamutMapper::is_in_gamut(&srgb_mapped, Color5Space::Srgb));
    assert!(approx(srgb_mapped.resolved_alpha(), 0.75, 1e-9));

    let p3_mapped = GamutMapper::map_to_display_p3(&hyper);
    assert!(GamutMapper::is_in_gamut(&p3_mapped, Color5Space::DisplayP3));

    // In-gamut color is untouched
    let safe = Color5Value::srgb(0.3, 0.5, 0.7, 1.0);
    let safe_mapped = GamutMapper::map_to_srgb(&safe);
    assert!(GamutMapper::delta_e_ok(&safe, &safe_mapped) < 1e-9);
    assert!(GamutMapper::delta_e_2000(&safe, &safe_mapped) < 1e-9);

    // Extreme lightness boundary cases
    let too_bright = Color5Value::oklch(1.2, 0.3, 40.0, 1.0);
    assert_eq!(GamutMapper::map_to_srgb(&too_bright).to_srgb_u8(), [255, 255, 255, 255]);
    let too_dark = Color5Value::oklch(-0.1, 0.3, 40.0, 1.0);
    assert_eq!(GamutMapper::map_to_srgb(&too_dark).to_srgb_u8(), [0, 0, 0, 255]);
}

#[test]
fn test_missing_none_component_carry_forward_in_color_conversion() {
    // Missing lightness in Lab carries forward to LCH & OKLCH
    let c = Color5Evaluator::evaluate_str("lab(none 20 -30)").unwrap();
    assert_eq!(c.channels[0], None);
    let as_oklch = c.convert_to(Color5Space::Oklch);
    assert_eq!(as_oklch.channels[0], None);

    // Missing hue in color-mix() adopts the other color's hue
    let mixed = Color5Evaluator::evaluate_str(
        "color-mix(in oklch, oklch(0.5 0.1 none), oklch(0.9 0.2 120))",
    )
    .unwrap();
    assert!(approx(mixed.resolved_channels()[2], 120.0, 1e-6));
}

#[test]
fn test_registered_property_validator_all_syntax_types() {
    let cases = [
        ("<length>", "24px"),
        ("<number>", "-3.5"),
        ("<integer>", "42"),
        ("<percentage>", "75%"),
        ("<length-percentage>", "calc(50% - 10px)"),
        ("<color>", "oklch(0.6 0.15 240)"),
        ("<url>", "url(https://example.com/bg.png)"),
        ("<image>", "linear-gradient(to right, red, blue)"),
        ("<angle>", "1.5rad"),
        ("<time>", "250ms"),
        ("<resolution>", "2dppx"),
        ("<transform-function>", "rotate(45deg)"),
        ("<transform-list>", "translateX(10px) scale(1.2)"),
        ("<string>", "\"hello world\""),
        ("<custom-ident>", "my-token"),
        ("foo | bar", "bar"),
    ];

    for (syn, val) in cases {
        let parsed_syn = SyntaxDefinition::parse(syn).unwrap();
        let validated = RegisteredPropertyValidator::validate_value(&parsed_syn, val, true);
        assert!(
            validated.is_ok(),
            "Expected '{val}' to match syntax '{syn}', got {:?}",
            validated
        );
    }

    // Reject float for <integer>
    let int_syn = SyntaxDefinition::parse("<integer>").unwrap();
    assert!(RegisteredPropertyValidator::validate_value(&int_syn, "3.14", true).is_err());

    // Reject multi-function for single <transform-function>
    let tf_syn = SyntaxDefinition::parse("<transform-function>").unwrap();
    assert!(
        RegisteredPropertyValidator::validate_value(&tf_syn, "rotate(10deg) scale(2)", true)
            .is_err()
    );
}

#[test]
fn test_transform_component_direct_construction_and_css_roundtrip() {
    let ctx = ResolutionContext::default();
    let tf = CssTransformValue::new(vec![
        CssTransformComponent::Translate {
            x: CssNumericValue::unit(CssUnitValue::px(12.0)),
            y: CssNumericValue::unit(CssUnitValue::px(34.0)),
            z: None,
        },
        CssTransformComponent::SkewX {
            ax: CssNumericValue::unit(CssUnitValue::deg(15.0)),
        },
        CssTransformComponent::Scale {
            x: 1.5,
            y: 0.5,
            z: None,
        },
    ])
    .unwrap();

    let css = tf.to_css_string();
    let reparsed = CssTransformValue::parse(&css).unwrap();
    assert!(tf.to_matrix(&ctx).unwrap().approx_eq(&reparsed.to_matrix(&ctx).unwrap(), 1e-9));
}

#[test]
fn test_stress_10000_typed_om_and_color5_operations() {
    let ctx = ResolutionContext::with_viewport_and_font(1440.0, 900.0, 16.0);
    let mut reg = PropertyRegistry::new();
    reg.register(PropertyDefinition::new("--x", "<length>", false, Some("0px")).unwrap())
        .unwrap();
    reg.register(PropertyDefinition::new("--c", "<color>", true, Some("oklch(0.5 0.2 0)")).unwrap())
        .unwrap();

    let keyframes = &[(0.0, "0px"), (0.5, "100px"), (1.0, "200px")];

    for i in 0..2000 {
        let t = f64::from(i) / 2000.0;
        let hue = (f64::from(i) * 0.73) % 360.0;

        // 1. OKLCH -> Rec2020 -> GamutMap to sRGB -> DeltaE check
        let wide = Color5Value::oklch(0.2 + 0.6 * t, 0.35, hue, 0.9);
        let mapped = GamutMapper::map_to_srgb(&wide);
        assert!(GamutMapper::is_in_gamut(&mapped, Color5Space::Srgb));

        // 2. color-mix() in OKLCH
        let mixed = Color5Evaluator::mix_colors(
            Color5Space::Oklch,
            HueInterpolationMethod::Shorter,
            &wide,
            Some(t * 100.0),
            &mapped,
            None,
        )
        .unwrap();
        assert!(mixed.resolved_alpha().is_finite());

        // 3. Matrix inverse stability
        let m = Matrix4x4::translation(t * 100.0, -t * 50.0, t * 10.0)
            .multiply(&Matrix4x4::rotation_3d(1.0, 0.5, 0.25, t * PI))
            .multiply(&Matrix4x4::scaling(1.0 + t, 2.0 - 0.5 * t, 1.0));
        let inv = m.inverse().unwrap();
        assert!(m.multiply(&inv).is_identity(1e-8));

        // 4. @property keyframe interpolation
        let kf = TypedPropertyInterpolator::sample_keyframes(&reg, "--x", keyframes, t, &ctx)
            .unwrap();
        if let CssStyleValue::Numeric(CssNumericValue::Unit(u)) = kf {
            assert!(approx(u.value, t * 200.0, 1e-6));
        } else {
            panic!("expected numeric unit");
        }

        // 5. calc() parse + evaluate
        if i % 4 == 0 {
            let expr = CssNumericValue::parse("calc(10px + 2rem * 1.5 - 1in / 4)").unwrap();
            let ev = expr.evaluate(&ctx).unwrap();
            // 10 + 48 - 24 = 34px
            assert!(approx(ev.value, 34.0, 1e-9));
        }
    }
}

#[test]
fn test_style_property_map_declaration_serialization() {
    let mut map = StylePropertyMap::new();
    map.set_css_text("width", "120px").unwrap();
    map.set_css_text("transform", "translate(10px, 20px) scale(2)").unwrap();
    map.set_css_text("--accent", "oklch(0.6 0.2 240)").unwrap();

    let block = map.serialize_declaration_block();
    assert!(block.contains("width: 120px;"));
    assert!(block.contains("transform: translate(10px, 20px) scale(2, 2);"));
    assert!(block.contains("--accent: oklch(0.6 0.2 240);"));
}

#[test]
fn test_color5_hex_and_legacy_functional_parsers() {
    assert_eq!(Color5Evaluator::evaluate_str("#f0a").unwrap().to_srgb_u8(), [255, 0, 170, 255]);
    assert_eq!(Color5Evaluator::evaluate_str("#f0a8").unwrap().to_srgb_u8(), [255, 0, 170, 136]);
    assert_eq!(
        Color5Evaluator::evaluate_str("#11223344").unwrap().to_srgb_u8(),
        [0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(
        Color5Evaluator::evaluate_str("rgba(10, 20, 30, 50%)").unwrap().to_srgb_u8(),
        [10, 20, 30, 128]
    );
    assert_eq!(
        Color5Evaluator::evaluate_str("hwb(0 0% 0%)").unwrap().to_srgb_u8(),
        [255, 0, 0, 255]
    );
    assert_eq!(
        Color5Evaluator::evaluate_str("hsl(120deg 100% 50%)").unwrap().to_srgb_u8(),
        [0, 255, 0, 255]
    );
    assert_eq!(
        Color5Evaluator::evaluate_str("color(srgb 1 0.5 0 / 0.5)").unwrap().to_srgb_u8(),
        [255, 128, 0, 128]
    );
}

#[test]
fn test_css_style_value_parse_standard_and_custom_properties() {
    let kw = CssStyleValue::parse("display", "initial").unwrap();
    assert_eq!(kw.to_css_string(), "initial");

    let tf = CssStyleValue::parse("transform", "translateX(50px) rotate(45deg)").unwrap();
    assert!(matches!(tf, CssStyleValue::Transform(_)));

    let col = CssStyleValue::parse("background-color", "color-mix(in oklch, red, yellow)").unwrap();
    assert!(matches!(col, CssStyleValue::Color(_)));

    let img = CssStyleValue::parse("background-image", "linear-gradient(red, blue)").unwrap();
    assert!(matches!(img, CssStyleValue::Image(_)));

    let unparsed = CssStyleValue::parse("color", "var(--primary, blue)").unwrap();
    assert!(matches!(unparsed, CssStyleValue::Unparsed(_)));

    let custom = CssStyleValue::parse("--my-var", "10px solid red").unwrap();
    assert!(matches!(custom, CssStyleValue::Unparsed(_)));
}

#[test]
fn test_at_property_stylesheet_override_and_unknown_descriptors() {
    let mut reg = PropertyRegistry::new();
    reg.register_from_at_rule(
        r#"@property --spacing {
            syntax: "<length>";
            inherits: false;
            initial-value: 8px;
            unknown-future-descriptor: 123;
        }"#,
    )
    .unwrap();

    // Later stylesheet @property rule overrides earlier definition
    reg.register_from_at_rule(
        r#"@property --spacing {
            syntax: '<length-percentage>';
            inherits: true;
            initial-value: 16px;
        }"#,
    )
    .unwrap();

    let def = reg.get("--spacing").unwrap();
    assert!(def.inherits);
    assert_eq!(def.syntax.to_syntax_string(), "<length-percentage>");
    assert_eq!(def.initial_value.as_deref(), Some("16px"));
}

#[test]
fn test_color5_gamut_mapping_rec2020_and_a98_rgb() {
    let extreme = Color5Value::oklch(0.65, 0.42, 30.0, 1.0);
    let rec2020 = GamutMapper::map_to_rec2020(&extreme);
    assert_eq!(rec2020.space, Color5Space::Rec2020);
    assert!(GamutMapper::is_in_gamut(&rec2020, Color5Space::Rec2020));

    let a98 = GamutMapper::map_to_gamut(&extreme, Color5Space::A98Rgb);
    assert_eq!(a98.space, Color5Space::A98Rgb);
    assert!(GamutMapper::is_in_gamut(&a98, Color5Space::A98Rgb));

    // Rec.2020 gamut is wider than sRGB, so mapped chroma in Rec.2020 should be >= sRGB mapped chroma
    let srgb = GamutMapper::map_to_srgb(&extreme);
    let c_rec2020 = rec2020.convert_to(Color5Space::Oklch).resolved_channels()[1];
    let c_srgb = srgb.convert_to(Color5Space::Oklch).resolved_channels()[1];
    assert!(c_rec2020 >= c_srgb - 1e-4);
}
