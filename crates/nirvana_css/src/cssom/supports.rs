//! Feature queries: the `@supports` rule and `CSS.supports()`.
//!
//! A condition is checked with the same property grammar that `element.style`
//! uses ([`DeclarationBlock::set_property`]), so a page sees one answer to
//! "does this engine understand `display: grid`?" whether it asks from a style
//! sheet or from script.
//!
//! Grammar (CSS Conditional 3 §6.1, Conditional 4 `selector()`, Conditional 5
//! `font-tech()` / `font-format()`):
//!
//! ```text
//! <supports-condition> = not <supports-in-parens>
//!                      | <supports-in-parens> [ and <supports-in-parens> ]*
//!                      | <supports-in-parens> [ or <supports-in-parens> ]*
//! <supports-in-parens> = ( <supports-condition> ) | <supports-feature> | <general-enclosed>
//! <supports-feature>   = ( <declaration> ) | selector( <complex-selector> )
//!                      | font-tech( <font-tech> ) | font-format( <font-format> )
//! ```
//!
//! `<general-enclosed>` (an unknown function or a parenthesised block that is
//! neither a condition nor a declaration) is valid and evaluates to false.

use super::declarations::{Context, DeclarationBlock};
use super::selectors::{Namespaces, parse_selector_cvs};
use super::syntax::{Cv, Tok, parse_components, serialize_raw, split_commas, trim_ws};

/// `CSS.supports(property, value)`: whether `property` is a property this engine
/// knows and `value` parses for it. Custom properties take any value.
pub fn supports_declaration(property: &str, value: &str) -> bool {
    if property.starts_with("--") && property.len() > 2 {
        return valid_custom_value(&parse_components(value));
    }
    if property.trim() != property || property.is_empty() {
        return false;
    }
    let lower = property.to_ascii_lowercase();
    if NOT_RENDERED.iter().any(|p| lower == *p || lower.starts_with(&format!("{p}-"))) || uses_unrendered_function(value) {
        return false;
    }
    let mut block = DeclarationBlock::with_context(Context::Style);
    block.set_property(property, value, "")
}

/// `CSS.supports(conditionText)`: the text as a `<supports-condition>`, or failing
/// that, the text wrapped in parentheses (so `"display: grid"` works).
pub fn supports_condition_text(text: &str) -> bool {
    if evaluate(&parse_components(text)) == Some(true) {
        return true;
    }
    evaluate(&parse_components(&format!("({text})"))) == Some(true)
}

/// Evaluates an `@supports` prelude. `None` means the prelude does not match the
/// grammar, which makes the whole rule invalid.
pub fn evaluate(cvs: &[Cv]) -> Option<bool> {
    let items: Vec<&Cv> = cvs.iter().filter(|c| !c.is_ws()).collect();
    let (first, rest) = items.split_first()?;
    if first.is_ident("not") {
        // `not` takes exactly one term, and needs whitespace before it (a `not(`
        // would have been a function token).
        if rest.len() != 1 {
            return None;
        }
        return in_parens(rest[0]).map(|v| !v);
    }
    let mut value = in_parens(first)?;
    let mut op: Option<bool> = None;
    let mut i = 0;
    while i < rest.len() {
        let is_and = if rest[i].is_ident("and") {
            true
        } else if rest[i].is_ident("or") {
            false
        } else {
            return None;
        };
        // `and` and `or` cannot be mixed at one level without parentheses.
        if op.is_some_and(|o| o != is_and) {
            return None;
        }
        op = Some(is_and);
        let term = in_parens(rest.get(i + 1)?)?;
        value = if is_and { value && term } else { value || term };
        i += 2;
    }
    Some(value)
}

/// One `<supports-in-parens>`.
fn in_parens(cv: &Cv) -> Option<bool> {
    match cv {
        Cv::Block { open: '(', body } => {
            let body = trim_ws(body);
            if let Some(v) = evaluate(body) {
                return Some(v);
            }
            if let Some(v) = declaration(body) {
                return Some(v);
            }
            Some(false)
        }
        Cv::Function { name, args } => Some(match name.to_ascii_lowercase().as_str() {
            "selector" => supports_selector(args),
            "font-tech" => single_ident(args).is_some_and(|t| FONT_TECHS.contains(&t.as_str())),
            "font-format" => single_ident_or_string(args).is_some_and(|t| FONT_FORMATS.contains(&t.as_str())),
            "at-rule" => supports_at_rule(args),
            _ => false,
        }),
        _ => None,
    }
}

