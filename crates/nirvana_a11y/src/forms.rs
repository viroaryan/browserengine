//! HTML5 Constraint Validation Engine (`ValidityState`), Pure-Rust `pattern` Matcher,
//! Calendar/Numeric/Email/URL Validators, and Form Submission Encoders
//! (`application/x-www-form-urlencoded`, `multipart/form-data`, `text/plain`).
//!
//! Implements WHATWG HTML Standard §4.10.21 (Constraints) and §4.10.21.5–8 (Form submission).

use std::fmt::Write as _;

use nirvana_dom::node::{NodeData, NodeId};
use nirvana_dom::tree::DomTree;

use crate::aria::is_in_disabled_fieldset;

// ============================================================================
// ValidityState (WHATWG HTML §4.10.21.3)
// ============================================================================

/// Standard HTML5 `ValidityState` flags for a form control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ValidityState {
    pub value_missing: bool,
    pub type_mismatch: bool,
    pub pattern_mismatch: bool,
    pub too_long: bool,
    pub too_short: bool,
    pub range_underflow: bool,
    pub range_overflow: bool,
    pub step_mismatch: bool,
    pub bad_input: bool,
    pub custom_error: bool,
}

impl ValidityState {
    /// Returns `true` iff every constraint error flag is `false`.
    #[inline]
    pub const fn valid(&self) -> bool {
        !(self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error)
    }

    /// Returns a standard human-readable validation message describing the primary failure.
    pub fn validation_message(&self, custom_message: &str) -> String {
        if self.custom_error && !custom_message.is_empty() {
            return custom_message.to_string();
        }
        if self.bad_input {
            return "Please enter a valid value.".to_string();
        }
        if self.value_missing {
            return "Please fill out this field.".to_string();
        }
        if self.type_mismatch {
            return "Please enter a value matching the requested format.".to_string();
        }
        if self.pattern_mismatch {
            return "Please match the requested pattern.".to_string();
        }
        if self.too_short {
            return "Please lengthen this text to meet the minimum length.".to_string();
        }
        if self.too_long {
            return "Please shorten this text to meet the maximum length.".to_string();
        }
        if self.range_underflow {
            return "Value must be greater than or equal to the minimum.".to_string();
        }
        if self.range_overflow {
            return "Value must be less than or equal to the maximum.".to_string();
        }
        if self.step_mismatch {
            return "Please enter a valid step value.".to_string();
        }
        String::new()
    }
}

// ============================================================================
// Form Control Types & DOM Extraction
// ============================================================================

/// HTML5 `<input type="...">` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputType {
    #[default]
    Text,
    Search,
    Tel,
    Url,
    Email,
    Password,
    Date,
    Month,
    Week,
    Time,
    DatetimeLocal,
    Number,
    Range,
    Color,
    Checkbox,
    Radio,
    File,
    Submit,
    Image,
    Reset,
    Button,
    Hidden,
}

impl InputType {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "search" => Self::Search,
            "tel" => Self::Tel,
            "url" => Self::Url,
            "email" => Self::Email,
            "password" => Self::Password,
            "date" => Self::Date,
            "month" => Self::Month,
            "week" => Self::Week,
            "time" => Self::Time,
            "datetime-local" => Self::DatetimeLocal,
            "number" => Self::Number,
            "range" => Self::Range,
            "color" => Self::Color,
            "checkbox" => Self::Checkbox,
            "radio" => Self::Radio,
            "file" => Self::File,
            "submit" => Self::Submit,
            "image" => Self::Image,
            "reset" => Self::Reset,
            "button" => Self::Button,
            "hidden" => Self::Hidden,
            _ => Self::Text,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Search => "search",
            Self::Tel => "tel",
            Self::Url => "url",
            Self::Email => "email",
            Self::Password => "password",
            Self::Date => "date",
            Self::Month => "month",
            Self::Week => "week",
            Self::Time => "time",
            Self::DatetimeLocal => "datetime-local",
            Self::Number => "number",
            Self::Range => "range",
            Self::Color => "color",
            Self::Checkbox => "checkbox",
            Self::Radio => "radio",
            Self::File => "file",
            Self::Submit => "submit",
            Self::Image => "image",
            Self::Reset => "reset",
            Self::Button => "button",
            Self::Hidden => "hidden",
        }
    }

    /// True if this input type participates in HTML5 constraint validation.
    pub const fn is_candidate_for_constraint_validation(self) -> bool {
        !matches!(
            self,
            Self::Hidden | Self::Reset | Self::Button | Self::Submit | Self::Image
        )
    }
}

/// Kind of HTML form-associated control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormControlKind {
    Input(InputType),
    Textarea,
    Select,
    Button,
}

/// A single `<option>` inside a `<select>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub selected: bool,
    pub disabled: bool,
    /// True if this option is the HTML5 placeholder label option (first child, empty value, non-multiple, size <= 1).
    pub is_placeholder: bool,
}

/// An uploaded file entry for `<input type="file">`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormFile {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Complete constraint-validation model of an HTML form control.
#[derive(Debug, Clone, PartialEq)]
pub struct FormControl {
    pub name: String,
    pub kind: FormControlKind,
    pub value: String,
    pub checked: bool,
    /// Whether the user has edited the value (relevant for `tooLong`/`tooShort` per HTML5).
    pub dirty: bool,
    pub required: bool,
    pub disabled: bool,
    pub readonly: bool,
    pub multiple: bool,
    pub min: Option<String>,
    pub max: Option<String>,
    pub step: Option<String>,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
    pub pattern: Option<String>,
    pub custom_validity: String,
    pub options: Vec<SelectOption>,
    pub files: Vec<FormFile>,
    /// For `<input type="radio">`: whether any radio in the same named group is checked.
    pub radio_group_checked: bool,
}

