//! W3C CSS Containment Level 3 `@container` Query Parser, Evaluator & Container Query Units
//! (`cqw`, `cqh`, `cqi`, `cqb`, `cqmin`, `cqmax`).
#![forbid(unsafe_code)]

use std::collections::HashMap;

/// `container-type` property values (CSS Containment Level 3 §2.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContainerType {
    #[default]
    Normal,
    Size,
    InlineSize,
}

impl ContainerType {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "size" => Self::Size,
            "inline-size" => Self::InlineSize,
            _ => Self::Normal,
        }
    }

    pub fn supports_inline_size(self) -> bool {
        matches!(self, Self::Size | Self::InlineSize)
    }

    pub fn supports_block_size(self) -> bool {
        matches!(self, Self::Size)
    }
}

/// Measured dimensions and custom properties of an ancestor query container.
#[derive(Debug, Clone, Default)]
pub struct QueryContainerContext {
    pub names: Vec<String>,
    pub container_type: ContainerType,
    pub width: f32,
    pub height: f32,
    pub inline_size: f32,
    pub block_size: f32,
    pub font_size: f32,
    pub custom_props: HashMap<String, String>,
}

impl QueryContainerContext {
    pub fn matches_name(&self, required: Option<&str>) -> bool {
        match required {
            None => true,
            Some(req) => self.names.iter().any(|n| n == req),
        }
    }

    /// Resolves CSS Containment Level 3 container query length units (`cqw`, `cqh`, `cqi`, `cqb`, `cqmin`, `cqmax`).
    pub fn resolve_cq_unit(&self, value: f32, unit: &str) -> Option<f32> {
        match unit.to_ascii_lowercase().as_str() {
            "cqw" => Some(value * self.width * 0.01),
            "cqh" => Some(value * self.height * 0.01),
            "cqi" => Some(value * self.inline_size * 0.01),
            "cqb" => Some(value * self.block_size * 0.01),
            "cqmin" => Some(value * self.inline_size.min(self.block_size) * 0.01),
            "cqmax" => Some(value * self.inline_size.max(self.block_size) * 0.01),
            _ => None,
        }
    }
}