/// `( <declaration> )`: `Some(result)` when the body is shaped like a declaration.
fn declaration(body: &[Cv]) -> Option<bool> {
    let name = body.first()?.ident()?;
    let mut i = 1;
    while body.get(i).is_some_and(Cv::is_ws) {
        i += 1;
    }
    if !matches!(body.get(i), Some(Cv::Token(Tok::Colon))) {
        return None;
    }
    let value = strip_important(trim_ws(&body[i + 1..]));
    if name.starts_with("--") && name.len() > 2 {
        return Some(valid_custom_value(value));
    }
    if value.is_empty() {
        return Some(false);
    }
    Some(supports_declaration(name, &serialize_raw(value)))
}

/// The value without a trailing `!important` (a declaration may carry one).
fn strip_important(value: &[Cv]) -> &[Cv] {
    let n = value.len();
    if n >= 2 && value[n - 1].is_ident("important") {
        let mut j = n - 1;
        while j > 0 && value[j - 1].is_ws() {
            j -= 1;
        }
        if j > 0 && value[j - 1].is_delim('!') {
            return trim_ws(&value[..j - 1]);
        }
    }
    value
}

/// A custom property's value: anything but a stray `;`, `!` or closing bracket.
fn valid_custom_value(value: &[Cv]) -> bool {
    !value.iter().any(|c| {
        matches!(
            c,
            Cv::Token(Tok::Semicolon | Tok::BadStr | Tok::BadUrl | Tok::CloseParen | Tok::CloseSquare | Tok::CloseCurly)
        ) || c.is_delim('!')
    })
}

/// `selector(<complex-selector>)`: one selector, which this engine can match.
fn supports_selector(args: &[Cv]) -> bool {
    let args = trim_ws(args);
    if args.is_empty() || split_commas(args).len() != 1 {
        return false;
    }
    parse_selector_cvs(args, &Namespaces::default(), false).is_some()
}

/// `at-rule(@name)` (CSS Conditional 5): whether the style sheet parser knows the
/// at-rule. Only the bare at-keyword is accepted, without a prelude or descriptors.
fn supports_at_rule(args: &[Cv]) -> bool {
    let args = trim_ws(args);
    match args {
        [Cv::Token(Tok::AtKeyword(name))] => AT_RULES.contains(&name.to_ascii_lowercase().as_str()),
        _ => false,
    }
}

/// At-rules the style sheet parser handles (`@charset` is not an at-rule).
const AT_RULES: &[&str] = &[
    "media",
    "supports",
    "import",
    "namespace",
    "font-face",
    "keyframes",
    "-webkit-keyframes",
    "layer",
    "container",
    "scope",
    "counter-style",
    "page",
    "property",
    "starting-style",
    "font-feature-values",
    "font-palette-values",
    // Inside @font-feature-values.
    "swash",
    "annotation",
    "ornaments",
    "stylistic",
    "styleset",
    "character-variant",
    "historical-forms",
];

fn single_ident(args: &[Cv]) -> Option<String> {
    let args = trim_ws(args);
    (args.len() == 1).then(|| args[0].ident().map(str::to_ascii_lowercase)).flatten()
}

fn single_ident_or_string(args: &[Cv]) -> Option<String> {
    let args = trim_ws(args);
    if args.len() != 1 {
        return None;
    }
    match &args[0] {
        Cv::Token(Tok::Ident(s)) => Some(s.to_ascii_lowercase()),
        _ => None,
    }
}

/// Properties the CSSOM can parse but the renderer does not apply yet: pages that
/// test for them take their fallback path instead of one that would not render.
const NOT_RENDERED: &[&str] = &[
    "anchor-name",
    "anchor-scope",
    "position-anchor",
    "position-area",
    "position-try",
    "position-visibility",
    "view-transition-name",
    "view-transition-class",
];

/// Whether a value uses anchor positioning functions, which do not lay out yet.
fn uses_unrendered_function(value: &str) -> bool {
    let v = value.to_ascii_lowercase();
    v.contains("anchor(") || v.contains("anchor-size(")
}

/// Font technologies the font loader understands (`@font-face src: tech()`).
const FONT_TECHS: &[&str] = &["features-opentype", "variations"];