impl FormControl {
    /// Creates a new `<input>` control with default state.
    pub fn new_input(input_type: InputType, name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: FormControlKind::Input(input_type),
            value: value.into(),
            checked: false,
            dirty: true,
            required: false,
            disabled: false,
            readonly: false,
            multiple: false,
            min: None,
            max: None,
            step: None,
            min_length: None,
            max_length: None,
            pattern: None,
            custom_validity: String::new(),
            options: Vec::new(),
            files: Vec::new(),
            radio_group_checked: false,
        }
    }

    /// Creates a new `<textarea>` control.
    pub fn new_textarea(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            kind: FormControlKind::Textarea,
            ..Self::new_input(InputType::Text, name, value)
        }
    }

    /// Creates a new `<select>` control.
    pub fn new_select(name: impl Into<String>, options: Vec<SelectOption>) -> Self {
        Self {
            kind: FormControlKind::Select,
            options,
            ..Self::new_input(InputType::Text, name, "")
        }
    }

    /// Extracts a [`FormControl`] from a DOM element node (`<input>`, `<textarea>`, `<select>`, `<button>`).
    pub fn from_dom_node(dom: &DomTree, node: NodeId) -> Option<Self> {
        let tag = dom.tag_name(node)?;
        let kind = match tag {
            "input" => {
                let ty = dom
                    .get_attribute(node, "type")
                    .map(InputType::parse)
                    .unwrap_or(InputType::Text);
                FormControlKind::Input(ty)
            }
            "textarea" => FormControlKind::Textarea,
            "select" => FormControlKind::Select,
            "button" => FormControlKind::Button,
            _ => return None,
        };

        let name = dom.get_attribute(node, "name").unwrap_or("").to_string();
        let disabled =
            dom.get_attribute(node, "disabled").is_some() || is_in_disabled_fieldset(dom, node);
        let readonly = dom.get_attribute(node, "readonly").is_some();
        let required = dom.get_attribute(node, "required").is_some();
        let multiple = dom.get_attribute(node, "multiple").is_some();
        let checked = dom.get_attribute(node, "checked").is_some();

        let value = match kind {
            FormControlKind::Textarea => {
                if let Some(v) = dom.get_attribute(node, "value") {
                    v.to_string()
                } else {
                    collect_plain_text(dom, node)
                }
            }
            _ => dom.get_attribute(node, "value").unwrap_or("").to_string(),
        };

        let options = if kind == FormControlKind::Select {
            extract_select_options(dom, node, multiple)
        } else {
            Vec::new()
        };

        let min = dom.get_attribute(node, "min").map(ToString::to_string);
        let max = dom.get_attribute(node, "max").map(ToString::to_string);
        let step = dom.get_attribute(node, "step").map(ToString::to_string);
        let min_length = dom
            .get_attribute(node, "minlength")
            .and_then(|s| s.trim().parse::<usize>().ok());
        let max_length = dom
            .get_attribute(node, "maxlength")
            .and_then(|s| s.trim().parse::<usize>().ok());
        let pattern = dom.get_attribute(node, "pattern").map(ToString::to_string);

        Some(Self {
            name,
            kind,
            value,
            checked,
            dirty: true,
            required,
            disabled,
            readonly,
            multiple,
            min,
            max,
            step,
            min_length,
            max_length,
            pattern,
            custom_validity: String::new(),
            options,
            files: Vec::new(),
            radio_group_checked: checked,
        })
    }

    /// True if this control is barred from constraint validation (disabled, readonly, or non-validatable type).
    pub fn is_barred_from_validation(&self) -> bool {
        if self.disabled {
            return true;
        }
        match self.kind {
            FormControlKind::Button => true,
            FormControlKind::Textarea => self.readonly,
            FormControlKind::Select => false,
            FormControlKind::Input(ty) => {
                !ty.is_candidate_for_constraint_validation()
                    || (self.readonly
                        && !matches!(ty, InputType::Checkbox | InputType::Radio | InputType::Range))
            }
        }
    }

    /// Runs the full HTML5 constraint validation algorithm and returns [`ValidityState`].
    pub fn validate(&self) -> ValidityState {
        let mut state = ValidityState::default();

        if self.is_barred_from_validation() {
            return state;
        }

        if !self.custom_validity.is_empty() {
            state.custom_error = true;
        }

        match self.kind {
            FormControlKind::Button => state,
            FormControlKind::Textarea => {
                if self.required && self.value.is_empty() {
                    state.value_missing = true;
                }
                self.check_length_constraints(&mut state);
                state
            }
            FormControlKind::Select => {
                if self.required {
                    let has_valid_selection = self
                        .options
                        .iter()
                        .any(|o| o.selected && !o.disabled && !o.is_placeholder);
                    if !has_valid_selection {
                        state.value_missing = true;
                    }
                }
                state
            }
            FormControlKind::Input(ty) => {
                self.validate_input(ty, &mut state);
                state
            }
        }
    }

    /// Convenience helper equivalent to HTML `control.checkValidity()`.
    #[inline]
    pub fn check_validity(&self) -> bool {
        self.validate().valid()
    }

    fn check_length_constraints(&self, state: &mut ValidityState) {
        if !self.dirty || self.value.is_empty() {
            return;
        }
        // HTML5 measures maxlength/minlength in UTF-16 code units.
        let len_utf16: usize = self.value.encode_utf16().count();
        if let Some(max_l) = self.max_length
            && len_utf16 > max_l
        {
            state.too_long = true;
        }
        if let Some(min_l) = self.min_length
            && len_utf16 < min_l
        {
            state.too_short = true;
        }
    }

    fn check_pattern_constraint(&self, state: &mut ValidityState) {
        let Some(pat) = &self.pattern else {
            return;
        };
        if self.value.is_empty() {
            return;
        }
        if self.multiple && self.kind == FormControlKind::Input(InputType::Email) {
            for item in self.value.split(',') {
                if let Ok(false) = matches_html_pattern(pat, item.trim()) {
                    state.pattern_mismatch = true;
                    break;
                }
            }
        } else if let Ok(false) = matches_html_pattern(pat, &self.value) {
            state.pattern_mismatch = true;
        }
    }

    fn validate_input(&self, ty: InputType, state: &mut ValidityState) {
        match ty {
            InputType::Text | InputType::Search | InputType::Tel | InputType::Password => {
                if self.required && self.value.is_empty() {
                    state.value_missing = true;
                }
                self.check_length_constraints(state);
                self.check_pattern_constraint(state);
            }
            InputType::Email => {
                if self.required && self.value.is_empty() {
                    state.value_missing = true;
                }
                if !self.value.is_empty() {
                    if self.multiple {
                        let any_invalid = self
                            .value
                            .split(',')
                            .any(|part| !is_valid_email(part.trim()));
                        if any_invalid {
                            state.type_mismatch = true;
                        }
                    } else if !is_valid_email(self.value.trim()) {
                        state.type_mismatch = true;
                    }
                }
                self.check_length_constraints(state);
                self.check_pattern_constraint(state);
            }
            InputType::Url => {
                if self.required && self.value.is_empty() {
                    state.value_missing = true;
                }
                if !self.value.is_empty() && !is_valid_url(self.value.trim()) {
                    state.type_mismatch = true;
                }
                self.check_length_constraints(state);
                self.check_pattern_constraint(state);
            }
            InputType::Number => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_valid_float(self.value.trim()) {
                        Some(val) => {
                            let min_v = self.min.as_deref().and_then(parse_finite_f64);
                            let max_v = self.max.as_deref().and_then(parse_finite_f64);
                            self.check_numeric_range_and_step(val, min_v, max_v, 0.0, 1.0, state);
                        }
                        _ => state.bad_input = true,
                    }
                }
            }
            InputType::Range => {
                let min_v = self.min.as_deref().and_then(parse_finite_f64).unwrap_or(0.0);
                let max_v = self
                    .max
                    .as_deref()
                    .and_then(parse_finite_f64)
                    .unwrap_or(100.0);
                let val = if self.value.trim().is_empty() {
                    if max_v < min_v {
                        min_v
                    } else {
                        min_v + (max_v - min_v) * 0.5
                    }
                } else {
                    match parse_valid_float(self.value.trim()) {
                        Some(v) => v,
                        _ => {
                            state.bad_input = true;
                            return;
                        }
                    }
                };
                self.check_numeric_range_and_step(
                    val,
                    Some(min_v),
                    Some(max_v),
                    min_v,
                    1.0,
                    state,
                );
            }
            InputType::Date => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_html_date(self.value.trim())
                        .map(|(y, m, d)| date_to_days_since_epoch(y, m, d) as f64)
                    {
                        Some(days) => {
                            let min_v = self.min.as_deref().and_then(|s| {
                                parse_html_date(s.trim())
                                    .map(|(y, m, d)| date_to_days_since_epoch(y, m, d) as f64)
                            });
                            let max_v = self.max.as_deref().and_then(|s| {
                                parse_html_date(s.trim())
                                    .map(|(y, m, d)| date_to_days_since_epoch(y, m, d) as f64)
                            });
                            self.check_numeric_range_and_step(days, min_v, max_v, 0.0, 1.0, state);
                        }
                        None => state.bad_input = true,
                    }
                }
            }
            InputType::Month => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_html_month(self.value.trim()) {
                        Some(m) => {
                            let min_v = self
                                .min
                                .as_deref()
                                .and_then(|s| parse_html_month(s.trim()).map(|x| x as f64));
                            let max_v = self
                                .max
                                .as_deref()
                                .and_then(|s| parse_html_month(s.trim()).map(|x| x as f64));
                            self.check_numeric_range_and_step(
                                m as f64, min_v, max_v, 0.0, 1.0, state,
                            );
                        }
                        None => state.bad_input = true,
                    }
                }
            }
            InputType::Week => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_html_week(self.value.trim()) {
                        Some((y, w)) => {
                            let val = week_to_ordinal(y, w) as f64;
                            let min_v = self.min.as_deref().and_then(|s| {
                                parse_html_week(s.trim()).map(|(y2, w2)| week_to_ordinal(y2, w2) as f64)
                            });
                            let max_v = self.max.as_deref().and_then(|s| {
                                parse_html_week(s.trim()).map(|(y2, w2)| week_to_ordinal(y2, w2) as f64)
                            });
                            self.check_numeric_range_and_step(val, min_v, max_v, 0.0, 1.0, state);
                        }
                        None => state.bad_input = true,
                    }
                }
            }
            InputType::Time => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_html_time(self.value.trim()) {
                        Some(secs) => {
                            let min_v = self
                                .min
                                .as_deref()
                                .and_then(|s| parse_html_time(s.trim()));
                            let max_v = self
                                .max
                                .as_deref()
                                .and_then(|s| parse_html_time(s.trim()));
                            // Default step for <input type="time"> is 60 seconds.
                            self.check_numeric_range_and_step(secs, min_v, max_v, 0.0, 60.0, state);
                        }
                        None => state.bad_input = true,
                    }
                }
            }
            InputType::DatetimeLocal => {
                if self.required && self.value.trim().is_empty() {
                    state.value_missing = true;
                }
                if !self.value.trim().is_empty() {
                    match parse_html_datetime_local(self.value.trim()) {
                        Some(secs) => {
                            let min_v = self
                                .min
                                .as_deref()
                                .and_then(|s| parse_html_datetime_local(s.trim()));
                            let max_v = self
                                .max
                                .as_deref()
                                .and_then(|s| parse_html_datetime_local(s.trim()));
                            self.check_numeric_range_and_step(secs, min_v, max_v, 0.0, 60.0, state);
                        }
                        None => state.bad_input = true,
                    }
                }
            }
            InputType::Color => {
                if !self.value.is_empty() && !is_valid_color(self.value.trim()) {
                    state.bad_input = true;
                }
            }
            InputType::Checkbox => {
                if self.required && !self.checked {
                    state.value_missing = true;
                }
            }
            InputType::Radio => {
                if self.required && !self.checked && !self.radio_group_checked {
                    state.value_missing = true;
                }
            }
            InputType::File => {
                if self.required && self.files.is_empty() && self.value.is_empty() {
                    state.value_missing = true;
                }
            }
            InputType::Submit | InputType::Image | InputType::Reset | InputType::Button | InputType::Hidden => {}
        }
    }

    fn check_numeric_range_and_step(
        &self,
        val: f64,
        min_v: Option<f64>,
        max_v: Option<f64>,
        default_base: f64,
        default_step: f64,
        state: &mut ValidityState,
    ) {
        if let Some(min) = min_v
            && val < min - 1e-9
        {
            state.range_underflow = true;
        }
        if let Some(max) = max_v
            && val > max + 1e-9
        {
            state.range_overflow = true;
        }

        if let Some(step_raw) = &self.step {
            let trimmed = step_raw.trim();
            if trimmed.eq_ignore_ascii_case("any") {
                return;
            }
            let step = parse_finite_f64(trimmed)
                .filter(|&s| s > 0.0)
                .unwrap_or(default_step);
            let base = min_v.unwrap_or(default_base);
            if check_step_mismatch(val, base, step) {
                state.step_mismatch = true;
            }
        } else {
            let base = min_v.unwrap_or(default_base);
            if check_step_mismatch(val, base, default_step) {
                state.step_mismatch = true;
            }
        }
    }
}