/// Parsed `@container` prelude: optional container name + boolean condition AST.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQuery {
    pub name: Option<String>,
    pub condition: ContainerCondition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl CmpOp {
    fn eval(self, lhs: f32, rhs: f32) -> bool {
        match self {
            Self::Lt => lhs < rhs,
            Self::Le => lhs <= rhs,
            Self::Eq => (lhs - rhs).abs() < 1e-4,
            Self::Ge => lhs >= rhs,
            Self::Gt => lhs > rhs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeFeature {
    Width,
    Height,
    InlineSize,
    BlockSize,
    AspectRatio,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ContainerCondition {
    And(Vec<ContainerCondition>),
    Or(Vec<ContainerCondition>),
    Not(Box<ContainerCondition>),
    SizeCmp { feature: SizeFeature, op: CmpOp, value: f32, unit: String },
    SizeRange {
        feature: SizeFeature,
        lo: f32,
        lo_unit: String,
        lo_op: CmpOp,
        hi_op: CmpOp,
        hi: f32,
        hi_unit: String,
    },
    Orientation(bool), // true = landscape, false = portrait
    StyleProp { name: String, expected: Option<String> },
    Unknown,
}

/// A full `@container` prelude: one or more comma-separated queries
/// (`@container card (width > 30em), (orientation: portrait)`). It holds when any holds.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerQueryList(pub Vec<ContainerQuery>);

/// Parses an `@container` prelude that may hold a comma-separated list of queries.
/// The whole prelude is invalid when any query in it is.
pub fn parse_container_query_list(prelude: &str) -> Result<ContainerQueryList, String> {
    let mut queries = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in prelude.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                queries.push(parse_container_query(&prelude[start..i])?);
                start = i + 1;
            }
            _ => {}
        }
    }
    queries.push(parse_container_query(&prelude[start..])?);
    Ok(ContainerQueryList(queries))
}

impl ContainerQueryList {
    /// Whether any query of the list holds against the ancestor containers (nearest first).
    pub fn evaluate_against_ancestors(&self, ancestors: &[QueryContainerContext]) -> bool {
        self.0.iter().any(|q| q.evaluate_against_ancestors(ancestors))
    }
}

/// Parses an `@container` prelude (everything between `@container` and `{`).
pub fn parse_container_query(prelude: &str) -> Result<ContainerQuery, String> {
    let s = prelude.trim();
    if s.is_empty() {
        return Err("empty @container prelude".into());
    }
    let (name, cond_str) = if !s.starts_with('(')
        && !s.to_ascii_lowercase().starts_with("not ")
        && !s.to_ascii_lowercase().starts_with("not(")
        && !s.to_ascii_lowercase().starts_with("style(")
    {
        match s.find(|c: char| c.is_whitespace() || c == '(') {
            Some(idx) => {
                let n = s[..idx].trim();
                let rest = s[idx..].trim();
                let name = if n.eq_ignore_ascii_case("none") || n.is_empty() {
                    None
                } else {
                    Some(n.to_string())
                };
                (name, rest)
            }
            None => return Err("missing condition in @container".into()),
        }
    } else {
        (None, s)
    };
    let condition = parse_or_expr(cond_str)?;
    Ok(ContainerQuery { name, condition })
}

fn split_top_level_keyword<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;
    let klen = kw.len();

    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            _ => {}
        }
        if depth == 0 && i + klen <= bytes.len() {
            let before_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
            let after_ok = i + klen == bytes.len()
                || bytes[i + klen].is_ascii_whitespace()
                || bytes[i + klen] == b'(';
            if before_ok
                && after_ok
                && s[i..i + klen].eq_ignore_ascii_case(kw)
            {
                parts.push(s[start..i].trim());
                i += klen;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    parts.push(s[start..].trim());
    parts
}

fn parse_or_expr(s: &str) -> Result<ContainerCondition, String> {
    let parts = split_top_level_keyword(s.trim(), "or");
    if parts.len() > 1 {
        let mut out = Vec::with_capacity(parts.len());
        for p in parts {
            out.push(parse_and_expr(p)?);
        }
        return Ok(ContainerCondition::Or(out));
    }
    parse_and_expr(s.trim())
}

fn parse_and_expr(s: &str) -> Result<ContainerCondition, String> {
    let parts = split_top_level_keyword(s.trim(), "and");
    if parts.len() > 1 {
        let mut out = Vec::with_capacity(parts.len());
        for p in parts {
            out.push(parse_unary_expr(p)?);
        }
        return Ok(ContainerCondition::And(out));
    }
    parse_unary_expr(s.trim())
}

fn parse_unary_expr(s: &str) -> Result<ContainerCondition, String> {
    let t = s.trim();
    if let Some(rest) = strip_prefix_ci(t, "not")
        && (rest.starts_with('(') || rest.starts_with(char::is_whitespace))
    {
        return Ok(ContainerCondition::Not(Box::new(parse_unary_expr(rest.trim())?)));
    }
    if let Some(inner) = strip_prefix_ci(t, "style(").and_then(|r| r.strip_suffix(')')) {
        return parse_style_query(inner.trim());
    }
    if let Some(inner) = strip_outer_parens(t) {
        let low = inner.to_ascii_lowercase();
        if split_top_level_keyword(inner, "and").len() > 1
            || split_top_level_keyword(inner, "or").len() > 1
            || low.starts_with("not ")
            || low.starts_with("not(")
            || inner.starts_with('(')
            || low.starts_with("style(")
        {
            return parse_or_expr(inner);
        }
        return parse_feature_expr(inner);
    }
    Ok(ContainerCondition::Unknown)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn strip_outer_parens(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'(') || bytes.last() != Some(&b')') {
        return None;
    }
    let mut depth = 0i32;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 && i + 1 < bytes.len() {
                return None;
            }
        }
    }
    Some(s[1..s.len() - 1].trim())
}

fn parse_style_query(inner: &str) -> Result<ContainerCondition, String> {
    if let Some((prop, val)) = inner.split_once(':') {
        Ok(ContainerCondition::StyleProp {
            name: prop.trim().to_string(),
            expected: Some(val.trim().to_string()),
        })
    } else {
        Ok(ContainerCondition::StyleProp {
            name: inner.trim().to_string(),
            expected: None,
        })
    }
}