/// Font container formats the font loader decodes.
const FONT_FORMATS: &[&str] = &["opentype", "truetype", "woff", "woff2", "collection"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_use_the_property_grammar() {
        assert!(supports_declaration("display", "grid"));
        assert!(supports_declaration("DISPLAY", "flex"));
        assert!(!supports_declaration("display", "nonsense-value"));
        assert!(!supports_declaration("not-a-property", "1"));
        assert!(supports_declaration("--anything", "goes here"));
        assert!(supports_declaration("color", "var(--x)"));
        // Math functions are checked against the type the property takes.
        assert!(supports_declaration("width", "calc(1px + 10%)"));
        assert!(!supports_declaration("width", "calc(1deg)"));
        assert!(!supports_declaration("width", "calc(0)"));
        assert!(supports_declaration("opacity", "calc(0.5)"));
        assert!(supports_declaration("opacity", "50%"));
        assert!(!supports_declaration("flex-grow", "50%"));
        // Shadows have a grammar of their own.
        assert!(supports_declaration("box-shadow", "0 0 10px rgba(0, 0, 0, 0.5)"));
        assert!(supports_declaration("box-shadow", "inset 0 1px 0 #fff, 0 0 2px red"));
        assert!(supports_declaration("box-shadow", "red 1px 1px 2px 3px inset"));
        assert!(!supports_declaration("box-shadow", "1s"));
        assert!(supports_declaration("text-shadow", "1px 1px 2px black, 0 0 1em blue"));
        assert!(!supports_declaration("text-shadow", "1px 1px 2px 3px"));
        assert!(!supports_declaration("color", ""));
        assert!(supports_declaration("color", "revert-rule"));
        // Parsed but not rendered: reported as unsupported so pages use their fallback.
        assert!(!supports_declaration("anchor-name", "--a"));
        assert!(!supports_declaration("top", "anchor(--a top)"));
        assert!(!supports_declaration("view-transition-name", "hero"));
    }

    #[test]
    fn conditions_combine() {
        assert!(supports_condition_text("(display: grid) and (color: red)"));
        assert!(!supports_condition_text("(display: grid) and (color: 12px)"));
        assert!(supports_condition_text("(display: nope) or (color: red)"));
        assert!(supports_condition_text("not (display: nope)"));
        assert!(!supports_condition_text("not (display: grid)"));
        // Mixed and/or needs parentheses.
        assert!(!supports_condition_text("(color: red) and (color: red) or (color: red)"));
        assert!(supports_condition_text("((color: red) and (color: red)) or (color: blue)"));
        // The bare form is wrapped in parentheses.
        assert!(supports_condition_text("color: red"));
        assert!(supports_condition_text("(color: red !important)"));
        // `not(` and `and(` are function tokens, so not keywords.
        assert!(!supports_condition_text("not(color: blue)"));
        assert!(!supports_condition_text("(color: red) and(color: blue)"));
        // General enclosed is false, not invalid.
        assert!(supports_condition_text("(unknown stuff) or (color: red)"));
        assert!(!supports_condition_text("unknown(stuff)"));
    }

    #[test]
    fn selectors_and_fonts() {
        assert!(supports_condition_text("selector(div > p:hover)"));
        assert!(supports_condition_text("selector(:is(a, b))"));
        assert!(!supports_condition_text("selector(div, p)"));
        assert!(!supports_condition_text("selector(:made-up)"));
        assert!(supports_condition_text("font-format(woff2)"));
        assert!(!supports_condition_text("font-format(embedded-opentype)"));
        assert!(supports_condition_text("font-tech(variations)"));
        assert!(!supports_condition_text("font-tech(incremental)"));
        assert!(supports_condition_text("at-rule(@supports)"));
        assert!(supports_condition_text("at-rule( @media ) and (color: red)"));
        assert!(supports_condition_text("not at-rule(@doesnotexist)"));
        assert!(!supports_condition_text("at-rule(@charset)"));
        assert!(!supports_condition_text("at-rule(@counter-style; system: fixed)"));
        assert!(supports_condition_text("at-rule(@support\\73)"));
    }

    #[test]
    fn style_sheets_keep_only_supported_blocks() {
        let sheet = crate::parse_css(
            "@supports (display: grid) { .a { color: red } }
             @supports (display: nonsense) { .b { color: red } }
             @supports not (display: nonsense) { .c { color: red } }
             @supports (transform: rotate(45deg)) and (width: calc(1px + 2%)) { .d { color: red } }
             @supports (width: calc(1deg)) { .e { color: red } }
             @supports selector(:has(> p)) { .f { color: red } }
             .g { @supports (display: nonsense) { color: blue } }",
        );
        let text = format!("{:?}", sheet.rules);
        for kept in ["\"a\"", "\"c\"", "\"d\"", "\"f\""] {
            assert!(text.contains(kept), "{kept} should be kept: {text}");
        }
        for dropped in ["\"b\"", "\"e\""] {
            assert!(!text.contains(dropped), "{dropped} should be dropped");
        }
        assert!(!text.contains("Blue") && !text.to_lowercase().contains("blue"), "nested unsupported block dropped");
    }
}