/// A valid floating-point number (HTML §2.3.4.3): an optional `-`, digits and/or a `.`
/// with digits after it, then an optional exponent. Rust's own parse also takes `+5`,
/// `1.`, `inf` and `NaN`, which a number field must report as bad input.
fn parse_valid_float(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = usize::from(b.first() == Some(&b'-'));
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut mantissa_digits = i - int_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return None;
        }
        mantissa_digits += i - frac_start;
    }
    if mantissa_digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_finite_f64(s: &str) -> Option<f64> {
    let v = s.trim().parse::<f64>().ok()?;
    if v.is_finite() { Some(v) } else { None }
}

/// Checks whether `(val - base)` is an integer multiple of `step` within IEEE-754 tolerance.
pub fn check_step_mismatch(val: f64, base: f64, step: f64) -> bool {
    if step <= 0.0 || !step.is_finite() {
        return false;
    }
    let diff = (val - base) / step;
    let nearest = diff.round();
    (diff - nearest).abs() > 1e-6
}

// ============================================================================
// Primitive Type Validators (Email, URL, Color, Date/Time/Month/Week)
// ============================================================================

/// Validates an email address per WHATWG HTML5 §4.10.5.1.5.
pub fn is_valid_email(s: &str) -> bool {
    if s.is_empty() || s.len() > 254 {
        return false;
    }
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let valid_local_char = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'/'
                    | b'='
                    | b'?'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'{'
                    | b'|'
                    | b'}'
                    | b'~'
                    | b'-'
            )
    };
    if !local.bytes().all(valid_local_char) {
        return false;
    }

    // Domain: dot-separated labels, each 1..=63 chars of [a-zA-Z0-9-], not starting/ending with '-'
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