fn parse_feature_expr(inner: &str) -> Result<ContainerCondition, String> {
    let t = inner.trim();
    // 1. Legacy `name: value` syntax (including `min-width`, `max-inline-size`, `orientation`)
    if let Some((lhs, rhs)) = t.split_once(':') {
        let prop = lhs.trim().to_ascii_lowercase();
        let val = rhs.trim();
        if prop == "orientation" {
            return match val.to_ascii_lowercase().as_str() {
                "landscape" => Ok(ContainerCondition::Orientation(true)),
                "portrait" => Ok(ContainerCondition::Orientation(false)),
                _ => Ok(ContainerCondition::Unknown),
            };
        }
        let (op, feat_name) = if let Some(rest) = prop.strip_prefix("min-") {
            (CmpOp::Ge, rest)
        } else if let Some(rest) = prop.strip_prefix("max-") {
            (CmpOp::Le, rest)
        } else {
            (CmpOp::Eq, prop.as_str())
        };
        let Some(feature) = parse_size_feature(feat_name) else {
            return Ok(ContainerCondition::Unknown);
        };
        let (num, unit) = parse_dim_or_ratio(val, feature)?;
        return Ok(ContainerCondition::SizeCmp { feature, op, value: num, unit });
    }

    // 2. Range syntax: `400px <= width < 800px` OR `width >= 400px`
    let ops = find_range_ops(t);
    if ops.len() == 2 {
        let (p0, l0, op0) = ops[0];
        let (p1, l1, op1) = ops[1];
        let left_s = t[..p0].trim();
        let mid_s = t[p0 + l0..p1].trim();
        let right_s = t[p1 + l1..].trim();
        let Some(feature) = parse_size_feature(&mid_s.to_ascii_lowercase()) else {
            return Ok(ContainerCondition::Unknown);
        };
        let (lo, lo_unit) = parse_dim_or_ratio(left_s, feature)?;
        let (hi, hi_unit) = parse_dim_or_ratio(right_s, feature)?;
        return Ok(ContainerCondition::SizeRange {
            feature,
            lo,
            lo_unit,
            lo_op: op0,
            hi_op: op1,
            hi,
            hi_unit,
        });
    } else if ops.len() == 1 {
        let (p0, l0, op0) = ops[0];
        let left_s = t[..p0].trim();
        let right_s = t[p0 + l0..].trim();
        if let Some(feature) = parse_size_feature(&left_s.to_ascii_lowercase()) {
            let (val, unit) = parse_dim_or_ratio(right_s, feature)?;
            return Ok(ContainerCondition::SizeCmp { feature, op: op0, value: val, unit });
        }
        if let Some(feature) = parse_size_feature(&right_s.to_ascii_lowercase()) {
            let (val, unit) = parse_dim_or_ratio(left_s, feature)?;
            let flipped = match op0 {
                CmpOp::Lt => CmpOp::Gt,
                CmpOp::Le => CmpOp::Ge,
                CmpOp::Gt => CmpOp::Lt,
                CmpOp::Ge => CmpOp::Le,
                CmpOp::Eq => CmpOp::Eq,
            };
            return Ok(ContainerCondition::SizeCmp { feature, op: flipped, value: val, unit });
        }
    }
    Ok(ContainerCondition::Unknown)
}

fn find_range_ops(s: &str) -> Vec<(usize, usize, CmpOp)> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let next = b.get(i + 1).copied().unwrap_or(0);
        match (b[i], next) {
            (b'<', b'=') => { out.push((i, 2, CmpOp::Le)); i += 2; }
            (b'>', b'=') => { out.push((i, 2, CmpOp::Ge)); i += 2; }
            (b'<', _) => { out.push((i, 1, CmpOp::Lt)); i += 1; }
            (b'>', _) => { out.push((i, 1, CmpOp::Gt)); i += 1; }
            (b'=', _) => { out.push((i, 1, CmpOp::Eq)); i += 1; }
            _ => i += 1,
        }
    }
    out
}

fn parse_size_feature(s: &str) -> Option<SizeFeature> {
    match s {
        "width" => Some(SizeFeature::Width),
        "height" => Some(SizeFeature::Height),
        "inline-size" => Some(SizeFeature::InlineSize),
        "block-size" => Some(SizeFeature::BlockSize),
        "aspect-ratio" => Some(SizeFeature::AspectRatio),
        _ => None,
    }
}