/// Validates an absolute URL per WHATWG HTML5 `<input type="url">`.
pub fn is_valid_url(s: &str) -> bool {
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    if scheme.is_empty() {
        return false;
    }
    let sbytes = scheme.as_bytes();
    if !sbytes[0].is_ascii_alphabetic() {
        return false;
    }
    if !sbytes
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return false;
    }
    let scheme_low = scheme.to_ascii_lowercase();
    if matches!(
        scheme_low.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp"
    ) {
        let Some(after_slashes) = rest.strip_prefix("//") else {
            return false;
        };
        let authority = after_slashes
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if host_port.is_empty() {
            return false;
        }
        // Check IPv6 bracketed host or normal host[:port]
        if let Some(after_open) = host_port.strip_prefix('[') {
            let Some((v6, after_close)) = after_open.split_once(']') else {
                return false;
            };
            if v6.is_empty() {
                return false;
            }
            if let Some(port_s) = after_close.strip_prefix(':') {
                if port_s.parse::<u16>().is_err() {
                    return false;
                }
            } else if !after_close.is_empty() {
                return false;
            }
        } else {
            let (host, port_opt) = match host_port.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (host_port, None),
            };
            if host.is_empty() || host.contains(':') {
                return false;
            }
            if let Some(p) = port_opt
                && p.parse::<u16>().is_err()
            {
                return false;
            }
        }
        return true;
    }
    !rest.is_empty()
}

/// Validates an HTML5 `<input type="color">` simple color (`#rrggbb`).
pub fn is_valid_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// True if `year` is a Gregorian leap year.
pub const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Number of days in Gregorian `(year, month)` (`month` in 1..=12).
pub const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parses a run of ASCII digits (HTML §2.3.4.1); unlike `str::parse` it takes no sign.
fn digits<T: std::str::FromStr>(s: &str) -> Option<T> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Parses an HTML5 date string `YYYY-MM-DD` (4+ digit year).
pub fn parse_html_date(s: &str) -> Option<(i32, u32, u32)> {
    let mut parts = s.split('-');
    let y_s = parts.next()?;
    let m_s = parts.next()?;
    let d_s = parts.next()?;
    if parts.next().is_some() || y_s.len() < 4 || m_s.len() != 2 || d_s.len() != 2 {
        return None;
    }
    let year: i32 = digits(y_s)?;
    let month: u32 = digits(m_s)?;
    let day: u32 = digits(d_s)?;
    if year < 1 || !(1..=12).contains(&month) {
        return None;
    }
    let max_d = days_in_month(year, month);
    if day < 1 || day > max_d {
        return None;
    }
    Some((year, month, day))
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
pub fn date_to_days_since_epoch(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

/// Parses an HTML5 month string `YYYY-MM` into months since `1970-01`.
pub fn parse_html_month(s: &str) -> Option<i64> {
    let (y_s, m_s) = s.split_once('-')?;
    if y_s.len() < 4 || m_s.len() != 2 {
        return None;
    }
    let year: i64 = digits(y_s)?;
    let month: i64 = digits(m_s)?;
    if year < 1 || !(1..=12).contains(&month) {
        return None;
    }
    Some((year - 1970) * 12 + (month - 1))
}

/// Returns the number of ISO-8601 weeks (52 or 53) in `year`.
pub fn iso_weeks_in_year(year: i32) -> u32 {
    // A year has 53 ISO weeks iff Jan 1 is Thursday, or it's a leap year and Jan 1 is Wednesday.
    // 1970-01-01 was Thursday (day-of-week 4 with Mon=1..Sun=7).
    let jan1_days = date_to_days_since_epoch(year, 1, 1);
    let dow = ((jan1_days + 3).rem_euclid(7)) + 1; // 1=Mon .. 7=Sun
    if dow == 4 || (is_leap_year(year) && dow == 3) {
        53
    } else {
        52
    }
}

/// Parses an HTML5 week string `YYYY-Www`.
pub fn parse_html_week(s: &str) -> Option<(i32, u32)> {
    let (y_s, w_s) = s.split_once("-W")?;
    if y_s.len() < 4 || w_s.len() != 2 {
        return None;
    }
    let year: i32 = digits(y_s)?;
    let week: u32 = digits(w_s)?;
    if year < 1 || week < 1 || week > iso_weeks_in_year(year) {
        return None;
    }
    Some((year, week))
}

fn week_to_ordinal(year: i32, week: u32) -> i64 {
    // Days of ISO week 1 Monday: Jan 4 is always in week 1.
    let jan4 = date_to_days_since_epoch(year, 1, 4);
    let dow = (jan4 + 3).rem_euclid(7); // 0=Mon..6=Sun
    let week1_mon = jan4 - dow;
    (week1_mon + i64::from(week - 1) * 7) / 7
}

/// Parses an HTML5 time string `HH:MM`, `HH:MM:SS`, or `HH:MM:SS.sss` into seconds since midnight.
pub fn parse_html_time(s: &str) -> Option<f64> {
    let mut parts = s.split(':');
    let h_s = parts.next()?;
    let m_s = parts.next()?;
    let s_opt = parts.next();
    if parts.next().is_some() || h_s.len() != 2 || m_s.len() != 2 {
        return None;
    }
    let hour: u32 = digits(h_s)?;
    let minute: u32 = digits(m_s)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut secs = f64::from(hour * 3600 + minute * 60);
    if let Some(sec_part) = s_opt {
        let (whole_s, frac_s) = match sec_part.split_once('.') {
            Some((w, f)) => (w, Some(f)),
            None => (sec_part, None),
        };
        if whole_s.len() != 2 {
            return None;
        }
        let whole: u32 = digits(whole_s)?;
        if whole > 59 {
            return None;
        }
        secs += f64::from(whole);
        if let Some(frac) = frac_s {
            if frac.is_empty() || frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let frac_val: f64 = format!("0.{frac}").parse().ok()?;
            secs += frac_val;
        }
    }
    Some(secs)
}

/// Parses an HTML5 `datetime-local` string `YYYY-MM-DD[T| ]HH:MM[:SS[.sss]]` into seconds since epoch.
pub fn parse_html_datetime_local(s: &str) -> Option<f64> {
    let (date_s, time_s) = s.split_once('T').or_else(|| s.split_once(' '))?;
    let (y, m, d) = parse_html_date(date_s)?;
    let time_secs = parse_html_time(time_s)?;
    let days = date_to_days_since_epoch(y, m, d);
    Some((days as f64) * 86_400.0 + time_secs)
}

// ============================================================================
// Pure-Rust HTML5 `pattern` Regular Expression Matcher
// ============================================================================

/// Error returned when an HTML5 `pattern` attribute contains invalid regex syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatternError(pub String);

#[derive(Debug, Clone)]
enum RegexNode {
    Concat(Vec<RegexNode>),
    Alt(Vec<RegexNode>),
    Repeat {
        inner: Box<RegexNode>,
        min: usize,
        max: Option<usize>,
        lazy: bool,
    },
    Atom(Atom),
    AnchorStart,
    AnchorEnd,
}

#[derive(Debug, Clone)]
enum Atom {
    Literal(char),
    Any,
    Class { negated: bool, ranges: Vec<ClassItem> },
}

#[derive(Debug, Clone)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit,
    NonDigit,
    Word,
    NonWord,
    Space,
    NonSpace,
}

impl ClassItem {
    fn matches(&self, ch: char) -> bool {
        match *self {
            Self::Single(c) => ch == c,
            Self::Range(a, b) => ch >= a && ch <= b,
            Self::Digit => ch.is_ascii_digit(),
            Self::NonDigit => !ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::NonWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            Self::Space => ch.is_whitespace(),
            Self::NonSpace => !ch.is_whitespace(),
        }
    }
}

impl Atom {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Literal(c) => ch == *c,
            Self::Any => ch != '\n' && ch != '\r',
            Self::Class { negated, ranges } => {
                let hit = ranges.iter().any(|item| item.matches(ch));
                if *negated { !hit } else { hit }
            }
        }
    }
}

struct PatternParser {
    chars: Vec<char>,
    pos: usize,
}

impl PatternParser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<RegexNode, PatternError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.next_char();
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.remove(0))
        } else {
            Ok(RegexNode::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<RegexNode, PatternError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        if items.len() == 1 {
            Ok(items.remove(0))
        } else {
            Ok(RegexNode::Concat(items))
        }
    }

    fn parse_quantified(&mut self) -> Result<RegexNode, PatternError> {
        let node = self.parse_primary()?;
        let (min, max) = match self.peek() {
            Some('*') => {
                self.next_char();
                (0, None)
            }
            Some('+') => {
                self.next_char();
                (1, None)
            }
            Some('?') => {
                self.next_char();
                (0, Some(1))
            }
            Some('{') => {
                if let Some(bounds) = self.try_parse_brace_quantifier() {
                    bounds
                } else {
                    return Ok(node);
                }
            }
            _ => return Ok(node),
        };
        let lazy = if self.peek() == Some('?') {
            self.next_char();
            true
        } else {
            false
        };
        Ok(RegexNode::Repeat {
            inner: Box::new(node),
            min,
            max,
            lazy,
        })
    }

    fn try_parse_brace_quantifier(&mut self) -> Option<(usize, Option<usize>)> {
        let saved = self.pos;
        self.next_char(); // '{'
        let min = self.parse_uint()?;
        match self.peek() {
            Some('}') => {
                self.next_char();
                Some((min, Some(min)))
            }
            Some(',') => {
                self.next_char();
                if self.peek() == Some('}') {
                    self.next_char();
                    Some((min, None))
                } else {
                    let max = self.parse_uint()?;
                    if self.peek() == Some('}') && max >= min {
                        self.next_char();
                        Some((min, Some(max)))
                    } else {
                        self.pos = saved;
                        None
                    }
                }
            }
            _ => {
                self.pos = saved;
                None
            }
        }
    }

    fn parse_uint(&mut self) -> Option<usize> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.next_char();
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<usize>().ok()
    }

    fn parse_primary(&mut self) -> Result<RegexNode, PatternError> {
        let Some(c) = self.next_char() else {
            return Err(PatternError("unexpected end of pattern".to_string()));
        };
        match c {
            '^' => Ok(RegexNode::AnchorStart),
            '$' => Ok(RegexNode::AnchorEnd),
            '.' => Ok(RegexNode::Atom(Atom::Any)),
            '(' => {
                if self.peek() == Some('?') && self.chars.get(self.pos + 1) == Some(&':') {
                    self.pos += 2;
                }
                let inner = self.parse_alt()?;
                if self.next_char() != Some(')') {
                    return Err(PatternError("unclosed group '('".to_string()));
                }
                Ok(inner)
            }
            '[' => self.parse_char_class(),
            '\\' => self.parse_escape(),
            other => Ok(RegexNode::Atom(Atom::Literal(other))),
        }
    }

    fn parse_escape(&mut self) -> Result<RegexNode, PatternError> {
        let Some(esc) = self.next_char() else {
            return Err(PatternError("dangling backslash".to_string()));
        };
        let item = match esc {
            'd' => ClassItem::Digit,
            'D' => ClassItem::NonDigit,
            'w' => ClassItem::Word,
            'W' => ClassItem::NonWord,
            's' => ClassItem::Space,
            'S' => ClassItem::NonSpace,
            'n' => return Ok(RegexNode::Atom(Atom::Literal('\n'))),
            'r' => return Ok(RegexNode::Atom(Atom::Literal('\r'))),
            't' => return Ok(RegexNode::Atom(Atom::Literal('\t'))),
            other => return Ok(RegexNode::Atom(Atom::Literal(other))),
        };
        Ok(RegexNode::Atom(Atom::Class {
            negated: false,
            ranges: vec![item],
        }))
    }

    fn parse_char_class(&mut self) -> Result<RegexNode, PatternError> {
        let negated = if self.peek() == Some('^') {
            self.next_char();
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        while let Some(c) = self.next_char() {
            if c == ']' && !ranges.is_empty() {
                return Ok(RegexNode::Atom(Atom::Class { negated, ranges }));
            }
            let item = if c == '\\' {
                let Some(esc) = self.next_char() else {
                    return Err(PatternError("unclosed escape in character class".to_string()));
                };
                match esc {
                    'd' => ClassItem::Digit,
                    'D' => ClassItem::NonDigit,
                    'w' => ClassItem::Word,
                    'W' => ClassItem::NonWord,
                    's' => ClassItem::Space,
                    'S' => ClassItem::NonSpace,
                    'n' => ClassItem::Single('\n'),
                    'r' => ClassItem::Single('\r'),
                    't' => ClassItem::Single('\t'),
                    other => ClassItem::Single(other),
                }
            } else {
                ClassItem::Single(c)
            };

            if let ClassItem::Single(start_ch) = item
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&nc| nc != ']')
            {
                self.next_char(); // '-'
                let end_ch = match self.next_char() {
                    Some('\\') => self
                        .next_char()
                        .ok_or_else(|| PatternError("unclosed range escape".to_string()))?,
                    Some(ec) => ec,
                    None => return Err(PatternError("unclosed character class".to_string())),
                };
                ranges.push(ClassItem::Range(start_ch, end_ch));
            } else {
                ranges.push(item);
            }
        }
        Err(PatternError("unclosed character class '['".to_string()))
    }
}