fn parse_dim_or_ratio(s: &str, feat: SizeFeature) -> Result<(f32, String), String> {
    let t = s.trim();
    if feat == SizeFeature::AspectRatio
        && let Some((a, b)) = t.split_once('/')
    {
        let num: f32 = a.trim().parse().map_err(|_| format!("invalid ratio '{t}'"))?;
        let den: f32 = b.trim().parse().map_err(|_| format!("invalid ratio '{t}'"))?;
        if den == 0.0 {
            return Err("zero denominator in aspect-ratio".into());
        }
        return Ok((num / den, String::new()));
    }
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+'))
        .unwrap_or(t.len());
    let num: f32 = t[..split]
        .parse()
        .map_err(|_| format!("invalid container dimension '{t}'"))?;
    let unit = t[split..].trim().to_ascii_lowercase();
    Ok((num, unit))
}

impl ContainerQuery {
    /// Evaluates this `@container` query against an ancestor chain (nearest ancestor first).
    pub fn evaluate_against_ancestors(&self, ancestors: &[QueryContainerContext]) -> bool {
        let needs_size = condition_needs_size(&self.condition);
        for ctx in ancestors {
            if !ctx.matches_name(self.name.as_deref()) {
                continue;
            }
            if needs_size && ctx.container_type == ContainerType::Normal {
                continue;
            }
            return eval_condition(&self.condition, ctx);
        }
        false
    }
}

fn condition_needs_size(cond: &ContainerCondition) -> bool {
    match cond {
        ContainerCondition::And(v) | ContainerCondition::Or(v) => v.iter().any(condition_needs_size),
        ContainerCondition::Not(c) => condition_needs_size(c),
        ContainerCondition::SizeCmp { .. }
        | ContainerCondition::SizeRange { .. }
        | ContainerCondition::Orientation(_) => true,
        ContainerCondition::StyleProp { .. } | ContainerCondition::Unknown => false,
    }
}

fn to_px(val: f32, unit: &str, font_size: f32) -> f32 {
    match unit {
        "px" | "" => val,
        "em" | "rem" => val * if font_size > 0.0 { font_size } else { 16.0 },
        "pt" => val * (96.0 / 72.0),
        _ => val,
    }
}

fn eval_size_feature(feat: SizeFeature, ctx: &QueryContainerContext) -> Option<f32> {
    match feat {
        SizeFeature::Width => ctx.container_type.supports_inline_size().then_some(ctx.width),
        SizeFeature::InlineSize => ctx.container_type.supports_inline_size().then_some(ctx.inline_size),
        SizeFeature::Height => ctx.container_type.supports_block_size().then_some(ctx.height),
        SizeFeature::BlockSize => ctx.container_type.supports_block_size().then_some(ctx.block_size),
        SizeFeature::AspectRatio => {
            if ctx.container_type.supports_block_size() && ctx.height > 0.0 {
                Some(ctx.width / ctx.height)
            } else {
                None
            }
        }
    }
}

fn eval_condition(cond: &ContainerCondition, ctx: &QueryContainerContext) -> bool {
    match cond {
        ContainerCondition::And(list) => list.iter().all(|c| eval_condition(c, ctx)),
        ContainerCondition::Or(list) => list.iter().any(|c| eval_condition(c, ctx)),
        ContainerCondition::Not(c) => !eval_condition(c, ctx),
        ContainerCondition::SizeCmp { feature, op, value, unit } => {
            let Some(actual) = eval_size_feature(*feature, ctx) else {
                return false;
            };
            let target = if *feature == SizeFeature::AspectRatio {
                *value
            } else {
                to_px(*value, unit, ctx.font_size)
            };
            op.eval(actual, target)
        }
        ContainerCondition::SizeRange { feature, lo, lo_unit, lo_op, hi_op, hi, hi_unit } => {
            let Some(actual) = eval_size_feature(*feature, ctx) else {
                return false;
            };
            let lo_v = if *feature == SizeFeature::AspectRatio { *lo } else { to_px(*lo, lo_unit, ctx.font_size) };
            let hi_v = if *feature == SizeFeature::AspectRatio { *hi } else { to_px(*hi, hi_unit, ctx.font_size) };
            lo_op.eval(lo_v, actual) && hi_op.eval(actual, hi_v)
        }
        ContainerCondition::Orientation(want_landscape) => {
            if !ctx.container_type.supports_block_size() {
                return false;
            }
            (ctx.width >= ctx.height) == *want_landscape
        }
        ContainerCondition::StyleProp { name, expected } => match (ctx.custom_props.get(name), expected) {
            (Some(actual), Some(exp)) => actual.trim() == exp.trim(),
            (Some(actual), None) => !actual.trim().is_empty(),
            (None, _) => false,
        },
        ContainerCondition::Unknown => false,
    }
}