/// Evaluates whether `input` fully matches an HTML5 `pattern` attribute (`^(?:pattern)$`).
pub fn matches_html_pattern(pattern: &str, input: &str) -> Result<bool, PatternError> {
    let mut parser = PatternParser::new(pattern);
    let ast = parser.parse_alt()?;
    if parser.peek().is_some() {
        return Err(PatternError("unexpected trailing token in pattern".to_string()));
    }
    let chars: Vec<char> = input.chars().collect();
    let mut fuel = 200_000usize;
    let end_positions = eval_node(&ast, &chars, 0, &mut fuel);
    Ok(end_positions.contains(&chars.len()))
}

fn eval_node(node: &RegexNode, input: &[char], pos: usize, fuel: &mut usize) -> Vec<usize> {
    if *fuel == 0 {
        return Vec::new();
    }
    *fuel -= 1;

    match node {
        RegexNode::AnchorStart => {
            if pos == 0 { vec![pos] } else { Vec::new() }
        }
        RegexNode::AnchorEnd => {
            if pos == input.len() { vec![pos] } else { Vec::new() }
        }
        RegexNode::Atom(atom) => {
            if let Some(&ch) = input.get(pos)
                && atom.matches(ch)
            {
                vec![pos + 1]
            } else {
                Vec::new()
            }
        }
        RegexNode::Concat(parts) => {
            let mut positions = vec![pos];
            for part in parts {
                let mut next = Vec::new();
                for p in positions {
                    for np in eval_node(part, input, p, fuel) {
                        if !next.contains(&np) {
                            next.push(np);
                        }
                    }
                }
                if next.is_empty() {
                    return Vec::new();
                }
                positions = next;
            }
            positions
        }
        RegexNode::Alt(branches) => {
            let mut out = Vec::new();
            for br in branches {
                for np in eval_node(br, input, pos, fuel) {
                    if !out.contains(&np) {
                        out.push(np);
                    }
                }
            }
            out
        }
        RegexNode::Repeat {
            inner,
            min,
            max,
            lazy,
        } => {
            let mut results = Vec::new();
            let mut frontier = vec![pos];
            let mut count = 0usize;

            loop {
                if count >= *min {
                    for &p in &frontier {
                        if !results.contains(&p) {
                            results.push(p);
                        }
                    }
                }
                if max.is_some_and(|m| count >= m) || *fuel == 0 {
                    break;
                }
                let mut next = Vec::new();
                for &p in &frontier {
                    for np in eval_node(inner, input, p, fuel) {
                        // Guard against zero-length infinite loops when count >= min.
                        if (np > p || count < *min) && !next.contains(&np) {
                            next.push(np);
                        }
                    }
                }
                if next.is_empty() {
                    break;
                }
                frontier = next;
                count += 1;
            }

            if !*lazy {
                results.reverse();
            }
            results
        }
    }
}

// ============================================================================
// Form-Level Validation & Submission Payload Encoding
// ============================================================================

/// Validation outcome for a single control inside a `<form>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValidationEntry {
    pub node: NodeId,
    pub name: String,
    pub validity: ValidityState,
    pub message: String,
}

/// Aggregate validation report for an entire `<form>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValidationReport {
    pub valid: bool,
    pub entries: Vec<FormValidationEntry>,
}

/// Validates all form-associated controls inside `form_node` (honoring `novalidate` and radio groups).
pub fn validate_form(dom: &DomTree, form_node: NodeId) -> FormValidationReport {
    if dom.get_attribute(form_node, "novalidate").is_some() {
        return FormValidationReport {
            valid: true,
            entries: Vec::new(),
        };
    }

    let control_nodes = collect_form_control_nodes(dom, form_node);

    // Pre-scan checked radio button groups by name.
    let mut checked_radios: std::collections::HashSet<String> = std::collections::HashSet::new();
    for &cid in &control_nodes {
        if dom.tag_name(cid) == Some("input")
            && dom
                .get_attribute(cid, "type")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"))
            && dom.get_attribute(cid, "checked").is_some()
            && dom.get_attribute(cid, "disabled").is_none()
            && !is_in_disabled_fieldset(dom, cid)
            && let Some(name) = dom.get_attribute(cid, "name")
            && !name.is_empty()
        {
            checked_radios.insert(name.to_string());
        }
    }

    let mut entries = Vec::new();
    let mut all_valid = true;

    for cid in control_nodes {
        let Some(mut ctrl) = FormControl::from_dom_node(dom, cid) else {
            continue;
        };
        if ctrl.kind == FormControlKind::Input(InputType::Radio) && !ctrl.name.is_empty() {
            ctrl.radio_group_checked = checked_radios.contains(&ctrl.name);
        }
        let validity = ctrl.validate();
        if !validity.valid() {
            all_valid = false;
        }
        let message = validity.validation_message(&ctrl.custom_validity);
        entries.push(FormValidationEntry {
            node: cid,
            name: ctrl.name,
            validity,
            message,
        });
    }

    FormValidationReport {
        valid: all_valid,
        entries,
    }
}

/// A form entry value (either plain text or an uploaded file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormValue {
    Text(String),
    File(FormFile),
}

/// A single name/value pair in the HTML5 form entry list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormEntry {
    pub name: String,
    pub value: FormValue,
}

impl FormEntry {
    pub fn text(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: FormValue::Text(value.into()),
        }
    }

    pub fn file(
        name: impl Into<String>,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        data: Vec<u8>,
    ) -> Self {
        Self {
            name: name.into(),
            value: FormValue::File(FormFile {
                filename: filename.into(),
                content_type: content_type.into(),
                data,
            }),
        }
    }
}

/// Form submission MIME encoding types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormEnctype {
    #[default]
    UrlEncoded,
    MultipartFormData,
    TextPlain,
}

impl FormEnctype {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "multipart/form-data" => Self::MultipartFormData,
            "text/plain" => Self::TextPlain,
            _ => Self::UrlEncoded,
        }
    }
}

/// Collects the HTML5 form submission entry list from `form_node` per WHATWG HTML §4.10.21.4.
pub fn collect_form_entries(
    dom: &DomTree,
    form_node: NodeId,
    submitter: Option<NodeId>,
) -> Vec<FormEntry> {
    let mut entries = Vec::new();
    let controls = collect_form_control_nodes(dom, form_node);

    for cid in controls {
        let Some(ctrl) = FormControl::from_dom_node(dom, cid) else {
            continue;
        };
        if ctrl.disabled || ctrl.name.is_empty() {
            continue;
        }
        match ctrl.kind {
            FormControlKind::Button => {
                let ty = dom
                    .get_attribute(cid, "type")
                    .unwrap_or("submit")
                    .trim()
                    .to_ascii_lowercase();
                if ty == "submit" && submitter == Some(cid) {
                    entries.push(FormEntry::text(ctrl.name, ctrl.value));
                }
            }
            FormControlKind::Input(InputType::Submit | InputType::Image) => {
                if submitter == Some(cid) {
                    entries.push(FormEntry::text(ctrl.name, ctrl.value));
                }
            }
            FormControlKind::Input(InputType::Reset | InputType::Button) => {}
            FormControlKind::Input(InputType::Checkbox | InputType::Radio) => {
                if ctrl.checked {
                    let val = if dom.get_attribute(cid, "value").is_some() {
                        ctrl.value
                    } else {
                        "on".to_string()
                    };
                    entries.push(FormEntry::text(ctrl.name, val));
                }
            }
            FormControlKind::Select => {
                for opt in &ctrl.options {
                    if opt.selected && !opt.disabled {
                        entries.push(FormEntry::text(ctrl.name.clone(), opt.value.clone()));
                    }
                }
            }
            FormControlKind::Input(InputType::File) => {
                if ctrl.files.is_empty() {
                    entries.push(FormEntry::file(
                        ctrl.name,
                        "",
                        "application/octet-stream",
                        Vec::new(),
                    ));
                } else {
                    for f in ctrl.files {
                        entries.push(FormEntry {
                            name: ctrl.name.clone(),
                            value: FormValue::File(f),
                        });
                    }
                }
            }
            FormControlKind::Textarea | FormControlKind::Input(_) => {
                entries.push(FormEntry::text(ctrl.name, normalize_crlf(&ctrl.value)));
            }
        }
    }

    entries
}

/// Encodes form entries as `application/x-www-form-urlencoded` per WHATWG URL §5.1.
pub fn encode_url_encoded(entries: &[FormEntry]) -> String {
    let mut out = String::new();
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        percent_encode_form_component(&entry.name, &mut out);
        out.push('=');
        match &entry.value {
            FormValue::Text(t) => percent_encode_form_component(t, &mut out),
            FormValue::File(f) => percent_encode_form_component(&f.filename, &mut out),
        }
    }
    out
}

fn percent_encode_form_component(s: &str, out: &mut String) {
    for &b in s.as_bytes() {
        match b {
            b' ' => out.push('+'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char);
            }
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
}

/// Encodes form entries as `multipart/form-data` per RFC 7578.
pub fn encode_multipart_form_data(entries: &[FormEntry], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for entry in entries {
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"\r\n");

        let escaped_name = escape_multipart_param(&entry.name);
        match &entry.value {
            FormValue::Text(text) => {
                out.extend_from_slice(b"Content-Disposition: form-data; name=\"");
                out.extend_from_slice(escaped_name.as_bytes());
                out.extend_from_slice(b"\"\r\n\r\n");
                out.extend_from_slice(normalize_crlf(text).as_bytes());
                out.extend_from_slice(b"\r\n");
            }
            FormValue::File(file) => {
                let escaped_file = escape_multipart_param(&file.filename);
                let ct = if file.content_type.is_empty() {
                    "application/octet-stream"
                } else {
                    &file.content_type
                };
                out.extend_from_slice(b"Content-Disposition: form-data; name=\"");
                out.extend_from_slice(escaped_name.as_bytes());
                out.extend_from_slice(b"\"; filename=\"");
                out.extend_from_slice(escaped_file.as_bytes());
                out.extend_from_slice(b"\"\r\nContent-Type: ");
                out.extend_from_slice(ct.as_bytes());
                out.extend_from_slice(b"\r\n\r\n");
                out.extend_from_slice(&file.data);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"--\r\n");
    out
}

/// Encodes form entries as `text/plain` per WHATWG HTML §4.10.21.8.
pub fn encode_text_plain(entries: &[FormEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        out.push_str(&entry.name);
        out.push('=');
        match &entry.value {
            FormValue::Text(t) => out.push_str(&normalize_crlf(t)),
            FormValue::File(f) => out.push_str(&f.filename),
        }
        out.push_str("\r\n");
    }
    out
}

/// Encodes form entries using the given [`FormEnctype`], returning `(Content-Type, body)`.
pub fn encode_form_payload(
    entries: &[FormEntry],
    enctype: FormEnctype,
    boundary: &str,
) -> (String, Vec<u8>) {
    match enctype {
        FormEnctype::UrlEncoded => (
            "application/x-www-form-urlencoded".to_string(),
            encode_url_encoded(entries).into_bytes(),
        ),
        FormEnctype::MultipartFormData => (
            format!("multipart/form-data; boundary={boundary}"),
            encode_multipart_form_data(entries, boundary),
        ),
        FormEnctype::TextPlain => (
            "text/plain".to_string(),
            encode_text_plain(entries).into_bytes(),
        ),
    }
}

fn escape_multipart_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            c => out.push(c),
        }
    }
    out
}

fn normalize_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push_str("\r\n");
        } else if c == '\n' {
            out.push_str("\r\n");
        } else {
            out.push(c);
        }
    }
    out
}

fn collect_form_control_nodes(dom: &DomTree, form_node: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![form_node];
    while let Some(id) = stack.pop() {
        if id != form_node
            && let Some(tag) = dom.tag_name(id)
            && matches!(tag, "input" | "textarea" | "select" | "button")
        {
            out.push(id);
        }
        let kids = dom.children(id);
        for c in kids.into_iter().rev() {
            stack.push(c);
        }
    }
    out
}

fn extract_select_options(dom: &DomTree, select_node: NodeId, multiple: bool) -> Vec<SelectOption> {
    let size = dom
        .get_attribute(select_node, "size")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(if multiple { 4 } else { 1 });

    let mut options = Vec::new();
    let mut first_direct = true;
    for child in dom.children(select_node) {
        if let Some(tag) = dom.tag_name(child) {
            if tag == "option" {
                let text = collect_plain_text(dom, child);
                let label = dom
                    .get_attribute(child, "label")
                    .map(ToString::to_string)
                    .unwrap_or_else(|| text.clone());
                let value = dom
                    .get_attribute(child, "value")
                    .map(ToString::to_string)
                    .unwrap_or(text);
                let is_placeholder = first_direct && !multiple && size <= 1 && value.is_empty();
                first_direct = false;
                options.push(SelectOption {
                    value,
                    label,
                    selected: dom.get_attribute(child, "selected").is_some(),
                    disabled: dom.get_attribute(child, "disabled").is_some(),
                    is_placeholder,
                });
            } else if tag == "optgroup" {
                first_direct = false;
                let group_disabled = dom.get_attribute(child, "disabled").is_some();
                for opt in dom.children(child) {
                    if dom.tag_name(opt) == Some("option") {
                        let text = collect_plain_text(dom, opt);
                        let label = dom
                            .get_attribute(opt, "label")
                            .map(ToString::to_string)
                            .unwrap_or_else(|| text.clone());
                        let value = dom
                            .get_attribute(opt, "value")
                            .map(ToString::to_string)
                            .unwrap_or(text);
                        options.push(SelectOption {
                            value,
                            label,
                            selected: dom.get_attribute(opt, "selected").is_some(),
                            disabled: group_disabled || dom.get_attribute(opt, "disabled").is_some(),
                            is_placeholder: false,
                        });
                    }
                }
            }
        }
    }

    // For a single-select (<select> without multiple and size <= 1), if no option is explicitly selected,
    // HTML5 selects the first non-disabled option.
    if !multiple && size <= 1 && !options.iter().any(|o| o.selected)
        && let Some(first_enabled) = options.iter_mut().find(|o| !o.disabled)
    {
        first_enabled.selected = true;
    }

    options
}

fn collect_plain_text(dom: &DomTree, node: NodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![node];
    while let Some(id) = stack.pop() {
        if let Some(n) = dom.get_node(id) {
            match &n.data {
                NodeData::Text(t) => out.push_str(t),
                NodeData::Element(_) | NodeData::Document => {
                    for c in dom.children(id).into_iter().rev() {
                        stack.push(c);
                    }
                }
                NodeData::Comment(_) => {}
            }
        }
    }
    out
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_and_url_validation() {
        assert!(is_valid_email("alice+tag@example.co.uk"));
        assert!(!is_valid_email("not-an-email"));
        assert!(!is_valid_email("alice@-bad.com"));
        assert!(is_valid_url("https://nirvana.dev:8443/docs?q=1#top"));
        assert!(!is_valid_url("https:///missing-host"));
        assert!(!is_valid_url("relative/path"));
    }

    #[test]
    fn date_leap_year_and_pattern_matcher() {
        assert_eq!(parse_html_date("2024-02-29"), Some((2024, 2, 29)));
        assert_eq!(parse_html_date("2023-02-29"), None);
        assert_eq!(matches_html_pattern(r"[A-Z]{2}\d{3,4}", "AB123"), Ok(true));
        assert_eq!(matches_html_pattern(r"[A-Z]{2}\d{3,4}", "AB12"), Ok(false));
        assert_eq!(matches_html_pattern(r"(foo|bar)+", "foobarfoo"), Ok(true));
    }

    #[test]
    fn form_encoding_urlencoded_and_multipart() {
        let entries = vec![
            FormEntry::text("user name", "Aryan & Co."),
            FormEntry::file("avatar", "pic.png", "image/png", vec![1, 2, 3, 4]),
        ];
        assert_eq!(
            encode_url_encoded(&entries),
            "user+name=Aryan+%26+Co.&avatar=pic.png"
        );
        let mp = encode_multipart_form_data(&entries, "----NirvanaBoundary");
        let mp_str = String::from_utf8_lossy(&mp);
        assert!(mp_str.contains("------NirvanaBoundary\r\n"));
        assert!(mp_str.contains("filename=\"pic.png\""));
        assert!(mp_str.ends_with("------NirvanaBoundary--\r\n"));
    }
}
